//! `@deepseek-ai/dsh-host-webserver` — Web route-registration plugin: a
//! hyper/HTTP server plus the `webServer` service (HTTP and upgrade route
//! registries, index transform taps, and the single fallback seat for
//! everything no route claims). Knows no harness concepts and serves no files;
//! the composing application's frontend plugin owns dist serving through the
//! fallback hook.
//!
//! # Deviations
//!
//! - Node's raw `http.Server` response object is collapsed to a returned
//!   [`WebResponse`]; streaming handlers return an axum [`Body`] stream.
//! - An unmatched upgrade request receives a 400 response instead of a bare
//!   socket destroy. A matched upgrade receives the HTTP 101 response from
//!   hyper after [`hyper::upgrade::on`] is claimed, matching the observable
//!   node contract.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use axum::body::Body;
use cordis::{ArcValue, Context, Plugin, PluginError, Service, arc, downcast, make_disposer};
use futures::FutureExt;
use futures::future::BoxFuture;
use http::header;
use http::{Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

/// Cordis plugin name (the Rust static-registry equivalent of the TS package
/// entry name `@deepseek-ai/dsh-host-webserver`).
pub const NAME: &str = "host-webserver";

/// The service name under which the running server is exposed.
pub const SERVICE_NAME: &str = "webServer";

/// Route match kind: `Exact` matches the pathname verbatim; `Prefix` matches
/// `p` and `p/<anything>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebRouteKind {
    Exact,
    Prefix,
}

/// One named HTTP route registration.
#[derive(Clone)]
pub struct WebRoute {
    pub kind: WebRouteKind,
    /// Absolute pathname, no trailing slash.
    pub path: String,
    /// Owns the full response lifecycle (may hold the response open, e.g. SSE).
    pub handler: WebRouteHandler,
}

/// One exact-path HTTP upgrade registration.
#[derive(Clone)]
pub struct WebUpgradeRoute {
    /// Absolute pathname, no trailing slash.
    pub path: String,
    /// Owns protocol negotiation and the upgraded socket after dispatch.
    pub handler: WebUpgradeHandler,
}

/// The configured bind host: loopback, all interfaces, or one concrete local
/// IPv4/IPv6 address (official `--host <literal>` support).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Loopback,
    AllInterfaces,
    Address(std::net::IpAddr),
}

impl Host {
    /// The literal passed to the socket bind (IPv6 unbracketed).
    pub fn as_str(self) -> String {
        match self {
            Self::Loopback => "127.0.0.1".to_string(),
            Self::AllInterfaces => "0.0.0.0".to_string(),
            Self::Address(ip) => ip.to_string(),
        }
    }

    /// The literal suitable for a URL authority (IPv6 bracketed).
    pub fn url_host(self) -> String {
        match self {
            Self::Address(std::net::IpAddr::V6(ip)) => format!("[{ip}]"),
            other => other.as_str(),
        }
    }

    pub fn is_loopback(self) -> bool {
        match self {
            Self::Loopback => true,
            Self::AllInterfaces => false,
            Self::Address(ip) => ip.is_loopback(),
        }
    }

    pub fn is_unspecified(self) -> bool {
        match self {
            Self::AllInterfaces => true,
            Self::Address(ip) => ip.is_unspecified(),
            Self::Loopback => false,
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "127.0.0.1" => Some(Self::Loopback),
            "0.0.0.0" | "::" => Some(Self::AllInterfaces),
            _ => value.parse::<std::net::IpAddr>().ok().map(|ip| {
                if ip.is_loopback() {
                    Self::Loopback
                } else {
                    Self::Address(ip)
                }
            }),
        }
    }
}

/// PEM certificate chain and private key for HTTPS serving
/// (`dsh web --tls-cert <pem> --tls-key <pem>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsConfig {
    pub cert_file: std::path::PathBuf,
    pub key_file: std::path::PathBuf,
}

/// Gateway config: the listen address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub host: Host,
    /// Listen port; zero requests an OS-assigned port.
    pub port: u16,
    /// Optional HTTPS certificate/key files. `None` serves plain HTTP.
    pub tls: Option<TlsConfig>,
    /// Remote-stream WebSocket compression (the upstream api-gateway
    /// `websocketCompression`, default `none`). `deflate` records intent
    /// only: tungstenite 0.29 has no permessage-deflate (RFC 7692) support,
    /// so no extension is negotiated and the wire format stays unchanged;
    /// enabling it never breaks a client.
    pub websocket_compression: WebsocketCompression,
}

