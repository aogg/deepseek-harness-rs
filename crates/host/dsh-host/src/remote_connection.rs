//! Remote connection (`设置 → 远程连接`): browser authentication, one-use QR
//! login tickets, login links carrying the process token, pairing requests,
//! and signed-in device management.
//!
//! A browser is an owner when either:
//! - its TCP peer is loopback (same-machine desktop/browser/tests stay
//!   backward compatible without any token flow), or
//! - it presents a valid signed session cookie (issued by a token link, a QR
//!   redemption, or an owner-approved pairing request).
//!
//! Unauthenticated browsers only see the anonymous login page (token input,
//! QR redemption, and pairing request UI). All application API and asset
//! routes require an owner session.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dsh_host_webserver::{
    PeerAddr, RouteDisposer, WebRequest, WebResponse, WebRoute, WebRouteKind, WebServer,
};
use http::{Method, Response, StatusCode, header};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TICKET_LIFETIME_MS: u64 = 120_000;
const STATUS_POLL_INTERVAL_MS: u64 = 1_000;
const PAIRING_TTL_MS: u64 = 300_000;
const PAIRING_MAX_REQUESTS: usize = 32;
const PAIRING_REQUEST_INTERVAL_MS: u64 = 1_000;
const PAIRING_POLL_INTERVAL_MS: u64 = 2_000;
const COOKIE_MAX_AGE_DAYS: u64 = 30;
const SESSION_LIVE_WINDOW_MS: u64 = 45_000;
const QR_MAX_BYTES: usize = 2331;
const PAIRING_ADMISSION_PREPARE_WINDOW_MS: u64 = 120_000;
const PAIRING_CLIENT_JS: &str = include_str!("../assets/remote-pairing-client.js");
const AUTHENTICATION_JS: &str = include_str!("../assets/remote-authentication.js");

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn random_bytes_32() -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    out[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    out
}

fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes_32())
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 64;
    let mut normalized = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        normalized[..digest.len()].copy_from_slice(&digest);
    } else {
        normalized[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(BLOCK + message.len());
    for byte in &normalized {
        inner.push(byte ^ 0x36);
    }
    inner.extend_from_slice(message);
    let inner_hash = Sha256::digest(&inner);
    let mut outer = Vec::with_capacity(BLOCK + inner_hash.len());
    for byte in &normalized {
        outer.push(byte ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    Sha256::digest(&outer).to_vec()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(value) = u8::from_str_radix(hex, 16)
            {
                out.push(value);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(key) == name {
            return Some(percent_decode(value));
        }
    }
    None
}

fn request_host(request: &WebRequest) -> Option<String> {
    request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

fn peer_addr(request: &WebRequest) -> Option<SocketAddr> {
    request.extensions().get::<PeerAddr>().map(|peer| peer.0)
}

fn request_is_loopback_peer(request: &WebRequest) -> bool {
    peer_addr(request).is_some_and(|peer| peer.ip().is_loopback())
}

fn user_agent(request: &WebRequest) -> String {
    request
        .headers()
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string()
}

#[derive(Debug, Clone)]
struct UrlInfo {
    scheme: String,
    host: String,
    /// `host` or `host:port`, default ports omitted (WHATWG `URL.host`).
    authority: String,
    /// Directory root URL with a trailing `/` and no query/fragment.
    root: String,
}

fn is_ipv6_literal(host: &str) -> bool {
    host.starts_with('[') && host.ends_with(']')
}

fn parse_http_url(raw: &str) -> Option<UrlInfo> {
    let raw = raw.trim();
    let (scheme, rest) = if let Some(rest) = raw.strip_prefix("http://") {
        ("http", rest)
    } else if let Some(rest) = raw.strip_prefix("https://") {
        ("https", rest)
    } else {
        return None;
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority_raw, path_raw) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if authority_raw.is_empty() || authority_raw.contains('@') {
        return None;
    }
    let (host_raw, port) = if is_ipv6_literal(authority_raw) || authority_raw.starts_with('[') {
        let end = authority_raw.find(']')?;
        let host = authority_raw[..=end].to_string();
        let remainder = &authority_raw[end + 1..];
        let port = if let Some(port) = remainder.strip_prefix(':') {
            Some(port.parse::<u16>().ok()?)
        } else if remainder.is_empty() {
            None
        } else {
            return None;
        };
        (host, port)
    } else if let Some((host, port)) = authority_raw.rsplit_once(':') {
        let port = port.parse::<u16>().ok()?;
        (host.to_string(), Some(port))
    } else {
        (authority_raw.to_string(), None)
    };
    if host_raw.is_empty() {
        return None;
    }
    let host = host_raw.to_ascii_lowercase();
    let default_port = if scheme == "https" { 443 } else { 80 };
    let authority = match port {
        Some(port) if port != default_port => format!("{host}:{port}"),
        _ => host.clone(),
    };
    let mut path = path_raw.to_string();
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    if !path.ends_with('/') {
        path.push('/');
    }
    let root = format!("{scheme}://{authority}{path}");
    Some(UrlInfo {
        scheme: scheme.to_string(),
        host,
        authority,
        root,
    })
}

pub(crate) fn normalize_public_url(raw: &str) -> Result<String, String> {
    let info = parse_http_url(raw)
        .ok_or_else(|| format!("--public-url must be an absolute http(s) URL, got {raw:?}"))?;
    Ok(info.root)
}

struct Deployment {
    url: String,
    availability: &'static str,
    login_url_allowed: bool,
}

fn deployment_for(advertised_url: &str, trust: &crate::WebTrustPolicy) -> Deployment {
    let Some(info) = parse_http_url(advertised_url) else {
        return Deployment {
            url: advertised_url.to_string(),
            availability: "unreachable-host",
            login_url_allowed: false,
        };
    };
    let host = info.host.as_str();
    if host.ends_with(".localhost") || host == "[::]" || host == "0.0.0.0" {
        return Deployment {
            url: info.root,
            availability: "unreachable-host",
            login_url_allowed: false,
        };
    }
    let login_url_allowed = trust.allows_authority(&info.authority);
    let loopback_host = host == "localhost"
        || host == "[::1]"
        || host.strip_prefix("127.").is_some_and(|rest| {
            rest.split('.').count() == 3 && rest.split('.').all(|part| part.parse::<u8>().is_ok())
        });
    let availability = if loopback_host {
        "unreachable-host"
    } else if login_url_allowed {
        "available"
    } else {
        "untrusted-host"
    };
    Deployment {
        url: info.root,
        availability,
        login_url_allowed,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserSession {
    id: String,
    device_id: String,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    browser: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    method: String,
    issued_at: u64,
    expires_at: u64,
    #[serde(default)]
    revoked: bool,
    #[serde(skip, default)]
    last_seen_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedState {
    version: u32,
    secret: String,
    #[serde(default)]
    sessions: Vec<BrowserSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketState {
    Pending,
    Used,
    Expired,
    Cancelled,
}

impl TicketState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Used => "used",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }
}

struct Ticket {
    id: String,
    digest: Vec<u8>,
    expires_at: u64,
    state: TicketState,
}

#[derive(Debug, Clone)]
enum PairingOutcome {
    Pending,
    Approved,
    Denied,
    Cancelled,
    Completed { cookie: String },
}

struct PairingRecord {
    id: String,
    device_id: String,
    code: String,
    secret: String,
    authority: String,
    source_ip: Option<String>,
    platform: Option<String>,
    browser: Option<String>,
    model: Option<String>,
    expires_at: u64,
    next_poll_at: u64,
    outcome: PairingOutcome,
}

struct Inner {
    persisted: PersistedState,
    secret: [u8; 32],
    ticket: Option<Ticket>,
    pairing: Vec<PairingRecord>,
    logging_out: HashSet<String>,
    next_pairing_creation_at: u64,
}

/// Browser-facing launch authentication published by the remote-connection
/// plugin: the advertised application root and this process's one-use launch
/// token. The web launcher turns these into the printed/opened entry URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAuth {
    base_url: String,
    process_token: String,
}

impl RemoteAuth {
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Add this process's launch token to the clean application URL, keeping
    /// any configured public prefix (official `authenticatedUrl`).
    pub fn authenticated_url(&self) -> String {
        let end = self
            .base_url
            .find(['?', '#'])
            .unwrap_or(self.base_url.len());
        let base = &self.base_url[..end];
        let base = if let Some(scheme_end) = base.find("://") {
            let after = &base[scheme_end + 3..];
            if after.contains('/') {
                base.to_string()
            } else {
                format!("{base}/")
            }
        } else {
            base.to_string()
        };
        let separator = if base.contains('?') { '&' } else { '?' };
        format!("{base}{separator}token={}", self.process_token)
    }
}

#[derive(Clone, Default)]
struct LocalIdentity {
    platform: Option<String>,
    platform_version: Option<String>,
    browser: Option<Value>,
    model: Option<String>,
}

struct RemoteConnection {
    inner: Mutex<Inner>,
    path: PathBuf,
    process_token: String,
    deployment: Deployment,
    trust: crate::WebTrustPolicy,
    reported_identity: Mutex<LocalIdentity>,
    started_at: u64,
}

fn load_or_create(path: &Path) -> (PersistedState, [u8; 32]) {
    if let Ok(text) = std::fs::read_to_string(path)
        && let Ok(parsed) = serde_json::from_str::<PersistedState>(&text)
        && let Ok(secret) = URL_SAFE_NO_PAD.decode(parsed.secret.as_bytes())
        && secret.len() == 32
    {
        let mut key = [0u8; 32];
        key.copy_from_slice(&secret);
        return (parsed, key);
    }
    let key = random_bytes_32();
    let persisted = PersistedState {
        version: 1,
        secret: URL_SAFE_NO_PAD.encode(key),
        sessions: Vec::new(),
    };
    (persisted, key)
}

impl RemoteConnection {
    fn save_locked(&self, persisted: &PersistedState) -> bool {
        let Some(parent) = self.path.parent() else {
            return false;
        };
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("dsh-remote-connection: create state directory failed: {error}");
            return false;
        }
        let Ok(text) = serde_json::to_string_pretty(persisted) else {
            return false;
        };
        let temp = self.path.with_extension("json.tmp");
        if let Err(error) = std::fs::write(&temp, text) {
            eprintln!("dsh-remote-connection: write state failed: {error}");
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600));
        }
        if let Err(error) = std::fs::rename(&temp, &self.path) {
            eprintln!("dsh-remote-connection: persist state failed: {error}");
            return false;
        }
        true
    }

    fn cookie_name(&self, authority: &str) -> String {
        let digest = Sha256::digest(authority.as_bytes());
        format!("dsh-remote-{}", URL_SAFE_NO_PAD.encode(&digest[..18]))
    }

    fn authority_for_request(&self, request: &WebRequest) -> String {
        request_host(request).unwrap_or_else(|| {
            parse_http_url(&self.deployment.url)
                .map(|info| info.authority)
                .unwrap_or_default()
        })
    }

    fn origin_for_request(&self, request: &WebRequest) -> String {
        let scheme = parse_http_url(&self.deployment.url)
            .map(|info| info.scheme)
            .unwrap_or_else(|| "http".to_string());
        format!("{scheme}://{}", self.authority_for_request(request))
    }

    fn sign_cookie(&self, sid: &str, exp: u64) -> String {
        let payload = format!("v1.{sid}.{exp}");
        let signature = hmac_sha256(&self.secret(), payload.as_bytes());
        format!("{payload}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    fn secret(&self) -> [u8; 32] {
        self.inner.lock().secret
    }

    fn cookie_value_from_request(&self, request: &WebRequest) -> Option<String> {
        let name = self.cookie_name(&self.authority_for_request(request));
        let cookies = request.headers().get(header::COOKIE)?.to_str().ok()?;
        for part in cookies.split(';') {
            let part = part.trim();
            if let Some((key, value)) = part.split_once('=')
                && key.trim() == name
            {
                return Some(value.trim().to_string());
            }
        }
        None
    }

    fn session_from_request(&self, request: &WebRequest) -> Option<BrowserSession> {
        let value = self.cookie_value_from_request(request)?;
        let parts: Vec<&str> = value.split('.').collect();
        if parts.len() != 4 || parts[0] != "v1" {
            return None;
        }
        let sid = parts[1];
        let exp: u64 = parts[2].parse().ok()?;
        let now = now_ms();
        if exp <= now {
            return None;
        }
        let expected = self.sign_cookie(sid, exp);
        if !constant_time_eq(expected.as_bytes(), value.as_bytes()) {
            return None;
        }
        let inner = self.inner.lock();
        inner
            .persisted
            .sessions
            .iter()
            .find(|session| {
                session.id == sid
                    && !session.revoked
                    && session.expires_at > now
                    && session.expires_at == exp
            })
            .cloned()
    }

    fn is_owner(&self, request: &WebRequest) -> bool {
        request_is_loopback_peer(request) || self.session_from_request(request).is_some()
    }

    fn touch_session(&self, request: &WebRequest) {
        if request_is_loopback_peer(request) {
            return;
        }
        let Some(cookie) = self.cookie_value_from_request(request) else {
            return;
        };
        let Some(sid) = cookie.split('.').nth(1) else {
            return;
        };
        let mut inner = self.inner.lock();
        if let Some(session) = inner
            .persisted
            .sessions
            .iter_mut()
            .find(|session| session.id == sid && !session.revoked)
        {
            session.last_seen_at = now_ms();
        }
    }

    fn expire_ticket_locked(inner: &mut Inner, now: u64) {
        if let Some(ticket) = inner.ticket.as_mut()
            && ticket.state == TicketState::Pending
            && now >= ticket.expires_at
        {
            ticket.state = TicketState::Expired;
        }
    }

    fn ticket_state(&self, id: Option<&str>) -> &'static str {
        let Some(id) = id else {
            return "none";
        };
        let mut inner = self.inner.lock();
        Self::expire_ticket_locked(&mut inner, now_ms());
        match inner.ticket.as_ref() {
            Some(ticket) if ticket.id == id => ticket.state.as_str(),
            Some(_) => "replaced",
            None => "none",
        }
    }

    fn consume_ticket(&self, token: &str) -> bool {
        let mut inner = self.inner.lock();
        Self::expire_ticket_locked(&mut inner, now_ms());
        let digest = Sha256::digest(token.as_bytes()).to_vec();
        let Some(ticket) = inner.ticket.as_mut() else {
            return false;
        };
        if ticket.state != TicketState::Pending || !constant_time_eq(&ticket.digest, &digest) {
            return false;
        }
        ticket.state = TicketState::Used;
        true
    }

    fn prune_pairing_locked(inner: &mut Inner, now: u64) {
        let expired_ids: Vec<String> = inner
            .pairing
            .iter()
            .filter(|record| record.expires_at <= now)
            .map(|record| record.id.clone())
            .collect();
        for id in expired_ids {
            inner.pairing.retain(|record| record.id != id);
        }
    }

    fn create_pairing(
        &self,
        authority: &str,
        source_ip: Option<String>,
        identity: (Option<String>, Option<String>, Option<String>),
        id: &str,
        secret: &str,
    ) -> Result<Value, (StatusCode, Value)> {
        let now = now_ms();
        let mut inner = self.inner.lock();
        Self::prune_pairing_locked(&mut inner, now);
        if let Some(existing) = inner.pairing.iter().find(|record| record.id == id) {
            if existing.authority != authority
                || !constant_time_eq(existing.secret.as_bytes(), secret.as_bytes())
            {
                return Err((StatusCode::BAD_REQUEST, json!({"status": "invalid"})));
            }
            return Ok(json!({
                "id": existing.id,
                "code": existing.code,
                "secret": existing.secret,
                "authority": existing.authority,
                "sourceIp": existing.source_ip,
                "expiresInMs": existing.expires_at.saturating_sub(now),
                "pollIntervalMs": PAIRING_POLL_INTERVAL_MS,
            }));
        }
        if now < inner.next_pairing_creation_at || inner.pairing.len() >= PAIRING_MAX_REQUESTS {
            return Err((StatusCode::TOO_MANY_REQUESTS, json!({"status": "busy"})));
        }
        const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
        let random = random_bytes_32();
        let mut code = String::with_capacity(8);
        for byte in &random[..8] {
            code.push(ALPHABET[(*byte & 31) as usize] as char);
        }
        if inner.pairing.iter().any(|record| record.code == code) {
            code = random_token()[..8].to_uppercase();
        }
        let (platform, browser, model) = identity;
        let record = PairingRecord {
            id: id.to_string(),
            device_id: uuid::Uuid::new_v4().to_string(),
            code: code.clone(),
            secret: secret.to_string(),
            authority: authority.to_string(),
            source_ip,
            platform,
            browser,
            model,
            expires_at: now + PAIRING_TTL_MS,
            next_poll_at: now + PAIRING_POLL_INTERVAL_MS,
            outcome: PairingOutcome::Pending,
        };
        inner.next_pairing_creation_at = now + PAIRING_REQUEST_INTERVAL_MS;
        let response = json!({
            "id": id,
            "code": code,
            "secret": secret,
            "authority": authority,
            "sourceIp": record.source_ip.clone(),
            "expiresInMs": PAIRING_TTL_MS,
            "pollIntervalMs": PAIRING_POLL_INTERVAL_MS,
        });
        inner.pairing.push(record);
        Ok(response)
    }

    fn poll_pairing(
        &self,
        authority: &str,
        cookie_authority: &str,
        id: &str,
        secret: &str,
        cancel: bool,
    ) -> (StatusCode, Value, Option<String>) {
        let now = now_ms();
        let mut inner = self.inner.lock();
        Self::prune_pairing_locked(&mut inner, now);
        let Some(index) = inner.pairing.iter().position(|record| record.id == id) else {
            return (StatusCode::OK, json!({"status": "expired"}), None);
        };
        if inner.pairing[index].authority != authority
            || !constant_time_eq(inner.pairing[index].secret.as_bytes(), secret.as_bytes())
        {
            return (StatusCode::OK, json!({"status": "expired"}), None);
        }
        if cancel {
            {
                let record = &mut inner.pairing[index];
                if !matches!(
                    record.outcome,
                    PairingOutcome::Completed { .. } | PairingOutcome::Denied
                ) {
                    record.outcome = PairingOutcome::Cancelled;
                }
            }
            let record = &inner.pairing[index];
            let status = match &record.outcome {
                PairingOutcome::Pending => "pending",
                PairingOutcome::Approved => "approved",
                PairingOutcome::Denied => "denied",
                PairingOutcome::Cancelled => "cancelled",
                PairingOutcome::Completed { .. } => "completed",
            };
            let cookie = match &record.outcome {
                PairingOutcome::Completed { cookie } => Some(cookie.clone()),
                _ => None,
            };
            return (StatusCode::OK, json!({"status": status}), cookie);
        }
        if now < inner.pairing[index].next_poll_at {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"status": "slow-down"}),
                None,
            );
        }
        inner.pairing[index].next_poll_at = now + PAIRING_POLL_INTERVAL_MS;
        match inner.pairing[index].outcome.clone() {
            PairingOutcome::Pending => (StatusCode::OK, json!({"status": "pending"}), None),
            PairingOutcome::Denied => (StatusCode::OK, json!({"status": "denied"}), None),
            PairingOutcome::Cancelled => (StatusCode::OK, json!({"status": "cancelled"}), None),
            PairingOutcome::Approved => {
                let record = &inner.pairing[index];
                let identity = (
                    record.platform.clone(),
                    record.browser.clone(),
                    record.model.clone(),
                );
                let device_id = record.device_id.clone();
                drop(inner);
                match self.issue_session_raw("pairing", identity, cookie_authority, Some(device_id)) {
                    Ok(cookie) => {
                        let mut inner = self.inner.lock();
                        if let Some(record) =
                            inner.pairing.iter_mut().find(|record| record.id == id)
                        {
                            record.outcome = PairingOutcome::Completed {
                                cookie: cookie.clone(),
                            };
                        }
                        (StatusCode::OK, json!({"status": "completed"}), Some(cookie))
                    }
                    Err(_) => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        json!({"status": "unavailable"}),
                        None,
                    ),
                }
            }
            PairingOutcome::Completed { cookie } => {
                (StatusCode::OK, json!({"status": "completed"}), Some(cookie))
            }
        }
    }

    fn pairing_requests(&self) -> Value {
        let now = now_ms();
        let mut inner = self.inner.lock();
        Self::prune_pairing_locked(&mut inner, now);
        let requests: Vec<Value> = inner
            .pairing
            .iter()
            .filter(|record| matches!(record.outcome, PairingOutcome::Pending))
            .map(|record| {
                json!({
                    "id": record.id,
                    "code": record.code,
                    "authority": record.authority,
                    "sourceIp": record.source_ip,
                    "expiresInMs": record.expires_at.saturating_sub(now),
                })
            })
            .collect();
        json!({"requests": requests, "pollIntervalMs": PAIRING_POLL_INTERVAL_MS})
    }

    fn decide_pairing(&self, id: &str, decision: &str) -> Value {
        let now = now_ms();
        let mut inner = self.inner.lock();
        Self::prune_pairing_locked(&mut inner, now);
        let Some(record) = inner.pairing.iter_mut().find(|record| record.id == id) else {
            return json!({"status": "unavailable"});
        };
        if matches!(record.outcome, PairingOutcome::Pending) {
            record.outcome = if decision == "allow" {
                PairingOutcome::Approved
            } else {
                PairingOutcome::Denied
            };
            record.next_poll_at = 0;
        }
        let status = match record.outcome {
            PairingOutcome::Approved => "approved",
            PairingOutcome::Denied => "denied",
            _ => "unavailable",
        };
        json!({"status": status})
    }

    fn devices(
        &self,
        current_session: Option<BrowserSession>,
        local_is_current: bool,
        local_identity: LocalIdentity,
    ) -> Value {
        let now = now_ms();
        let current_device_id = current_session
            .as_ref()
            .map(|session| session.device_id.clone())
            .or_else(|| local_is_current.then(|| "local".to_string()));
        let mut inner = self.inner.lock();
        Self::prune_pairing_locked(&mut inner, now);
        let mut grouped: std::collections::BTreeMap<String, (BrowserSession, Vec<BrowserSession>)> =
            std::collections::BTreeMap::new();
        for session in &inner.persisted.sessions {
            if session.revoked || session.expires_at <= now {
                continue;
            }
            grouped
                .entry(session.device_id.clone())
                .or_insert_with(|| (session.clone(), Vec::new()))
                .1
                .push(session.clone());
        }
        if let Some(current) = &current_session
            && !grouped.contains_key(&current.device_id)
        {
            grouped.insert(
                current.device_id.clone(),
                (current.clone(), vec![current.clone()]),
            );
        }
        let mut devices: Vec<Value> = Vec::new();
        if local_is_current {
            devices.push(json!({
                "id": "local",
                "kind": "browser",
                "platform": local_identity.platform,
                "platformVersion": local_identity.platform_version,
                "browser": local_identity.browser,
                "model": local_identity.model,
                "lastLoginAt": self.started_at,
                "states": [{"source": "dsh/gateway", "status": "live"}],
            }));
        }
        let bound_ids: HashSet<String> = grouped.keys().cloned().collect();
        let mut remote_rows: Vec<(u64, Value)> = grouped
            .into_iter()
            .map(|(device_id, (latest, sessions))| {
                let is_current = current_device_id.as_deref() == Some(device_id.as_str());
                let seen = sessions.iter().any(|session| session.last_seen_at > 0);
                let recent = sessions.iter().any(|session| {
                    session.last_seen_at > 0
                        && now.saturating_sub(session.last_seen_at) <= SESSION_LIVE_WINDOW_MS
                });
                let live = is_current || recent;
                let last_login_at = sessions
                    .iter()
                    .map(|session| session.issued_at)
                    .max()
                    .unwrap_or(latest.issued_at);
                let preparing = !seen
                    && now.saturating_sub(last_login_at) <= PAIRING_ADMISSION_PREPARE_WINDOW_MS;
                let states = if live {
                    json!([{"source": "dsh/gateway", "status": "live"}])
                } else if preparing {
                    json!([{"source": "dsh/admission", "status": "preparing"}])
                } else {
                    json!([{"source": "dsh/gateway", "status": "disconnected"}])
                };
                let row = json!({
                    "id": device_id,
                    "kind": "browser",
                    "platform": latest.platform,
                    "browser": latest.browser,
                    "model": latest.model,
                    "lastLoginAt": last_login_at,
                    "states": states,
                });
                (last_login_at, row)
            })
            .collect();
        remote_rows.sort_by(|a, b| b.0.cmp(&a.0));
        devices.extend(remote_rows.into_iter().map(|(_, row)| row));
        let pending_rows: Vec<Value> = inner
            .pairing
            .iter()
            .filter(|record| {
                matches!(
                    record.outcome,
                    PairingOutcome::Pending | PairingOutcome::Approved
                ) && !bound_ids.contains(&record.device_id)
            })
            .map(|record| {
                json!({
                    "id": record.device_id,
                    "kind": "browser",
                    "platform": record.platform,
                    "browser": record.browser,
                    "model": record.model,
                    "lastLoginAt": Value::Null,
                    "states": [{"source": "dsh/admission", "status": "pending"}],
                })
            })
            .collect();
        // Pairing row is only shown when no authenticated binding exists for that device.
        devices.extend(pending_rows);
        json!({
            "currentDeviceId": current_device_id.unwrap_or_default(),
            "devices": devices,
        })
    }

    fn logout_device(
        &self,
        device_id: &str,
        current_device_id: Option<&str>,
    ) -> Result<Value, (StatusCode, Value)> {
        let Some(current_device_id) = current_device_id else {
            return Err((
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "识别出当前浏览器后才能退出其他设备的登录",
                    "code": "device-hub/device-required",
                }),
            ));
        };
        if current_device_id == device_id {
            return Err((
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "不能退出当前设备的登录",
                    "code": "device-hub/current-device",
                }),
            ));
        }
        let now = now_ms();
        let mut inner = self.inner.lock();
        Self::prune_pairing_locked(&mut inner, now);
        if inner.logging_out.contains(device_id) {
            return Ok(json!({"status": "rejected", "reason": "in-progress"}));
        }
        let has_sessions = inner.persisted.sessions.iter().any(|session| {
            session.device_id == device_id && !session.revoked && session.expires_at > now
        });
        if !has_sessions {
            let has_pending = inner.pairing.iter().any(|record| {
                record.device_id == device_id && matches!(record.outcome, PairingOutcome::Pending | PairingOutcome::Approved)
            });
            let reason = if has_pending { "no-known-issuer" } else { "not-found" };
            return Ok(json!({"status": "rejected", "reason": reason}));
        }
        for session in &mut inner.persisted.sessions {
            if session.device_id == device_id && !session.revoked {
                session.revoked = true;
            }
        }
        inner.logging_out.insert(device_id.to_string());
        let persisted = inner.persisted.clone();
        drop(inner);
        let saved = self.save_locked(&persisted);
        self.inner.lock().logging_out.remove(device_id);
        if saved {
            Ok(json!({
                "status": "completed",
                "deviceId": device_id,
                "issuers": [{"issuer": "remote-connection", "state": "revoked"}],
            }))
        } else {
            Ok(json!({
                "status": "failed",
                "deviceId": device_id,
                "issuers": [{"issuer": "remote-connection", "state": "failed"}],
            }))
        }
    }

    fn status(&self, ticket_id: Option<&str>) -> Value {
        json!({
            "url": self.deployment.url,
            "availability": self.deployment.availability,
            "loginUrlAllowed": self.deployment.login_url_allowed,
            "ticket": self.ticket_state(ticket_id),
            "pollIntervalMs": STATUS_POLL_INTERVAL_MS,
        })
    }

    fn create_ticket(&self) -> Result<Value, (StatusCode, Value)> {
        if self.deployment.availability != "available" {
            return Err((
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "当前地址无法用于跨设备登录，请用另一台设备能访问的地址重新启动服务",
                    "code": "remote-connection/unavailable",
                    "reason": self.deployment.availability,
                }),
            ));
        }
        let token = random_token();
        let url = format!("{}?login=qr#{}", self.deployment.url, token);
        if url.len() > QR_MAX_BYTES {
            return Err((
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "访问地址过长，无法生成二维码",
                    "code": "remote-connection/url-too-long",
                }),
            ));
        }
        let code = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M)
            .map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({"error": format!("无法生成二维码：{error}"), "code": "remote-connection/qr-failed"}),
                )
            })?;
        let svg = code
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(240, 240)
            .quiet_zone(true)
            .dark_color(qrcode::render::svg::Color("#111827"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .build();
        // Strip the XML declaration so the markup can be embedded directly via innerHTML.
        let svg = svg
            .find("<svg")
            .map(|index| svg[index..].to_string())
            .unwrap_or(svg);
        let id = uuid::Uuid::new_v4().to_string();
        let digest = Sha256::digest(token.as_bytes()).to_vec();
        let mut inner = self.inner.lock();
        inner.ticket = Some(Ticket {
            id: id.clone(),
            digest,
            expires_at: now_ms() + TICKET_LIFETIME_MS,
            state: TicketState::Pending,
        });
        Ok(json!({
            "id": id,
            "url": url,
            "lifetimeMs": TICKET_LIFETIME_MS,
            "qrSvg": svg,
        }))
    }

    fn cancel_ticket(&self, id: &str) -> Value {
        let mut inner = self.inner.lock();
        Self::expire_ticket_locked(&mut inner, now_ms());
        if let Some(ticket) = inner.ticket.as_mut()
            && ticket.id == id
            && ticket.state == TicketState::Pending
        {
            ticket.state = TicketState::Cancelled;
        }
        drop(inner);
        json!({"ticket": self.ticket_state(Some(id))})
    }

    fn login_url(&self) -> Result<Value, (StatusCode, Value)> {
        if !self.deployment.login_url_allowed {
            return Err((
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "当前地址未配置为可信主机，无法生成登录链接",
                    "code": "remote-connection/token-unavailable",
                }),
            ));
        }
        let url = format!("{}?token={}", self.deployment.url, self.process_token);
        Ok(json!({"url": url}))
    }
}

