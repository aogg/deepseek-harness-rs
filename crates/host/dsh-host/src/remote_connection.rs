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
    code: String,
    secret: String,
    authority: String,
    source_ip: Option<String>,
    platform: Option<String>,
    browser: Option<String>,
    expires_at: u64,
    next_poll_at: u64,
    outcome: PairingOutcome,
}

struct Inner {
    persisted: PersistedState,
    secret: [u8; 32],
    ticket: Option<Ticket>,
    pairing: Vec<PairingRecord>,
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

struct RemoteConnection {
    inner: Mutex<Inner>,
    path: PathBuf,
    process_token: String,
    deployment: Deployment,
    trust: crate::WebTrustPolicy,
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
    fn save_locked(&self, persisted: &PersistedState) {
        let Some(parent) = self.path.parent() else {
            return;
        };
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("dsh-remote-connection: create state directory failed: {error}");
            return;
        }
        let Ok(text) = serde_json::to_string_pretty(persisted) else {
            return;
        };
        let temp = self.path.with_extension("json.tmp");
        if let Err(error) = std::fs::write(&temp, text) {
            eprintln!("dsh-remote-connection: write state failed: {error}");
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600));
        }
        if let Err(error) = std::fs::rename(&temp, &self.path) {
            eprintln!("dsh-remote-connection: persist state failed: {error}");
        }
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
        identity: (Option<String>, Option<String>),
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
        let (platform, browser) = identity;
        let record = PairingRecord {
            id: id.to_string(),
            code: code.clone(),
            secret: secret.to_string(),
            authority: authority.to_string(),
            source_ip,
            platform,
            browser,
            expires_at: now + PAIRING_TTL_MS,
            next_poll_at: now + PAIRING_POLL_INTERVAL_MS,
            outcome: PairingOutcome::Pending,
        };
        inner.next_pairing_creation_at = now + PAIRING_REQUEST_INTERVAL_MS;
        inner.pairing.push(record);
        Ok(json!({
            "id": id,
            "code": code,
            "expiresInMs": PAIRING_TTL_MS,
            "pollIntervalMs": PAIRING_POLL_INTERVAL_MS,
        }))
    }

    fn poll_pairing(
        &self,
        authority: &str,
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
                let (platform, browser) = (
                    inner.pairing[index].platform.clone(),
                    inner.pairing[index].browser.clone(),
                );
                drop(inner);
                match self.issue_session_raw("pairing", (platform, browser), authority) {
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
        local_identity: (Option<String>, Option<String>),
    ) -> Value {
        let now = now_ms();
        let current_device_id = current_session
            .as_ref()
            .map(|session| session.device_id.clone());
        let inner = self.inner.lock();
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
        let mut devices: Vec<Value> = Vec::new();
        if let Some(current) = &current_session
            && !grouped.contains_key(&current.device_id)
        {
            grouped.insert(
                current.device_id.clone(),
                (current.clone(), vec![current.clone()]),
            );
        }
        if local_is_current {
            let (platform, browser) = local_identity;
            devices.push(json!({
                "id": "local",
                "kind": "browser",
                "platform": platform,
                "browser": browser,
                "lastLoginAt": Value::Null,
                "states": [{"source": "dsh/gateway", "status": "live"}],
            }));
        }
        let mut remote_rows: Vec<(u64, Value)> = grouped
            .into_iter()
            .map(|(device_id, (latest, sessions))| {
                let is_current = current_device_id.as_deref() == Some(device_id.as_str());
                let live = is_current
                    || sessions.iter().any(|session| {
                        now.saturating_sub(session.last_seen_at) <= SESSION_LIVE_WINDOW_MS
                    });
                let last_login_at = sessions
                    .iter()
                    .map(|session| session.issued_at)
                    .max()
                    .unwrap_or(latest.issued_at);
                let row = json!({
                    "id": device_id,
                    "kind": "browser",
                    "platform": latest.platform,
                    "browser": latest.browser,
                    "lastLoginAt": last_login_at,
                    "states": [{
                        "source": "dsh/gateway",
                        "status": if live { "live" } else { "disconnected" },
                    }],
                });
                (last_login_at, row)
            })
            .collect();
        remote_rows.sort_by(|a, b| b.0.cmp(&a.0));
        devices.extend(remote_rows.into_iter().map(|(_, row)| row));
        json!({
            "currentDeviceId": current_device_id.unwrap_or_else(|| if local_is_current { "local".to_string() } else { String::new() }),
            "devices": devices,
        })
    }

    fn logout_device(
        &self,
        device_id: &str,
        current_device_id: Option<&str>,
        local_is_current: bool,
    ) -> Value {
        if device_id == "local" && local_is_current {
            return json!({"status": "current-device"});
        }
        if current_device_id == Some(device_id) {
            return json!({"status": "current-device"});
        }
        let mut inner = self.inner.lock();
        let mut found = false;
        for session in &mut inner.persisted.sessions {
            if session.device_id == device_id && !session.revoked {
                session.revoked = true;
                found = true;
            }
        }
        if !found {
            return json!({"status": "not-found"});
        }
        let persisted = inner.persisted.clone();
        drop(inner);
        self.save_locked(&persisted);
        json!({"status": "completed"})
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

/// Login page HTML rendered for anonymous browsers and QR links.
fn render_login_page(advertised_url: &str, qr_mode: bool, token_invalid: bool) -> String {
    let placeholder = format!("{advertised_url}?token=xxx")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let error_html = if token_invalid {
        r#"<p class="error" role="alert" data-dsh-login-error="token">此登录令牌无效或已过期，请粘贴新的令牌后重试</p>"#
    } else {
        ""
    };
    let template = r##"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="no-referrer">
<title>连接到此 Host</title>
<style>
:root{color-scheme:light dark;--bg:#f5f6f8;--card:#fff;--text:#1f2329;--muted:#646a73;--border:#e4e6eb;--accent:#2563eb;--accent-text:#fff;--field:#f7f8fa;--error:#d92d20;}
@media (prefers-color-scheme:dark){:root{--bg:#111317;--card:#1a1d23;--text:#e8eaed;--muted:#9aa0a6;--border:#2c313a;--field:#22262e;}}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;background:var(--bg);color:var(--text);font:14px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Hiragino Sans GB","Microsoft YaHei",sans-serif;display:flex;align-items:center;justify-content:center;padding:24px}
.shell{width:100%;max-width:440px}
.brand{font-size:12px;letter-spacing:.18em;font-weight:600;color:var(--muted);margin:0 0 10px 4px}
.card{background:var(--card);border:1px solid var(--border);border-radius:18px;padding:24px;box-shadow:0 12px 32px rgba(0,0,0,.08)}
h1{font-size:20px;line-height:1.4;margin:0 0 4px}
.desc{color:var(--muted);margin:0 0 18px}
.method{border-top:1px solid var(--border);padding-top:16px;margin-top:16px}
.method:first-of-type{border-top:none;padding-top:0;margin-top:0}
h2{font-size:14px;margin:0 0 6px}
.hint{color:var(--muted);font-size:12px;margin:0 0 10px}
label{display:block;font-size:13px;margin-bottom:6px}
input{width:100%;height:40px;padding:8px 12px;border:1px solid var(--border);border-radius:10px;background:var(--field);color:inherit;font:inherit}
input:focus{outline:2px solid var(--accent);outline-offset:-1px}
button,.button{display:inline-flex;align-items:center;justify-content:center;min-height:38px;padding:8px 16px;border-radius:10px;border:1px solid transparent;background:var(--accent);color:var(--accent-text);font:inherit;cursor:pointer;text-decoration:none}
button.secondary{background:transparent;color:var(--text);border-color:var(--border)}
button:disabled{opacity:.55;cursor:default}
.row{display:flex;gap:8px;flex-wrap:wrap;align-items:center;margin-top:10px}
.error{color:var(--error);font-size:13px;margin:8px 0 0}
.status{color:var(--muted);font-size:13px;margin:8px 0 0}
.code{font:600 24px/1.2 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.12em;margin:10px 0 4px}
.hidden{display:none!important}
.footer{margin-top:16px;text-align:center}
.footer a{color:var(--muted);font-size:12px;text-decoration:none}
.center{text-align:center;padding:12px 0}
.qr-pending{font-size:15px;margin:0 0 8px}
</style>
</head>
<body>
<div class="shell">
  <p class="brand">HARNESS</p>
  <div class="card" data-dsh-login-page="1">
    <div id="qr-view" class="center__QR_CLASS__">
      <p class="qr-pending" id="qr-pending">正在登录…</p>
      <p class="error hidden" id="qr-error" role="alert"></p>
      <p class="status hidden" id="qr-success">登录成功，正在打开应用…</p>
      <div class="row" style="justify-content:center"><a class="button secondary" href="/">打开应用</a></div>
    </div>
    <div id="auth-view"__AUTH_ATTR__>
      <h1>连接到此 Host</h1>
      <p class="desc">请用以下任意方式验证登录</p>
      <section class="method">
        <h2>输入登录令牌或链接</h2>
        <label for="token-input">输入登录令牌或链接</label>
        <input id="token-input" type="text" autocomplete="off" spellcheck="false" placeholder="__PLACEHOLDER__">
        <p class="hint">在已登录设备的「设置 → 远程连接」中复制链接，粘贴到此处</p>
        __ERROR_HTML__
        <div class="row"><button type="button" id="token-submit">继续</button></div>
      </section>
      <section class="method" id="pairing-method">
        <h2>配对此设备</h2>
        <p class="hint">申请后，在另一台已登录设备的“设置 → 远程连接”核对配对码并批准，此设备将自动登录。</p>
        <div id="pairing-idle">
          <button type="button" id="pair-start">申请配对</button>
        </div>
        <div id="pairing-active" class="hidden">
          <p class="hint" id="pairing-state">正在等待批准…</p>
          <div>配对码</div>
          <div class="code" id="pairing-code"></div>
          <p class="status" id="pairing-remaining"></p>
          <div class="row"><button type="button" class="secondary" id="pair-cancel">取消申请</button></div>
        </div>
        <p class="error hidden" id="pairing-message" role="alert"></p>
        <div class="row hidden" id="pairing-retry-row"><button type="button" id="pair-retry">重新申请</button></div>
      </section>
    </div>
  </div>
  <div class="footer"><a href="/">打开应用</a></div>
</div>
<script>
(function(){
  var QR = __QR_MODE__;
  var $ = function(id){ return document.getElementById(id); };
  function show(el, visible){ el.classList.toggle('hidden', !visible); }
  function b64url(bytes){ var s = ''; for (var i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]); return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''); }
  function uuid(){
    if (crypto.randomUUID) return crypto.randomUUID();
    var b = new Uint8Array(16); crypto.getRandomValues(b);
    b[6] = (b[6] & 15) | 64; b[8] = (b[8] & 63) | 128;
    var h = Array.from(b, function(x){ return x.toString(16).padStart(2, '0'); }).join('');
    return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
  }
  function fmt(ms){ var s = Math.max(0, Math.ceil(ms / 1000)); return Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0'); }

  if (QR) {
    $('auth-view').classList.add('hidden');
    var token = location.hash.replace(/^#/, '');
    var showQrError = function(text){ show($('qr-pending'), false); $('qr-error').textContent = text; show($('qr-error'), true); };
    if (!/^[A-Za-z0-9_-]{43}$/.test(token)) {
      showQrError('此二维码无效、已过期或已使用，请在已登录的设备上生成新的二维码，或使用其他登录方式');
    } else {
      fetch('/__dsh-remote-connection/exchange', { method: 'POST', headers: {'Content-Type': 'text/plain'}, body: token, credentials: 'same-origin' })
        .then(function(res){
          if (res.status === 204) { show($('qr-pending'), false); show($('qr-success'), true); location.replace(location.pathname); return; }
          if (res.status === 410) showQrError('此二维码无效、已过期或已使用，请在已登录的设备上生成新的二维码，或使用其他登录方式');
          else if (res.status === 403) showQrError('此地址不允许扫码登录，请使用其他登录方式，或联系 Host 管理者检查访问设置');
          else if (res.status === 404 || res.status === 503) showQrError('扫码登录暂不可用，请使用其他登录方式，或联系 Host 管理者');
          else showQrError('扫码登录失败，请使用其他登录方式，或在已登录的设备上生成新的二维码');
        }).catch(function(){ showQrError('无法确认扫码登录结果，请检查网络并打开应用确认，或使用其他登录方式'); });
    }
    return;
  }

  $('token-submit').addEventListener('click', function(){
    var value = $('token-input').value.trim();
    if (!value) return;
    try { var u = new URL(value); var t = u.searchParams.get('token'); if (t) value = t; } catch (e) {}
    $('token-submit').disabled = true;
    $('token-submit').textContent = '正在登录…';
    location.href = '/?token=' + encodeURIComponent(value);
  });
  $('token-input').addEventListener('keydown', function(e){ if (e.key === 'Enter') $('token-submit').click(); });

  var pair = { id: null, secret: null, code: '', createdAt: 0, expiresInMs: 0, timer: null, pollTimer: null };
  var STORE = 'dsh-pairing-request';
  function savePair(){ try { sessionStorage.setItem(STORE, JSON.stringify(pair)); } catch (e) {} }
  function clearPair(){ try { sessionStorage.removeItem(STORE); } catch (e) {} }
  function stopTimers(){ if (pair.timer) clearInterval(pair.timer); if (pair.pollTimer) clearInterval(pair.pollTimer); pair.timer = null; pair.pollTimer = null; }
  function setMessage(text){ var el = $('pairing-message'); if (text) { el.textContent = text; show(el, true); } else { el.textContent = ''; show(el, false); } }
  function showIdle(buttonLabel){ stopTimers(); show($('pairing-idle'), true); show($('pairing-active'), false); show($('pairing-retry-row'), false); var b = $('pair-start'); b.disabled = false; b.textContent = buttonLabel || '申请配对'; }
  function tick(){
    var ms = pair.createdAt + pair.expiresInMs - Date.now();
    $('pairing-remaining').textContent = '剩余时间：' + fmt(ms);
    if (ms <= 0) { stopTimers(); clearPair(); setMessage('申请已过期，请重新申请'); show($('pairing-active'), false); show($('pairing-retry-row'), true); }
  }
  function showActive(){
    show($('pairing-idle'), false); show($('pairing-retry-row'), false); show($('pairing-active'), true); setMessage('');
    $('pairing-state').textContent = '正在等待批准…';
    $('pairing-code').textContent = pair.code.slice(0, 4) + ' ' + pair.code.slice(4);
    $('pair-cancel').disabled = false;
    if (pair.timer) clearInterval(pair.timer);
    if (pair.pollTimer) clearInterval(pair.pollTimer);
    tick();
    pair.timer = setInterval(tick, 1000);
    pair.pollTimer = setInterval(pollPair, 2000);
  }
  function failPair(message){
    stopTimers(); clearPair(); show($('pairing-active'), false);
    if (message) setMessage(message); else setMessage('');
    show($('pairing-retry-row'), true);
  }
  function pollPair(){
    if (!pair.id) return;
    var body = JSON.stringify({ id: pair.id, secret: pair.secret });
    fetch('/__dsh-pairing/status', { method: 'POST', headers: {'Content-Type': 'application/json'}, body: body, credentials: 'same-origin' })
      .then(function(res){ return res.json().then(function(v){ return { status: res.status, value: v }; }); })
      .then(function(r){
        if (r.status === 429) return;
        var s = r.value && r.value.status;
        if (s === 'completed') { stopTimers(); clearPair(); $('pairing-state').textContent = '正在确认登录状态…'; show($('pairing-active'), false); show($('pairing-message'), false); location.reload(); return; }
        if (s === 'pending' || s === 'approved') return;
        if (s === 'denied') failPair('申请已被拒绝，可以重新申请');
        else if (s === 'expired') failPair('申请已过期，请重新申请');
        else if (s === 'cancelled') failPair('');
      }).catch(function(){});
  }
  function startPair(){
    setMessage('');
    var id = uuid(), bytes = new Uint8Array(32); crypto.getRandomValues(bytes);
    var secret = b64url(bytes);
    var createdAt = Date.now();
    pair.id = id; pair.secret = secret; pair.createdAt = createdAt; pair.expiresInMs = 300000; pair.code = '';
    $('pair-start').disabled = true; $('pair-retry').disabled = true;
    if (!$('pairing-active').classList.contains('hidden')) $('pairing-state').textContent = '正在取消原申请，随后重新申请…';
    else $('pair-start').textContent = '正在申请配对…';
    fetch('/__dsh-pairing/request', { method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({ id: id, secret: secret }), credentials: 'same-origin' })
      .then(function(res){ return res.json().then(function(v){ return { status: res.status, value: v }; }); })
      .then(function(r){
        $('pair-retry').disabled = false; $('pair-start').disabled = false; $('pair-start').textContent = '申请配对';
        if (r.status === 200 && r.value && r.value.code) {
          pair.code = r.value.code; pair.expiresInMs = r.value.expiresInMs || 300000; savePair(); showActive(); return;
        }
        pair.id = null;
        show($('pairing-active'), false);
        if (r.status === 429) setMessage('请求过于频繁，请稍后重新申请');
        else setMessage('无法申请配对，请检查网络后重新申请');
        show($('pairing-retry-row'), true);
      }).catch(function(){
        $('pair-retry').disabled = false; $('pair-start').disabled = false; $('pair-start').textContent = '申请配对';
        pair.id = null; show($('pairing-active'), false); setMessage('无法申请配对，请检查网络后重新申请'); show($('pairing-retry-row'), true);
      });
  }
  $('pair-start').addEventListener('click', startPair);
  $('pair-retry').addEventListener('click', startPair);
  $('pair-cancel').addEventListener('click', function(){
    if (!pair.id) return;
    $('pair-cancel').disabled = true; $('pairing-state').textContent = '正在取消申请…';
    fetch('/__dsh-pairing/cancel', { method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({ id: pair.id, secret: pair.secret }), credentials: 'same-origin' })
      .then(function(){ clearPair(); setMessage(''); showIdle('申请配对'); })
      .catch(function(){ $('pair-cancel').disabled = false; $('pairing-state').textContent = '正在等待批准…'; });
  });
  try {
    var saved = JSON.parse(sessionStorage.getItem(STORE) || 'null');
    if (saved && saved.id && saved.secret && saved.code && saved.createdAt + (saved.expiresInMs || 0) > Date.now()) {
      pair = { id: saved.id, secret: saved.secret, code: saved.code, createdAt: saved.createdAt, expiresInMs: saved.expiresInMs || 300000, timer: null, pollTimer: null };
      fetch('/__dsh-pairing/status', { method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({ id: pair.id, secret: pair.secret }), credentials: 'same-origin' })
        .then(function(res){ return res.json(); }).then(function(v){
          if (v.status === 'completed') { clearPair(); location.reload(); }
          else if (v.status === 'pending' || v.status === 'approved') showActive();
          else { clearPair(); if (v.status === 'denied') { setMessage('申请已被拒绝，可以重新申请'); show($('pairing-retry-row'), true); } else if (v.status === 'expired') { setMessage('申请已过期，请重新申请'); show($('pairing-retry-row'), true); } }
        }).catch(function(){ clearPair(); });
    }
  } catch (e) {}
})();
</script>
</body>
</html>
"##;
    template
        .replace("__QR_CLASS__", if qr_mode { " hidden" } else { "" })
        .replace(
            "__AUTH_ATTR__",
            if qr_mode { " class=\"hidden\"" } else { "" },
        )
        .replace("__PLACEHOLDER__", &placeholder)
        .replace("__ERROR_HTML__", error_html)
        .replace("__QR_MODE__", if qr_mode { "true" } else { "false" })
}

fn html_response(status: StatusCode, body: String) -> WebResponse {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("referrer-policy", "no-referrer")
        .header("x-content-type-options", "nosniff")
        .header(
            "content-security-policy",
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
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

    fn handle_token_login(self: &Arc<Self>, request: &WebRequest, token: &str) -> WebResponse {
        if !constant_time_eq(token.as_bytes(), self.process_token.as_bytes()) {
            return html_response(
                StatusCode::UNAUTHORIZED,
                render_login_page(&self.deployment.url, false, true),
            );
        }
        let authority = self.authority_for_request(request);
        let identity = parse_ua_identity(&user_agent(request));
        match self.issue_session_raw("token", identity, &authority) {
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
        let current_device_id = current_session
            .as_ref()
            .map(|session| session.device_id.clone());
        let peer_loopback = request_is_loopback_peer(&request);
        let local_is_current = current_session.is_none() && peer_loopback;
        let local_identity = parse_ua_identity(&user_agent(&request));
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
            "logoutDevice" => Ok(self.logout_device(
                args["id"].as_str().unwrap_or(""),
                current_device_id.as_deref(),
                local_is_current,
            )),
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
        let identity = parse_ua_identity(&user_agent(&request));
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
        match self.issue_session_raw("qr", identity, &authority) {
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
        identity: (Option<String>, Option<String>),
        authority: &str,
    ) -> Result<String, String> {
        let now = now_ms();
        let expires_at = now + COOKIE_MAX_AGE_DAYS * 86_400_000;
        let session = BrowserSession {
            id: random_token()[..22].to_string(),
            device_id: uuid::Uuid::new_v4().to_string(),
            platform: identity.0,
            browser: identity.1,
            method: method.to_string(),
            issued_at: now,
            expires_at,
            revoked: false,
            last_seen_at: now,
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
        let authority = self.authority_for_request(&request);
        let source_ip = peer_addr(&request).map(|peer| peer.ip().to_string());
        let identity = parse_ua_identity(&user_agent(&request));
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
            "cancel" => self.poll_pairing(&authority, id, secret, true),
            _ => self.poll_pairing(&authority, id, secret, false),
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

fn parse_ua_identity(ua: &str) -> (Option<String>, Option<String>) {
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
    (platform.map(str::to_string), browser.map(str::to_string))
}

/// Register the remote-connection routes and authentication gate; returns a
/// disposer that clears them on Host shutdown.
pub(super) fn register(
    web: &Arc<WebServer>,
    data_root: &Path,
    policy: crate::WebTrustPolicy,
    public_url: Option<String>,
) -> (RouteDisposer, RemoteAuth) {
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
            next_pairing_creation_at: 0,
        }),
        path,
        process_token: random_token(),
        deployment,
        trust: policy,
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
        let state = state.clone();
        let disposer = web.register(WebRoute {
            kind: WebRouteKind::Exact,
            path: format!("/__dsh-pairing/{operation}"),
            handler: Arc::new(move |request| {
                let state = state.clone();
                Box::pin(async move { Ok(state.handle_pairing(request, operation).await) })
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
    (disposer, auth)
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
                next_pairing_creation_at: 0,
            }),
            path,
            process_token: random_token(),
            deployment: deployment_for("http://192.168.1.8:3080/", &trust),
            trust,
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