/// WebSocket compression negotiation modes (upstream `'none' | 'deflate'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebsocketCompression {
    /// Negotiate no extension; frames stay uncompressed (the default).
    #[default]
    None,
    /// Request permessage-deflate once the extension is implemented.
    Deflate,
}

impl Config {
    /// Parse the loader/JSON config shape (`{ host, port, websocketCompression? }`).
    pub fn from_value(value: &serde_json::Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "host-webserver: config must be an object".to_string())?;
        let host = object
            .get("host")
            .and_then(serde_json::Value::as_str)
            .and_then(Host::parse)
            .ok_or_else(|| {
                "host-webserver: host must be \"127.0.0.1\", \"0.0.0.0\", or a concrete IPv4/IPv6 address".to_string()
            })?;
        let port = object
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .filter(|port| *port <= u64::from(u16::MAX))
            .map(|port| port as u16)
            .ok_or_else(|| {
                "host-webserver: port must be a non-negative integer no greater than 65535"
                    .to_string()
            })?;
        let websocket_compression = match object.get("websocketCompression") {
            None => WebsocketCompression::default(),
            Some(value) => match value.as_str() {
                Some("none") => WebsocketCompression::None,
                Some("deflate") => WebsocketCompression::Deflate,
                _ => {
                    return Err(
                        "host-webserver: websocketCompression must be \"none\" or \"deflate\""
                            .to_string(),
                    );
                }
            },
        };
        Ok(Self {
            host,
            port,
            tls: None,
            websocket_compression,
        })
    }

    fn from_arcvalue(value: &ArcValue) -> Result<Self, String> {
        if let Some(config) = downcast::<Config>(value).cloned() {
            return Ok(config);
        }
        if let Some(raw) = downcast::<serde_json::Value>(value) {
            return Self::from_value(raw);
        }
        Err("host-webserver: config is not an object".to_string())
    }
}

/// Failure returned by a route/fallback/upgrade handler.
#[derive(Debug, Clone)]
pub struct WebHandlerError {
    pub message: String,
}

impl WebHandlerError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for WebHandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for WebHandlerError {}

impl From<&str> for WebHandlerError {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for WebHandlerError {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// An incoming HTTP request (hyper request body, before it is read).
pub type WebRequest = Request<Incoming>;

/// The response a route or fallback handler returns.
pub type WebResponse = Response<Body>;

/// Route/fallback handler. Returning `Err` or panicking is contained by the
/// webserver as a 400 response (the last-resort guard in the TS source).
pub type WebRouteHandler = Arc<
    dyn Fn(WebRequest) -> BoxFuture<'static, Result<WebResponse, WebHandlerError>> + Send + Sync,
>;

/// An index.html transform applied by the fallback owner.
pub type WebIndexTap = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The upgraded socket handed to an upgrade route handler. Wrapped in the tokio
/// I/O adapter so handlers can use the tokio `AsyncRead`/`AsyncWrite` traits.
pub type WebUpgraded = TokioIo<Upgraded>;

/// Server-side WebSocket stream over a Hyper upgrade. The explicit config
/// leaves enough pre-handshake write capacity for Hyper's buffered 101 bytes.
pub async fn accept_websocket(
    upgraded: WebUpgraded,
) -> tokio_tungstenite::WebSocketStream<WebUpgraded> {
    tokio_tungstenite::WebSocketStream::from_raw_socket(
        upgraded,
        tungstenite::protocol::Role::Server,
        Some(websocket_server_config()),
    )
    .await
}

/// Upgrade route handler. Returning `Err` or panicking destroys the socket.
pub type WebUpgradeHandler = Arc<
    dyn Fn(WebRequest, WebUpgraded) -> BoxFuture<'static, Result<(), WebHandlerError>>
        + Send
        + Sync,
>;

/// Synchronous route disposer (the TS register methods return `() => void`).
pub type RouteDisposer = Arc<dyn Fn() + Send + Sync>;

/// Global request gate: runs before route matching for HTTP and upgrade
/// requests; returning `Some` short-circuits with that response.
pub type RequestFilter = Arc<dyn Fn(&WebRequest) -> Option<WebResponse> + Send + Sync>;

/// Admission check for a connected peer before any HTTP or upgrade is served.
pub type ConnectionFilter = Arc<dyn Fn(SocketAddr, SocketAddr) -> bool + Send + Sync>;

/// Peer address attached to every dispatched request so route/filter code can
/// distinguish same-machine loopback callers from remote browsers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerAddr(pub SocketAddr);

/// The browser HTTP carrier service.
pub struct WebServer {
    connection_filter: Option<ConnectionFilter>,
    request_filter: Arc<Mutex<Option<RequestFilter>>>,
    config: Config,
    exact: Arc<Mutex<HashMap<String, WebRoute>>>,
    prefixes: Arc<Mutex<HashMap<String, WebRoute>>>,
    upgrades: Arc<Mutex<HashMap<String, WebUpgradeRoute>>>,
    fallback: Arc<Mutex<Option<WebRouteHandler>>>,
    index_taps: Arc<Mutex<Vec<WebIndexTap>>>,
    bound_addr: Mutex<Option<SocketAddr>>,
    tls_acceptor: Mutex<Option<TlsAcceptor>>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
    upgrade_tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
    stopping: AtomicBool,
    /// Warned once that `websocketCompression=deflate` is not implementable
    /// on the pinned tungstenite (no RFC 7692 extension support).
    websocket_compression_warned: AtomicBool,
    logger: cordis::Logger,
}

impl Service for WebServer {
    fn service_name(&self) -> &'static str {
        SERVICE_NAME
    }
}

impl WebServer {
    /// Construct an unregistered server (test hook); `install` binds, registers
    /// the `webServer` service, and attaches the teardown effect.
    pub fn new(ctx: &Context, config: Config) -> Arc<Self> {
        Self::with_connection_filter(ctx, config, None)
    }