/// Copy for Remote's anonymous pages, before Client plugins load.
fn authentication_locales() -> Value {
    json!({
        "en": {
            "productName": "HARNESS",
            "pending": "Signing in…",
            "invalid": "This QR code is invalid, expired, or already used. Generate a new code on a signed-in device, or use another sign-in method.",
            "forbidden": "QR sign-in is blocked for this address. Use another sign-in method, or ask the Host operator to check access settings.",
            "unavailable": "QR sign-in is unavailable. Use another sign-in method, or contact the Host operator.",
            "failed": "QR sign-in failed. Use another sign-in method, or generate a new QR code on a signed-in device.",
            "networkFailed": "Could not confirm QR sign-in. Check your connection and open the app to check, or use another sign-in method.",
            "open": "Open the app",
            "authenticationTitle": "Connect to this Host",
            "authenticationDescription": "Use one of the methods below to sign in.",
            "authenticationUnavailable": "No sign-in method is available. Contact the Host operator.",
            "pairingScriptRequired": "JavaScript is required to request device pairing.",
            "tokenLabel": "Enter a login token or link",
            "tokenPlaceholder": "{url}?token=xxx",
            "tokenPlaceholderFallbackUrl": "http://<ip>:<port>/",
            "tokenHint": "On a signed-in device, copy the link from Settings → Remote connection and paste it here.",
            "tokenInvalid": "This login token is invalid or expired. Paste a current token and try again.",
            "tokenFailed": "Sign-in could not be confirmed. Try again or contact the Host operator.",
            "tokenSubmit": "Continue",
            "tokenPending": "Signing in…",
        },
        "zh": {
            "productName": "HARNESS",
            "pending": "正在登录…",
            "invalid": "此二维码无效、已过期或已使用，请在已登录的设备上生成新的二维码，或使用其他登录方式",
            "forbidden": "此地址不允许扫码登录，请使用其他登录方式，或联系 Host 管理者检查访问设置",
            "unavailable": "扫码登录暂不可用，请使用其他登录方式，或联系 Host 管理者",
            "failed": "扫码登录失败，请使用其他登录方式，或在已登录的设备上生成新的二维码",
            "networkFailed": "无法确认扫码登录结果，请检查网络并打开应用确认，或使用其他登录方式",
            "open": "打开应用",
            "authenticationTitle": "连接到此 Host",
            "authenticationDescription": "请用以下任意方式验证登录",
            "authenticationUnavailable": "没有可用的登录方式，请联系 Host 管理者",
            "pairingScriptRequired": "申请设备配对需要启用 JavaScript",
            "tokenLabel": "输入登录令牌或链接",
            "tokenPlaceholder": "{url}?token=xxx",
            "tokenPlaceholderFallbackUrl": "http://<ip>:<port>/",
            "tokenHint": "在已登录设备的「设置 → 远程连接」中复制链接，粘贴到此处",
            "tokenInvalid": "此登录令牌无效或已过期，请粘贴新的令牌后重试",
            "tokenFailed": "无法确认登录结果，请重试或联系 Host 管理者",
            "tokenSubmit": "继续",
            "tokenPending": "正在登录…",
        },
    })
}