    fn with_connection_filter(
        ctx: &Context,
        config: Config,
        connection_filter: Option<ConnectionFilter>,
    ) -> Arc<Self> {
        Arc::new(Self {
            connection_filter,
            request_filter: Arc::new(Mutex::new(None)),
            config,
            exact: Arc::new(Mutex::new(HashMap::new())),
            prefixes: Arc::new(Mutex::new(HashMap::new())),
            upgrades: Arc::new(Mutex::new(HashMap::new())),
            fallback: Arc::new(Mutex::new(None)),
            index_taps: Arc::new(Mutex::new(Vec::new())),
            bound_addr: Mutex::new(None),
            tls_acceptor: Mutex::new(None),
            accept_task: Mutex::new(None),
            connections: Arc::new(Mutex::new(Vec::new())),
            upgrade_tasks: Arc::new(Mutex::new(Vec::new())),
            stopping: AtomicBool::new(false),
            websocket_compression_warned: AtomicBool::new(false),
            logger: ctx.named_logger(Some(NAME)),
        })
    }

    /// Bind the configured address, register the service, and attach teardown.
    /// A bind failure is returned (the loader fiber reports it fail-loud).
    pub async fn install(ctx: &Context, config: Config) -> Result<Arc<Self>, String> {
        Self::install_with_connection_filter(ctx, config, None).await
    }

    /// Set connection admission before binding, including connections accepted during startup.
    pub async fn install_with_connection_filter(
        ctx: &Context,
        config: Config,
        filter: Option<ConnectionFilter>,
    ) -> Result<Arc<Self>, String> {
        let server = Self::with_connection_filter(ctx, config, filter);
        if let Err(error) = server.configure_tls() {
            return Err(error);
        }
        let unregister = ctx.register_service(server.clone());
        if let Err(error) = server.listen().await {
            unregister().await;
            return Err(error);
        }
        let weak = Arc::downgrade(&server);
        let _ = ctx.effect(
            "webServer.listen",
            Box::pin(async move {
                Some(make_disposer(move || {
                    let weak = weak.clone();
                    Box::pin(async move {
                        if let Some(server) = weak.upgrade() {
                            server.shutdown().await;
                        }
                    })
                }))
            }),
        );
        Ok(server)
    }

    /// Synchronous install for startup-composition callers that run on a
    /// blocking (non-runtime) thread: binds through the std listener and
    /// hands the accept loop to the runtime handle, so composition never
    /// parks on `block_on` and never occupies a runtime worker. Ordering,
    /// service registration, and the teardown effect are identical to
    /// [`Self::install_with_connection_filter`].
    pub fn install_sync_with_connection_filter(
        ctx: &Context,
        config: Config,
        filter: Option<ConnectionFilter>,
    ) -> Result<Arc<Self>, String> {
        let server = Self::with_connection_filter(ctx, config, filter);
        if let Err(error) = server.configure_tls() {
            return Err(error);
        }
        let unregister = ctx.register_service(server.clone());
        if let Err(error) = server.listen_sync() {
            // Same failure contract as the async install: a bind failure
            // unregisters the service. Detach the await when a runtime is
            // available; otherwise fall back to the inline bridge on this
            // already-failing path.
            match tokio::runtime::Handle::try_current() {
                Ok(handle) => {
                    handle.spawn(unregister());
                }
                Err(_) => {
                    futures::executor::block_on(unregister());
                }
            }
            return Err(error);
        }
        let weak = Arc::downgrade(&server);
        let _ = ctx.effect(
            "webServer.listen",
            Box::pin(async move {
                Some(make_disposer(move || {
                    let weak = weak.clone();
                    Box::pin(async move {
                        if let Some(server) = weak.upgrade() {
                            server.shutdown().await;
                        }
                    })
                }))
            }),
        );
        Ok(server)
    }

    /// Whether the listener serves HTTPS (TLS certificate/key configured).
    pub fn is_tls(&self) -> bool {
        self.tls_acceptor.lock().is_some()
    }

    /// URL scheme for the listener (`https:` with TLS, otherwise `http:`).
    pub fn url_scheme(&self) -> &'static str {
        if self.is_tls() { "https:" } else { "http:" }
    }