/// Login page HTML rendered for anonymous browsers and QR links.
fn render_login_page(_advertised_url: &str, _qr_mode: bool, token_invalid: bool) -> String {
    let config = json!({
        "locales": authentication_locales(),
        "tokenInvalid": token_invalid,
    })
    .to_string()
    .replace('<', "\\u003c");
    let template = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta name="referrer" content="no-referrer"><meta name="robots" content="noindex"><title>Connect to this Host</title><style>
:root{color-scheme:light dark;font-family:var(--dsw-font-family,-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Hiragino Sans GB','Microsoft YaHei','Helvetica Neue',Helvetica,Arial,sans-serif);-webkit-font-smoothing:antialiased;-moz-osx-font-smoothing:grayscale;background:light-dark(#fafafa,#171717);color:light-dark(#222,#eee)}
body{margin:0;min-height:100dvh}
.page{display:flex;align-items:center;justify-content:center;box-sizing:border-box;min-height:100dvh;padding:max(24px,env(safe-area-inset-top)) max(16px,env(safe-area-inset-right)) max(24px,env(safe-area-inset-bottom)) max(16px,env(safe-area-inset-left))}
.card{display:flex;flex-direction:column;gap:12px;box-sizing:border-box;min-width:0;width:100%;max-width:360px}
.methods{display:grid;gap:24px}
.card:not(:has(.methods)),.methods>*{box-sizing:border-box;min-width:0;padding:24px;border:.5px solid color-mix(in srgb,currentColor 16%,transparent);border-radius:var(--dsw-radius-lg,12px);background:light-dark(#fff,#232324)}
.card[hidden],.pending[hidden]{display:none}
body[data-qr-pending]{background:light-dark(#fff,#171717)}
.pending{display:flex;flex-direction:column;align-items:center;gap:16px;text-align:center}
.wordmark{font-size:16px;line-height:24px;font-weight:500;letter-spacing:.08em;color:light-dark(#0f1115,#f9fafb)}
.pending-status{font-size:12px;line-height:18px;color:light-dark(#81858c,#adb2b8)}
.spinner{box-sizing:border-box;width:24px;height:24px;border:2px solid light-dark(rgb(0 0 0 / 10%),rgb(255 255 255 / 12%));border-top-color:light-dark(#0f1115,#f9fafb);border-radius:50%;corner-shape:round;animation:spin .8s linear infinite}
@keyframes spin{to{transform:rotate(360deg)}}
@media(prefers-reduced-motion:reduce){.spinner{animation:none}}
h1{margin:0;font-size:20px;line-height:1.3;font-weight:500}
p{margin:0;font-size:14px;line-height:1.5;overflow-wrap:anywhere}
.description,.hint{color:color-mix(in srgb,currentColor 72%,transparent)}
form{display:flex;flex-direction:column;gap:12px;min-width:0}
form h2{margin:0;font-size:14px;line-height:1.5;font-weight:500}
form label{font:inherit;color:inherit}
input,button{box-sizing:border-box;min-width:0;min-height:44px;padding:8px 12px;font:inherit;font-size:14px;line-height:1.5;border-radius:8px}
input{width:100%;line-height:22px;color:inherit;background:light-dark(#fafafa,#1b1b1c);border:.5px solid color-mix(in srgb,currentColor 16%,transparent);outline:none}
input::placeholder{color:var(--dsw-alias-label-caption,light-dark(#adb2b8,#81858c));opacity:1}
input:focus{border-color:var(--dsw-alias-state-business-primary,light-dark(#4176e6,#7aaaff))}
input[aria-invalid='true']{border:1px solid light-dark(#ec1313,#f25a5a)}
.error{font-size:13px;line-height:1.5;color:light-dark(#ec1313,#f25a5a)}
.error:empty{display:none}
.notice{display:flex;flex-direction:column;gap:8px;padding:12px;border:.5px solid color-mix(in srgb,currentColor 16%,transparent);border-radius:8px;background:light-dark(#f5f5f5,#2a2a2b)}
.notice[hidden]{display:none}
.notice[data-state="error"]{color:light-dark(#a10c0c,#ffb3b3);border-color:light-dark(#f5b5b5,#8c3030);background:light-dark(#fff3f3,#381e1e)}
.notice a{padding:0;font-size:13px}
button{cursor:pointer;font-weight:500;color:light-dark(#fff,#222);background:light-dark(#222,#eee);border:0}
button:disabled{cursor:wait;opacity:.6}
a{color:inherit;text-underline-offset:3px;padding:8px 0;font-size:14px;line-height:1.5}
button:focus-visible,a:focus-visible{outline:2px solid currentColor;outline-offset:2px}
@media(hover:hover){button:not(:disabled):hover{background:light-dark(#3c3c3d,#d4d4d4)}}
@media(pointer:coarse){input{font-size:16px;line-height:24px}}
</style></head><body><main class="page"><section id="auth-card" class="card" aria-labelledby="title"><h1 id="title">Connect to this Host</h1><p id="description" class="description">Use one of the methods below to sign in.</p><div id="qr-notice" class="notice" hidden><p id="status" role="status"></p><a id="open" href="./" hidden>Open the app</a></div><div class="methods"><form id="token-form" action="./" method="get" aria-labelledby="token-title"><h2 id="token-title"><label id="token-label" for="token">Enter a login token or link</label></h2><p id="token-hint" class="hint">On a signed-in device, copy the link from Settings → Remote connection and paste it here.</p><input id="token" type="password" name="token" placeholder="http://&lt;ip&gt;:&lt;port&gt;/?token=xxx" required autocomplete="off" autocapitalize="off" autocorrect="off" spellcheck="false" aria-describedby="token-hint token-error"><p id="token-error" class="error" role="alert"></p><button id="token-submit" type="submit">Continue</button></form><dsh-device-pairing><noscript><p>JavaScript is required to request device pairing.</p></noscript></dsh-device-pairing></div></section><div id="qr-pending" class="pending" hidden><div class="wordmark">HARNESS</div><div class="spinner" aria-hidden="true"></div><p id="pending-status" class="pending-status" role="status"></p></div></main><script id="dsh-auth-data" type="application/json">__AUTH_CONFIG__</script><script>__AUTH_JS__</script><script defer src="./pairing/client.js"></script></body></html>
"##;
    template
        .replace("__AUTH_CONFIG__", &config)
        .replace("__AUTH_JS__", AUTHENTICATION_JS)
}

fn html_response(status: StatusCode, body: String) -> WebResponse {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("referrer-policy", "no-referrer")
        .header("x-content-type-options", "nosniff")
        .header(
            "accept-ch",
            "Sec-CH-UA-Model, Sec-CH-UA-Platform-Version, Sec-CH-UA-Full-Version-List",
        )
        .header(
            "content-security-policy",
            "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; base-uri 'self'; form-action 'self'; frame-ancestors 'none'",
        )
        .body(axum::body::Body::from(body))
        .expect("login page response")
}

fn json_response(status: StatusCode, value: &Value) -> WebResponse {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from(value.to_string()))
        .expect("json response")
}

fn is_public_route(path: &str) -> bool {
    matches!(
        path,
        "/__dsh-remote-connection"
            | "/__dsh-remote-connection/exchange"
            | "/__dsh-pairing/request"
            | "/__dsh-pairing/status"
            | "/__dsh-pairing/cancel"
            | "/pairing/request"
            | "/pairing/status"
            | "/pairing/cancel"
            | "/pairing/client.js"
    )
}

fn is_static_asset(path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or("");
    last.contains('.') && !last.ends_with(".html")
}

fn is_api_like(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/") || path.starts_with("/__dsh-")
}

fn is_document_like(path: &str, method: &Method) -> bool {
    (*method == Method::GET || *method == Method::HEAD)
        && !is_api_like(path)
        && !is_static_asset(path)
}

fn unauthorized_json() -> WebResponse {
    json_response(
        StatusCode::UNAUTHORIZED,
        &json!({"error": "需要登录后才能访问", "code": "authentication-required"}),
    )
}

/// Validate the Host header against the advertised authority for credential
/// exchanges. Mirrors the official one-use exchange binding.
fn host_matches_advertised(request: &WebRequest, advertised_url: &str) -> bool {
    let Some(info) = parse_http_url(advertised_url) else {
        return false;
    };
    let Some(host) = request_host(request) else {
        return false;
    };
    let host_info = parse_http_url(&format!("http://{host}"));
    host_info.is_some_and(|parsed| parsed.authority == info.authority)
}

impl RemoteConnection {
    fn gate(self: &Arc<Self>, request: &WebRequest) -> Option<WebResponse> {
        let path = request.uri().path();
        let method = request.method();
        if is_public_route(path) || is_static_asset(path) {
            return None;
        }
        let is_upgrade = request
            .headers()
            .get(header::UPGRADE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
        if is_document_like(path, method) && !is_upgrade {
            if let Some(token) = query_value(request.uri().query(), "token") {
                return Some(self.handle_token_login(request, &token));
            }
        }
        if self.is_owner(request) {
            self.touch_session(request);
            self.observe_browser(request);
            return None;
        }
        if is_upgrade || is_api_like(path) {
            return Some(unauthorized_json());
        }
        if is_document_like(path, method) {
            let qr_requested = query_value(request.uri().query(), "login").as_deref() == Some("qr")
                && query_value(request.uri().query(), "token").is_none();
            let status = if qr_requested {
                StatusCode::OK
            } else {
                StatusCode::UNAUTHORIZED
            };
            return Some(html_response(
                status,
                render_login_page(&self.deployment.url, qr_requested, false),
            ));
        }
        Some(unauthorized_json())
    }

    fn observe_browser(&self, request: &WebRequest) {
        let ua = user_agent(request);
        let (platform, _, model) = browser_identity(request);
        let browser_name = if ua.contains("Edg/") || ua.contains("EdgA/") || ua.contains("EdgiOS/") {
            Some("Edge")
        } else if ua.contains("OPR/") {
            Some("Opera")
        } else if ua.contains("Firefox/") || ua.contains("FxiOS/") {
            Some("Firefox")
        } else if ua.contains("Chrome/") || ua.contains("CriOS/") || ua.contains("HeadlessChrome/") {
            Some("Chrome")
        } else if ua.contains("Safari/") && ua.contains("Version/") {
            Some("Safari")
        } else {
            None
        };
        let version = browser_name.and_then(|name| {
            let token = match name {
                "Edge" => "Edg/",
                "Opera" => "OPR/",
                "Firefox" => "Firefox/",
                "Chrome" => {
                    if ua.contains("HeadlessChrome/") { "HeadlessChrome/" } else { "Chrome/" }
                }
                "Safari" => "Version/",
                _ => "",
            };
            if token.is_empty() { return None; }
            ua.split(token).nth(1).map(|rest| rest.split(|ch: char| ch == ' ' || ch == ';').next().unwrap_or("").to_string()).filter(|v| !v.is_empty())
        });
        let os_version = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok().map(|v| v.trim().to_string());
        let mut identity = self.reported_identity.lock();
        if identity.platform.is_none() {
            identity.platform = platform;
        }
        if identity.platform_version.is_none() {
            identity.platform_version = os_version;
        }
        if identity.model.is_none() {
            identity.model = model;
        }
        if identity.browser.is_none()
            && let Some(name) = browser_name
        {
            identity.browser = Some(json!({
                "name": name,
                "version": version.unwrap_or_default(),
            }));
        }
    }

    fn handle_token_login(self: &Arc<Self>, request: &WebRequest, token: &str) -> WebResponse {
        if !constant_time_eq(token.as_bytes(), self.process_token.as_bytes()) {
            return html_response(
                StatusCode::UNAUTHORIZED,
                render_login_page(&self.deployment.url, false, true),
            );
        }
        let authority = self.authority_for_request(request);
        let identity = browser_identity(request);
        match self.issue_session_raw("token", identity, &authority, None) {
            Ok(cookie) => Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header(header::LOCATION, "./")
                .header(header::SET_COOKIE, cookie)
                .header(header::CACHE_CONTROL, "no-store")
                .header("referrer-policy", "no-referrer")
                .body(axum::body::Body::empty())
                .expect("token login response"),
            Err(_) => html_response(
                StatusCode::SERVICE_UNAVAILABLE,
                render_login_page(&self.deployment.url, false, false),
            ),
        }
    }

    async fn handle_settings(self: &Arc<Self>, request: WebRequest) -> WebResponse {
        if !self.is_owner(&request) {
            return json_response(
                StatusCode::FORBIDDEN,
                &json!({"error": "仅已登录的设备可以管理远程连接", "code": "remote-connection/owner-required"}),
            );
        }
        let is_json_post = request.method() == Method::POST
            && request
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("application/json"));
        if !is_json_post {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": "需要 JSON POST 请求"}),
            );
        }
        let current_session = self.session_from_request(&request);
        let peer_loopback = request_is_loopback_peer(&request);
        let local_is_current = current_session.is_none() && peer_loopback;
        let current_device_id = current_session
            .as_ref()
            .map(|session| session.device_id.clone())
            .or_else(|| local_is_current.then(|| "local".to_string()));
        self.observe_browser(&request);
        let (platform, browser, model) = browser_identity(&request);
        let local_identity = LocalIdentity {
            platform,
            platform_version: std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .ok()
                .map(|value| value.trim().to_string()),
            browser: browser.map(|name| json!({"name": name, "version": ""})),
            model,
        };
        let args: Value =
            match axum::body::to_bytes(axum::body::Body::new(request.into_body()), 16 * 1024).await
            {
                Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                Err(_) => {
                    return json_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        &json!({"error": "请求过大"}),
                    );
                }
            };
        let action = args["action"].as_str().unwrap_or("");
        let result: Result<Value, (StatusCode, Value)> = match action {
            "status" => Ok(self.status(args["ticketId"].as_str())),
            "create" => self.create_ticket(),
            "cancel" => Ok(self.cancel_ticket(args["id"].as_str().unwrap_or(""))),
            "loginUrl" => self.login_url(),
            "pairingRequests" => Ok(self.pairing_requests()),
            "decidePairing" => Ok(self.decide_pairing(
                args["id"].as_str().unwrap_or(""),
                args["decision"].as_str().unwrap_or("deny"),
            )),
            "devices" => {
                Ok(self.devices(current_session.clone(), local_is_current, local_identity))
            }
            "logoutDevice" => self.logout_device(
                args["id"].as_str().unwrap_or(""),
                current_device_id.as_deref(),
            ),
            _ => Err((
                StatusCode::BAD_REQUEST,
                json!({"error": "未知操作", "code": "invalid-action"}),
            )),
        };
        match result {
            Ok(value) => json_response(StatusCode::OK, &value),
            Err((status, value)) => json_response(status, &value),
        }
    }

    async fn handle_exchange(self: &Arc<Self>, request: WebRequest) -> WebResponse {
        if request.method() != Method::POST {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, "POST")
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::empty())
                .expect("exchange response");
        }
        if !host_matches_advertised(&request, &self.deployment.url) {
            return Response::builder()
                .status(StatusCode::FORBIDDEN)
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::empty())
                .expect("exchange response");
        }
        if self.deployment.availability != "available" {
            return Response::builder()
                .status(StatusCode::FORBIDDEN)
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::empty())
                .expect("exchange response");
        }
        let content_type = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        if content_type != "text/plain" {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::empty())
                .expect("exchange response");
        }
        let authority = self.authority_for_request(&request);
        let identity = browser_identity(&request);
        let bytes = match axum::body::to_bytes(axum::body::Body::new(request.into_body()), 64).await
        {
            Ok(bytes) => bytes,
            Err(_) => {
                return Response::builder()
                    .status(StatusCode::PAYLOAD_TOO_LARGE)
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(axum::body::Body::empty())
                    .expect("exchange response");
            }
        };
        if bytes.len() > 43 {
            return Response::builder()
                .status(StatusCode::PAYLOAD_TOO_LARGE)
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::empty())
                .expect("exchange response");
        }
        let token = String::from_utf8_lossy(&bytes).into_owned();
        let valid_shape = token.len() == 43
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
        if !valid_shape {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::empty())
                .expect("exchange response");
        }
        if !self.consume_ticket(&token) {
            return json_response(StatusCode::GONE, &json!({"code": "invalid-or-expired"}));
        }
        match self.issue_session_raw("qr", identity, &authority, None) {
            Ok(cookie) => Response::builder()
                .status(StatusCode::NO_CONTENT)
                .header(header::SET_COOKIE, cookie)
                .header(header::CACHE_CONTROL, "no-store")
                .header("referrer-policy", "no-referrer")
                .body(axum::body::Body::empty())
                .expect("exchange response"),
            Err(_) => Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::empty())
                .expect("exchange response"),
        }
    }

    fn issue_session_raw(
        &self,
        method: &str,
        identity: (Option<String>, Option<String>, Option<String>),
        authority: &str,
        device_id: Option<String>,
    ) -> Result<String, String> {
        let now = now_ms();
        let expires_at = now + COOKIE_MAX_AGE_DAYS * 86_400_000;
        let session = BrowserSession {
            id: random_token()[..22].to_string(),
            device_id: device_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            platform: identity.0,
            browser: identity.1,
            model: identity.2,
            method: method.to_string(),
            issued_at: now,
            expires_at,
            revoked: false,
            // A newly issued session stays in the admission "preparing" state until its browser makes an authenticated request.
            last_seen_at: 0,
        };
        let sid = session.id.clone();
        {
            let mut inner = self.inner.lock();
            inner.persisted.sessions.push(session);
            inner
                .persisted
                .sessions
                .retain(|session| !session.revoked && session.expires_at > now_ms());
            if inner.persisted.sessions.len() > 200 {
                let excess = inner.persisted.sessions.len() - 200;
                inner.persisted.sessions.drain(0..excess);
            }
            let persisted = inner.persisted.clone();
            drop(inner);
            self.save_locked(&persisted);
        }
        let signed = self.sign_cookie(&sid, expires_at);
        let name = self.cookie_name(authority);
        let secure =
            parse_http_url(&self.deployment.url).is_some_and(|info| info.scheme == "https");
        let max_age = COOKIE_MAX_AGE_DAYS * 86_400;
        Ok(format!(
            "{name}={signed}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
            if secure { "; Secure" } else { "" }
        ))
    }

    async fn handle_pairing(
        self: &Arc<Self>,
        request: WebRequest,
        operation: &'static str,
    ) -> WebResponse {
        if request.method() != Method::POST {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, "POST")
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::from(
                    json!({"status": "invalid"}).to_string(),
                ))
                .expect("pairing response");
        }
        let content_type = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        let trusted = crate::trusted_web_request(&request, &self.trust);
        if !trusted || content_type != "application/json" {
            return Response::builder()
                .status(if !trusted {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::BAD_REQUEST
                })
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::from(
                    json!({"status": "invalid"}).to_string(),
                ))
                .expect("pairing response");
        }
        let authority = self.origin_for_request(&request);
        let cookie_authority = self.authority_for_request(&request);
        let source_ip = peer_addr(&request).map(|peer| match peer.ip() {
            std::net::IpAddr::V6(ip) => ip
                .to_ipv4_mapped()
                .map(|ipv4| ipv4.to_string())
                .unwrap_or_else(|| ip.to_string()),
            std::net::IpAddr::V4(ip) => ip.to_string(),
        });
        let identity = browser_identity(&request);
        let bytes =
            match axum::body::to_bytes(axum::body::Body::new(request.into_body()), 2048).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return Response::builder()
                        .status(StatusCode::PAYLOAD_TOO_LARGE)
                        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                        .header(header::CACHE_CONTROL, "no-store")
                        .body(axum::body::Body::from(
                            json!({"status": "invalid"}).to_string(),
                        ))
                        .expect("pairing response");
                }
            };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(axum::body::Body::from(
                        json!({"status": "invalid"}).to_string(),
                    ))
                    .expect("pairing response");
            }
        };
        let id = value["id"].as_str().unwrap_or("");
        let secret = value["secret"].as_str().unwrap_or("");
        let id_ok = uuid::Uuid::parse_str(id).is_ok();
        let secret_ok = secret.len() == 43
            && secret
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
        if !id_ok || !secret_ok {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::from(
                    json!({"status": "invalid"}).to_string(),
                ))
                .expect("pairing response");
        }
        let (status, value, cookie) = match operation {
            "request" => match self.create_pairing(&authority, source_ip, identity, id, secret) {
                Ok(value) => (StatusCode::OK, value, None),
                Err((status, value)) => (status, value, None),
            },
            "cancel" => self.poll_pairing(&authority, &cookie_authority, id, secret, true),
            _ => self.poll_pairing(&authority, &cookie_authority, id, secret, false),
        };
        let mut builder = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store");
        if let Some(cookie) = cookie {
            builder = builder.header(header::SET_COOKIE, cookie);
        }
        builder
            .body(axum::body::Body::from(value.to_string()))
            .expect("pairing response")
    }
}

fn parse_ua_identity(ua: &str) -> (Option<String>, Option<String>, Option<String>) {
    let platform = if ua.contains("iPhone") || ua.contains("iPad") || ua.contains("iPod") {
        Some("iOS")
    } else if ua.contains("Android") {
        Some("Android")
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        Some("macOS")
    } else if ua.contains("Windows") {
        Some("Windows")
    } else if ua.contains("CrOS") {
        Some("ChromeOS")
    } else if ua.contains("Linux") {
        Some("Linux")
    } else {
        None
    };
    let browser = if ua.contains("Edg/") || ua.contains("EdgA/") || ua.contains("EdgiOS/") {
        Some("Edge")
    } else if ua.contains("OPR/") {
        Some("Opera")
    } else if ua.contains("Firefox/") || ua.contains("FxiOS/") {
        Some("Firefox")
    } else if ua.contains("Chrome/") || ua.contains("CriOS/") {
        Some("Chrome")
    } else if ua.contains("Safari/") && ua.contains("Version/") {
        Some("Safari")
    } else {
        None
    };
    (
        platform.map(str::to_string),
        browser.map(str::to_string),
        None,
    )
}

fn browser_identity(request: &WebRequest) -> (Option<String>, Option<String>, Option<String>) {
    let ua = user_agent(request);
    let (mut platform, browser, _) = parse_ua_identity(&ua);
    let header_value = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.trim().trim_matches('"').trim().to_string())
            .filter(|value| !value.is_empty())
    };
    if let Some(hinted_platform) = header_value("sec-ch-ua-platform") {
        let lowered = hinted_platform.to_ascii_lowercase();
        let normalized = match lowered.as_str() {
            "macos" => "macOS",
            "windows" => "Windows",
            "android" => "Android",
            "ios" => "iOS",
            "chrome os" | "chromeos" => "ChromeOS",
            "linux" => "Linux",
            other => other,
        };
        platform = Some(normalized.to_string());
    }
    let model = header_value("sec-ch-ua-model");
    (platform, browser, model)
}

async fn handle_pairing_client(request: &WebRequest) -> WebResponse {
    let method = request.method();
    if *method != Method::GET && *method != Method::HEAD {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .header(header::CACHE_CONTROL, "no-store")
            .body(axum::body::Body::empty())
            .expect("pairing client response");
    }
    let body = if *method == Method::HEAD {
        String::new()
    } else {
        PAIRING_CLIENT_JS.to_string()
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(axum::body::Body::from(body))
        .expect("pairing client response")
}

/// Register the remote-connection routes and authentication gate; returns a
/// disposer that clears them on Host shutdown.
pub(super) fn register(
    web: &Arc<WebServer>,
    data_root: &Path,
    policy: crate::WebTrustPolicy,
    public_url: Option<String>,
) -> (RouteDisposer, RemoteAuth, Arc<dyn dsh_host_apiproxy::RemoteConnectionOps>) {
    let advertised_url = match public_url.as_deref() {
        Some(raw) => match normalize_public_url(raw) {
            Ok(url) => url,
            Err(error) => {
                eprintln!("dsh-remote-connection: {error}; falling back to listener URL");
                format!("{}//{}:{}/", web.url_scheme(), web.url_host(), web.port())
            }
        },
        None => format!("{}//{}:{}/", web.url_scheme(), web.url_host(), web.port()),
    };
    let deployment = deployment_for(&advertised_url, &policy);
    let path = data_root.join("remote-connection").join("sessions.json");
    let (persisted, secret) = load_or_create(&path);
    let state = Arc::new(RemoteConnection {
        inner: Mutex::new(Inner {
            persisted,
            secret,
            ticket: None,
            pairing: Vec::new(),
            logging_out: HashSet::new(),
            next_pairing_creation_at: 0,
        }),
        path,
        process_token: random_token(),
        deployment,
        trust: policy,
        reported_identity: Mutex::new(LocalIdentity::default()),
        started_at: now_ms(),
    });
    let disposers: Arc<Mutex<Vec<RouteDisposer>>> = Arc::new(Mutex::new(Vec::new()));
    let auth = RemoteAuth {
        base_url: advertised_url.clone(),
        process_token: state.process_token.clone(),
    };
    {
        let state = state.clone();
        let disposer = web.register(WebRoute {
            kind: WebRouteKind::Exact,
            path: "/__dsh-remote-connection".into(),
            handler: Arc::new(move |request| {
                let state = state.clone();
                Box::pin(async move { Ok(state.handle_settings(request).await) })
            }),
        });
        disposers.lock().push(disposer);
    }
    {
        let state = state.clone();
        let disposer = web.register(WebRoute {
            kind: WebRouteKind::Exact,
            path: "/__dsh-remote-connection/exchange".into(),
            handler: Arc::new(move |request| {
                let state = state.clone();
                Box::pin(async move { Ok(state.handle_exchange(request).await) })
            }),
        });
        disposers.lock().push(disposer);
    }
    for operation in ["request", "status", "cancel"] {
        for path in [
            format!("/__dsh-pairing/{operation}"),
            format!("/pairing/{operation}"),
        ] {
            let state = state.clone();
            let disposer = web.register(WebRoute {
                kind: WebRouteKind::Exact,
                path,
                handler: Arc::new(move |request| {
                    let state = state.clone();
                    Box::pin(async move { Ok(state.handle_pairing(request, operation).await) })
                }),
            });
            disposers.lock().push(disposer);
        }
    }
    {
        let disposer = web.register(WebRoute {
            kind: WebRouteKind::Exact,
            path: "/pairing/client.js".into(),
            handler: Arc::new(move |request| {
                Box::pin(async move { Ok(handle_pairing_client(&request).await) })
            }),
        });
        disposers.lock().push(disposer);
    }
    {
        let state = state.clone();
        web.set_request_filter(Arc::new(move |request| state.gate(request)));
    }
    let web_weak = Arc::downgrade(web);
    let disposer: RouteDisposer = Arc::new(move || {
        for disposer in disposers.lock().drain(..) {
            disposer();
        }
        if let Some(web) = web_weak.upgrade() {
            web.clear_request_filter();
        }
    });
    (disposer, auth, api_bridge(state))
}

fn rpc_error_message(error: (StatusCode, Value)) -> String {
    error
        .1
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| "remote connection request failed".to_string())
}

struct RemoteConnectionOpsImpl(Arc<RemoteConnection>);

impl RemoteConnectionOpsImpl {
    fn host_id(&self) -> String {
        use sha2::Digest as _;
        let inner = self.0.inner.lock();
        let digest = Sha256::digest(inner.persisted.secret.as_bytes());
        let bytes = &digest[..16];
        format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
        )
    }

    fn local_identity(&self) -> LocalIdentity {
        self.0.reported_identity.lock().clone()
    }

    fn normalize_device_row(row: &mut Value) {
        let Some(object) = row.as_object_mut() else {
            return;
        };
        object.insert("secure".into(), Value::Bool(false));
        if !object.get("platform").is_some_and(|value| value.is_string()) {
            object.insert(
                "platform".into(),
                Value::String(
                    match std::env::consts::OS {
                        "linux" => "Linux",
                        "macos" => "macOS",
                        "windows" => "Windows",
                        other => other,
                    }
                    .to_string(),
                ),
            );
        }
        object.entry("platformVersion".to_string()).or_insert_with(|| {
            std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .ok()
                .map(|value| Value::String(value.trim().to_string()))
                .unwrap_or(Value::Null)
        });
        let browser = object.remove("browser").unwrap_or(Value::Null);
        let normalized = match browser {
            Value::Object(_) => browser,
            Value::String(name) if !name.is_empty() => {
                json!({"name": name, "version": ""})
            }
            _ => Value::Null,
        };
        object.insert("browser".into(), normalized);
        object.remove("model");
    }
}

impl dsh_host_apiproxy::RemoteConnectionOps for RemoteConnectionOpsImpl {
    fn status(&self, ticket_id: Option<&str>) -> Value {
        let mut value = self.0.status(ticket_id);
        if let Some(url) = value.get("url").and_then(Value::as_str).map(str::to_string) {
            value["url"] = Value::String(url.trim_end_matches('/').to_string());
        }
        value
    }

    fn create_ticket(&self) -> Result<Value, String> {
        self.0.create_ticket().map_err(rpc_error_message)
    }

    fn cancel_ticket(&self, id: &str) -> Value {
        self.0.cancel_ticket(id)
    }

    fn login_url(&self) -> Result<String, String> {
        let value = self.0.login_url().map_err(rpc_error_message)?;
        value
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "remote connection login URL is missing".to_string())
    }

    fn pairing_requests(&self) -> Value {
        self.0.pairing_requests()
    }

    fn decide_pairing(&self, id: &str, decision: &str) -> Value {
        self.0.decide_pairing(id, decision)
    }

    fn devices(&self) -> Value {
        let identity = self.local_identity();
        let mut value = self.0.devices(None, true, identity);
        if let Some(devices) = value.get_mut("devices").and_then(Value::as_array_mut) {
            for row in devices {
                Self::normalize_device_row(row);
            }
        }
        value
    }

    fn request_logout(&self, device_id: &str, current_device_id: Option<&str>) -> Result<Value, String> {
        let current = current_device_id.or(Some("local"));
        self.0.logout_device(device_id, current).map_err(rpc_error_message)
    }

    fn report_browser_details(&self, details: &Value) {
        let string_at = |pointer: &str| -> Option<String> {
            details
                .pointer(pointer)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let platform = string_at("/platform").or_else(|| string_at("/os"));
        let platform_version = string_at("/platformVersion");
        let browser = details.get("browser").and_then(|browser| {
            if let Some(name) = browser.as_str() {
                (!name.is_empty()).then(|| json!({"name": name, "version": ""}))
            } else {
                let name = browser.get("name").and_then(Value::as_str).unwrap_or("");
                if name.is_empty() {
                    None
                } else {
                    let version = browser.get("version").and_then(Value::as_str).unwrap_or("");
                    Some(json!({"name": name, "version": version}))
                }
            }
        });
        let model = string_at("/model");
        let mut identity = self.0.reported_identity.lock();
        if platform.is_some() {
            identity.platform = platform;
        }
        if platform_version.is_some() {
            identity.platform_version = platform_version;
        }
        if browser.is_some() {
            identity.browser = browser;
        }
        if model.is_some() {
            identity.model = model;
        }
    }

    fn report_recognition(&self, _source: &str, _evidence: &Value) {}

    fn host_id(&self) -> String {
        RemoteConnectionOpsImpl::host_id(self)
    }
}

fn api_bridge(state: Arc<RemoteConnection>) -> Arc<dyn dsh_host_apiproxy::RemoteConnectionOps> {
    Arc::new(RemoteConnectionOpsImpl(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_url_normalization_and_availability() {
        assert_eq!(
            normalize_public_url("http://192.168.1.8:3080").unwrap(),
            "http://192.168.1.8:3080/"
        );
        let trust = crate::WebTrustPolicy::for_bind(crate::BindHost::AllInterfaces, Vec::new());
        let available = deployment_for("http://192.168.1.8:3080/", &trust);
        assert_eq!(available.availability, "available");
        assert!(available.login_url_allowed);
        let loopback = deployment_for("http://127.0.0.1:3080/", &trust);
        assert_eq!(loopback.availability, "unreachable-host");
        assert!(loopback.login_url_allowed);
        let wildcard = deployment_for("http://0.0.0.0:3080/", &trust);
        assert_eq!(wildcard.availability, "unreachable-host");
        assert!(!wildcard.login_url_allowed);
        let loopback_only = crate::WebTrustPolicy::loopback_only();
        let untrusted = deployment_for("http://192.168.1.8:3080/", &loopback_only);
        assert_eq!(untrusted.availability, "untrusted-host");
        assert!(!untrusted.login_url_allowed);
    }

    #[test]
    fn ticket_lifecycle_is_single_use_and_replaceable() {
        let root =
            std::env::temp_dir().join(format!("remote-connection-test-{}", uuid::Uuid::new_v4()));
        let trust = crate::WebTrustPolicy::for_bind(crate::BindHost::AllInterfaces, Vec::new());
        let path = root.join("remote-connection").join("sessions.json");
        let (persisted, secret) = load_or_create(&path);
        let state = Arc::new(RemoteConnection {
            inner: Mutex::new(Inner {
                persisted,
                secret,
                ticket: None,
                pairing: Vec::new(),
                logging_out: HashSet::new(),
                next_pairing_creation_at: 0,
            }),
            path,
            process_token: random_token(),
            deployment: deployment_for("http://192.168.1.8:3080/", &trust),
            trust,
            reported_identity: Mutex::new(LocalIdentity::default()),
            started_at: now_ms(),
        });
        assert_eq!(state.ticket_state(None), "none");
        let created = state.create_ticket().unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        let url = created["url"].as_str().unwrap();
        let token = url.split('#').nth(1).unwrap();
        assert_eq!(token.len(), 43);
        assert!(created["qrSvg"].as_str().unwrap().contains("<svg"));
        assert_eq!(state.ticket_state(Some(&id)), "pending");
        assert!(state.consume_ticket(token));
        assert_eq!(state.ticket_state(Some(&id)), "used");
        assert!(!state.consume_ticket(token));
        let replacement = state.create_ticket().unwrap();
        let new_id = replacement["id"].as_str().unwrap();
        assert_eq!(state.ticket_state(Some(&id)), "replaced");
        let cancelled = state.cancel_ticket(new_id);
        assert_eq!(cancelled["ticket"], "cancelled");
    }
}