    fn configure_tls(&self) -> Result<(), String> {
        let Some(tls) = &self.config.tls else {
            return Ok(());
        };
        use rustls::pki_types::pem::PemObject;
        let certs = rustls::pki_types::CertificateDer::pem_file_iter(&tls.cert_file)
            .map_err(|error| {
                format!(
                    "webServer: failed to read TLS certificate {}: {error}",
                    tls.cert_file.display()
                )
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                format!(
                    "webServer: invalid TLS certificate {}: {error}",
                    tls.cert_file.display()
                )
            })?;
        if certs.is_empty() {
            return Err(format!(
                "webServer: TLS certificate {} contains no CERTIFICATE sections",
                tls.cert_file.display()
            ));
        }
        let key =
            rustls::pki_types::PrivateKeyDer::from_pem_file(&tls.key_file).map_err(|error| {
                format!(
                    "webServer: failed to read TLS private key {}: {error}",
                    tls.key_file.display()
                )
            })?;
        let mut config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|error| format!("webServer: invalid TLS certificate/key pair: {error}"))?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        *self.tls_acceptor.lock() = Some(TlsAcceptor::from(Arc::new(config)));
        Ok(())
    }

    /// The listening port (the OS-assigned value when `config.port` is 0).
    pub fn port(&self) -> u16 {
        self.bound_addr
            .lock()
            .map(|address| address.port())
            .expect("webServer: not listening (bind the service first)")
    }

    /// The address reported by the bound listener, including an OS-selected
    /// port when configuration requested port zero.
    pub fn bound_addr(&self) -> SocketAddr {
        self.bound_addr
            .lock()
            .expect("webServer: not listening (bind the service first)")
    }

    /// The configured bind host literal.
    pub fn host(&self) -> String {
        self.config.host.as_str()
    }

    /// The configured bind host rendered for a URL authority.
    pub fn url_host(&self) -> String {
        self.config.host.url_host()
    }

    /// Whether the server is bound only to loopback.
    pub fn is_loopback(&self) -> bool {
        self.config.host.is_loopback()
    }

    /// The configured remote-stream WebSocket compression mode.
    pub fn websocket_compression(&self) -> WebsocketCompression {
        self.config.websocket_compression
    }

    /// Install (or replace) the global request filter. The filter runs before
    /// route matching for both HTTP and upgrade requests.
    pub fn set_request_filter(&self, filter: RequestFilter) {
        *self.request_filter.lock() = Some(filter);
    }

    /// Remove the global request filter, restoring direct route/fallback dispatch.
    pub fn clear_request_filter(&self) {
        *self.request_filter.lock() = None;
    }

    /// Register a named route. Duplicate `(kind, path)` throws (route patterns
    /// are a composition-level contract).
    pub fn register(self: &Arc<Self>, route: WebRoute) -> RouteDisposer {
        let table = match route.kind {
            WebRouteKind::Exact => self.exact.clone(),
            WebRouteKind::Prefix => self.prefixes.clone(),
        };
        let mut routes = table.lock();
        if routes.contains_key(&route.path) {
            panic!(
                "webserver: duplicate {} route {:?}",
                route_kind_name(route.kind),
                route.path
            );
        }
        let path = route.path.clone();
        routes.insert(path.clone(), route);
        drop(routes);
        let weak = Arc::downgrade(self);
        Arc::new(move || {
            if weak.upgrade().is_some() {
                let _ = table.lock().remove(&path);
            }
        })
    }

    /// Register an exact-path HTTP upgrade route. Duplicate paths throw.
    pub fn register_upgrade(self: &Arc<Self>, route: WebUpgradeRoute) -> RouteDisposer {
        let mut routes = self.upgrades.lock();
        if routes.contains_key(&route.path) {
            panic!("webserver: duplicate upgrade route {:?}", route.path);
        }
        let path = route.path.clone();
        routes.insert(path.clone(), route);
        let weak = Arc::downgrade(self);
        Arc::new(move || {
            if let Some(server) = weak.upgrade() {
                let _ = server.upgrades.lock().remove(&path);
            }
        })
    }

    /// Claim the fallback seat. One owner only.
    pub fn register_fallback(self: &Arc<Self>, handler: WebRouteHandler) -> RouteDisposer {
        let mut fallback = self.fallback.lock();
        if fallback.is_some() {
            panic!("webserver: fallback already registered");
        }
        *fallback = Some(handler);
        let weak = Arc::downgrade(self);
        Arc::new(move || {
            if let Some(server) = weak.upgrade() {
                *server.fallback.lock() = None;
            }
        })
    }

    /// Register an index.html transform, applied in registration order.
    pub fn tap_index(
        self: &Arc<Self>,
        transform: Arc<dyn Fn(&str) -> String + Send + Sync>,
    ) -> RouteDisposer {
        let mut taps = self.index_taps.lock();
        taps.push(transform.clone());
        let weak = Arc::downgrade(self);
        Arc::new(move || {
            if let Some(server) = weak.upgrade() {
                let mut taps = server.index_taps.lock();
                if let Some(at) = taps.iter().position(|tap| Arc::ptr_eq(tap, &transform)) {
                    taps.remove(at);
                }
            }
        })
    }

    /// Run an index.html body through the registered taps in order.
    pub fn apply_index_taps(&self, html: &str) -> String {
        let taps: Vec<WebIndexTap> = self.index_taps.lock().clone();
        let mut out = html.to_string();
        for tap in taps {
            out = tap(&out);
        }
        out
    }

    async fn listen(self: &Arc<Self>) -> Result<u16, String> {
        if self.bound_addr.lock().is_some() {
            return Err("webServer: already listening".to_string());
        }
        let address = (self.config.host.as_str(), self.config.port);
        let listener = TcpListener::bind((address.0.as_str(), address.1))
            .await
            .map_err(|error| {
                format!(
                    "webServer: failed to listen on {}:{}: {error}",
                    address.0, address.1
                )
            })?;
        self.serve_on(listener)
    }

    /// Bind through the std listener and dispatch the accept loop onto the
    /// current runtime handle (the synchronous-composition entry; see
    /// [`Self::install_sync_with_connection_filter`]).
    fn listen_sync(self: &Arc<Self>) -> Result<u16, String> {
        if self.bound_addr.lock().is_some() {
            return Err("webServer: already listening".to_string());
        }
        let address = (self.config.host.as_str(), self.config.port);
        let std_listener =
            std::net::TcpListener::bind((address.0.as_str(), address.1)).map_err(|error| {
                format!(
                    "webServer: failed to listen on {}:{}: {error}",
                    address.0, address.1
                )
            })?;
        std_listener.set_nonblocking(true).map_err(|error| {
            format!("webServer: failed to configure listener nonblocking: {error}")
        })?;
        let handle = tokio::runtime::Handle::try_current().map_err(|error| {
            format!("webServer: no Tokio runtime is available to serve the listener: {error}")
        })?;
        let listener = {
            let _runtime = handle.enter();
            TcpListener::from_std(std_listener)
                .map_err(|error| format!("webServer: failed to adopt the std listener: {error}"))?
        };
        let bound_addr = listener
            .local_addr()
            .map_err(|error| format!("webServer: failed to read local address: {error}"))?;
        *self.bound_addr.lock() = Some(bound_addr);
        let accept = handle.spawn(self.accept_future(listener));
        *self.accept_task.lock() = Some(accept);
        Ok(bound_addr.port())
    }

    /// Publish the bound listener and run the accept loop (shared by the
    /// async and synchronous listen entries).
    fn serve_on(self: &Arc<Self>, listener: TcpListener) -> Result<u16, String> {
        let bound_addr = listener
            .local_addr()
            .map_err(|error| format!("webServer: failed to read local address: {error}"))?;
        *self.bound_addr.lock() = Some(bound_addr);
        let accept = tokio::spawn(self.accept_future(listener));
        *self.accept_task.lock() = Some(accept);
        Ok(bound_addr.port())
    }

    /// The accept loop future over one bound listener.
    fn accept_future(
        self: &Arc<Self>,
        listener: TcpListener,
    ) -> impl Future<Output = ()> + Send + 'static {
        let weak = Arc::downgrade(self);
        async move {
            loop {
                if weak
                    .upgrade()
                    .map(|server| server.stopping.load(Ordering::SeqCst))
                    .unwrap_or(true)
                {
                    break;
                }
                match listener.accept().await {
                    Ok((stream, peer)) => {
                        let Some(server) = weak.upgrade() else {
                            break;
                        };
                        if let Some(filter) = &server.connection_filter {
                            let accepted = stream.local_addr().ok().is_some_and(|local| {
                                std::panic::catch_unwind(AssertUnwindSafe(|| filter(peer, local)))
                                    .unwrap_or(false)
                            });
                            if !accepted {
                                continue;
                            }
                        }
                        let acceptor = server.tls_acceptor.lock().clone();
                        let weak_conn = weak.clone();
                        let connection = tokio::spawn(async move {
                            if let Some(acceptor) = acceptor {
                                match acceptor.accept(stream).await {
                                    Ok(tls) => Self::serve_io(tls, peer, weak_conn).await,
                                    Err(error) => {
                                        if let Some(server) = weak_conn.upgrade() {
                                            server.logger.warn(vec![arc(format!(
                                                "webServer TLS handshake error: {error}"
                                            ))]);
                                        }
                                    }
                                }
                            } else {
                                Self::serve_io(stream, peer, weak_conn).await;
                            }
                        });
                        let mut connections = server.connections.lock();
                        prune_finished_tasks(&mut connections);
                        connections.push(connection);
                    }
                    Err(error) => {
                        let stopping = weak
                            .upgrade()
                            .map(|server| server.stopping.load(Ordering::SeqCst))
                            .unwrap_or(true);
                        if !stopping && let Some(server) = weak.upgrade() {
                            server
                                .logger
                                .warn(vec![arc(format!("webServer accept error: {error}"))]);
                        }
                        break;
                    }
                }
            }
        }
    }

    async fn serve_io<S>(stream: S, peer: SocketAddr, weak: std::sync::Weak<Self>)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let io = TokioIo::new(stream);
        let weak_conn = weak.clone();
        let service = service_fn(move |mut request: WebRequest| {
            let weak = weak_conn.clone();
            async move {
                let Some(server) = weak.upgrade() else {
                    return Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::SERVICE_UNAVAILABLE)
                            .body(Body::empty())
                            .expect("static response"),
                    );
                };
                request.extensions_mut().insert(PeerAddr(peer));
                Ok::<_, Infallible>(server.dispatch(request).await)
            }
        });
        if let Err(error) = http1::Builder::new()
            .serve_connection(io, service)
            .with_upgrades()
            .await
            && let Some(server) = weak.upgrade()
        {
            server
                .logger
                .warn(vec![arc(format!("webServer connection error: {error}"))]);
        }
    }

    async fn dispatch(self: &Arc<Self>, request: WebRequest) -> WebResponse {
        if is_upgrade_request(&request) {
            return self.dispatch_upgrade(request).await;
        }
        self.dispatch_http(request).await
    }

    async fn dispatch_http(&self, request: WebRequest) -> WebResponse {
        if let Some(filter) = self.request_filter.lock().clone()
            && let Some(response) = filter(&request)
        {
            return response;
        }
        let path = request.uri().path().to_string();
        let handler = self
            .match_route(&path)
            .map(|route| route.handler.clone())
            .or_else(|| self.fallback.lock().clone());
        let Some(handler) = handler else {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Body::empty())
                .expect("static response");
        };
        match AssertUnwindSafe(handler(request)).catch_unwind().await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                self.logger
                    .warn(vec![arc(format!("webServer request failed: {error}"))]);
                self.bad_request()
            }
            Err(payload) => {
                let message = panic_payload_message(payload.as_ref());
                self.logger
                    .warn(vec![arc(format!("webServer handler panicked: {message}"))]);
                self.bad_request()
            }
        }
    }

    async fn dispatch_upgrade(self: &Arc<Self>, mut request: WebRequest) -> WebResponse {
        if let Some(filter) = self.request_filter.lock().clone()
            && let Some(response) = filter(&request)
        {
            return response;
        }
        let path = request.uri().path().to_string();
        let route = self.upgrades.lock().get(&path).cloned();
        let Some(route) = route else {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(Body::from("webserver: no upgrade route for this path"))
                .expect("static response");
        };
        let on_upgrade = hyper::upgrade::on(&mut request);
        let handler = route.handler.clone();
        let logger = self.logger.clone();
        let upgrade_value = request.headers().get(header::UPGRADE).cloned();
        let websocket_accept = request
            .headers()
            .get("sec-websocket-key")
            .and_then(|value| value.to_str().ok())
            .map(|key| tungstenite::handshake::derive_accept_key(key.as_bytes()));
        let task = tokio::spawn(async move {
            match on_upgrade.await {
                Ok(upgraded) => {
                    let upgraded = TokioIo::new(upgraded);
                    match AssertUnwindSafe(handler(request, upgraded))
                        .catch_unwind()
                        .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            logger.warn(vec![arc(format!(
                                "webServer upgrade handler failed: {error}"
                            ))]);
                        }
                        Err(payload) => {
                            let message = panic_payload_message(payload.as_ref());
                            logger.warn(vec![arc(format!(
                                "webServer upgrade handler panicked: {message}"
                            ))]);
                        }
                    }
                }
                Err(error) => {
                    logger.warn(vec![arc(format!(
                        "webServer upgrade handshake failed: {error}"
                    ))]);
                }
            }
        });
        let mut tasks = self.upgrade_tasks.lock();
        prune_finished_tasks(&mut tasks);
        tasks.push(task);

        let mut builder = Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
        builder = builder.header(header::CONNECTION, "upgrade");
        if let Some(value) = upgrade_value {
            builder = builder.header(header::UPGRADE, value);
        }
        if let Some(accept) = websocket_accept {
            builder = builder.header("sec-websocket-accept", accept);
        }
        // The RFC 7692 extension is intentionally never negotiated: no
        // `Sec-WebSocket-Extensions` response header means clients never send
        // compressed frames, so the wire protocol is unchanged. `deflate`
        // config records intent until the extension is implemented.
        if self.config.websocket_compression == WebsocketCompression::Deflate
            && !self
                .websocket_compression_warned
                .swap(true, Ordering::SeqCst)
        {
            self.logger.warn(vec![arc(format!(
                "webServer: websocketCompression=deflate is configured, but permessage-deflate (RFC 7692) is not implemented by the pinned tungstenite; no extension is negotiated and frames stay uncompressed"
            ))]);
        }
        builder.body(Body::empty()).expect("static response")
    }

    /// Longest-prefix-wins over the prefix table after an exact-table miss.
    fn match_route(&self, pathname: &str) -> Option<WebRoute> {
        if let Some(route) = self.exact.lock().get(pathname).cloned() {
            return Some(route);
        }
        let mut best: Option<WebRoute> = None;
        for (prefix, route) in self.prefixes.lock().iter() {
            if pathname != prefix && !pathname.starts_with(&format!("{prefix}/")) {
                continue;
            }
            if best
                .as_ref()
                .map(|best| prefix.len() > best.path.len())
                .unwrap_or(true)
            {
                best = Some(route.clone());
            }
        }
        best
    }

    /// Synchronously request stop without waiting for task cancellation. This
    /// is the only safe work performed by owners that are dropped without an
    /// explicit async shutdown.
    pub fn request_shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        if let Some(task) = self.accept_task.lock().as_ref() {
            task.abort();
        }
        for task in self.connections.lock().iter() {
            task.abort();
        }
        for task in self.upgrade_tasks.lock().iter() {
            task.abort();
        }
    }

    /// Stop accepting, abort active transports, and await every owned server
    /// task. Repeated calls are idempotent.
    pub async fn shutdown(&self) {
        self.request_shutdown();
        let accept_task = { self.accept_task.lock().take() };
        if let Some(task) = accept_task {
            let _ = task.await;
        }
        let mut tasks: Vec<JoinHandle<()>> = Vec::new();
        tasks.extend(self.connections.lock().drain(..));
        tasks.extend(self.upgrade_tasks.lock().drain(..));
        for task in &tasks {
            task.abort();
        }
        futures::future::join_all(tasks.into_iter().map(|task| async move {
            let _ = task.await;
        }))
        .await;
        *self.bound_addr.lock() = None;
    }

    fn bad_request(&self) -> WebResponse {
        Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::empty())
            .expect("static response")
    }
}

fn route_kind_name(kind: WebRouteKind) -> &'static str {
    match kind {
        WebRouteKind::Exact => "exact",
        WebRouteKind::Prefix => "prefix",
    }
}

fn is_upgrade_request(request: &WebRequest) -> bool {
    if !request.headers().contains_key(header::UPGRADE) {
        return false;
    }
    request
        .headers()
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        })
        .unwrap_or(false)
}

fn websocket_server_config() -> tungstenite::protocol::WebSocketConfig {
    tungstenite::protocol::WebSocketConfig::default()
        .write_buffer_size(128 * 1024)
        .max_write_buffer_size(usize::MAX)
}

fn prune_finished_tasks(tasks: &mut Vec<JoinHandle<()>>) {
    tasks.retain(|task| !task.is_finished());
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// The Cordis plugin form of the webserver.
pub struct WebServerPlugin;

#[async_trait]
impl Plugin for WebServerPlugin {
    fn name(&self) -> Option<&'static str> {
        Some(NAME)
    }

    async fn apply(&self, ctx: &Context, config: ArcValue) -> Result<(), PluginError> {
        let config =
            Config::from_arcvalue(&config).map_err(|error| PluginError::new(arc(error)))?;
        WebServer::install(ctx, config)
            .await
            .map(|_| ())
            .map_err(|error| PluginError::new(arc(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_compression_config_defaults_to_none_and_validates_values() {
        let config = Config::from_value(&serde_json::json!({"host": "127.0.0.1", "port": 3080}))
            .expect("minimal config");
        assert_eq!(config.websocket_compression, WebsocketCompression::None);
        let config = Config::from_value(&serde_json::json!(
            {"host": "127.0.0.1", "port": 3080, "websocketCompression": "deflate"}
        ))
        .expect("deflate config");
        assert_eq!(config.websocket_compression, WebsocketCompression::Deflate);
        let config = Config::from_value(&serde_json::json!(
            {"host": "127.0.0.1", "port": 3080, "websocketCompression": "none"}
        ))
        .expect("explicit none");
        assert_eq!(config.websocket_compression, WebsocketCompression::None);
        assert!(
            Config::from_value(&serde_json::json!(
                {"host": "127.0.0.1", "port": 3080, "websocketCompression": "gzip"}
            ))
            .is_err(),
            "unknown modes must be rejected"
        );
    }

    #[test]
    fn websocket_upgrade_config_preserves_hyper_handshake_bytes() {
        let config = websocket_server_config();
        assert!(config.write_buffer_size >= 128 * 1024);
        assert_eq!(config.max_write_buffer_size, usize::MAX);
    }

    #[tokio::test]
    async fn completed_transport_handles_are_pruned_without_aborting_live_work() {
        let completed = tokio::spawn(async {});
        while !completed.is_finished() {
            tokio::task::yield_now().await;
        }
        let live = tokio::spawn(futures::future::pending::<()>());
        let mut tasks = vec![completed, live];

        prune_finished_tasks(&mut tasks);

        assert_eq!(tasks.len(), 1);
        assert!(!tasks[0].is_finished());
        tasks[0].abort();
    }
}
