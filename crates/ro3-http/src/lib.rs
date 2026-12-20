//! HTTP surface: SDK login, the server list, the gate public key, status and operator metrics.
//!
//! These endpoints mirror the original server's contract:
//!
//! * `POST /sdk/login` (form `identity` + `credential`) answers `{"code":0,"data":{"token":...}}`
//!   or `{"code":401}` with HTTP 200, and registers an unknown name on first login;
//! * `GET /serverlist/v2/168/serverlist.json` answers `text/plain` beginning with
//!   `RO3_RECOVERY_JSON:` followed by compact JSON;
//! * `GET /prontera/gate-key.pem` serves the PKCS#1 public key the patched client pins.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use ro3_db::{AccountStore, LoginOutcome};

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub bind: IpAddr,
    pub public_host: String,
    pub http_port: u16,
    pub micro_port: u16,
    pub game_port: u16,
    pub cluster_id: i32,
    pub cluster_name: String,
    pub area_name: String,
    pub big_area: i32,
    pub area: i32,
    pub utc_offset_seconds: i64,
    pub tz: String,
    pub allow_registration: bool,
    pub operator_token: Option<String>,
    pub login_attempts_per_minute: u32,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            public_host: "127.0.0.1".into(),
            http_port: 5380,
            micro_port: 20000,
            game_port: 33100,
            cluster_id: 1,
            cluster_name: "Prontera".into(),
            area_name: "Prontera".into(),
            big_area: 168,
            area: 1,
            utc_offset_seconds: 8 * 3600,
            tz: "Asia/Shanghai".into(),
            allow_registration: true,
            operator_token: None,
            login_attempts_per_minute: 20,
        }
    }
}

#[derive(Clone)]
pub struct HttpState {
    pub config: Arc<HttpConfig>,
    pub accounts: Arc<AccountStore>,
    pub gate_public_pem: String,
    pub online: Arc<AtomicU64>,
    pub limiter: Arc<RateLimiter>,
    pub metrics: Arc<dyn Fn() -> serde_json::Value + Send + Sync>,
    pub system_mail: Option<Arc<dyn SystemMailSender>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SystemMailAttachment {
    pub entry: i32,
    pub count: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SystemMailRequest {
    pub role_id: i64,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<SystemMailAttachment>,
}

pub trait SystemMailSender: Send + Sync {
    fn deliver<'a>(
        &'a self,
        request: SystemMailRequest,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;
}

impl HttpState {
    pub fn new(
        config: Arc<HttpConfig>,
        accounts: Arc<AccountStore>,
        gate_public_pem: String,
        online: Arc<AtomicU64>,
        metrics: Arc<dyn Fn() -> serde_json::Value + Send + Sync>,
    ) -> Self {
        let limiter = Arc::new(RateLimiter::new(config.login_attempts_per_minute));
        Self {
            config,
            accounts,
            gate_public_pem,
            online,
            limiter,
            metrics,
            system_mail: None,
        }
    }

    pub fn with_system_mail_sender(mut self, sender: Arc<dyn SystemMailSender>) -> Self {
        self.system_mail = Some(sender);
        self
    }
}

pub fn router(state: HttpState) -> Router {
    Router::new()
        .route("/sdk/login", post(login))
        .route("/serverlist/v2/{big_area}/serverlist.json", get(serverlist))
        .route("/prontera/gate-key.pem", get(gate_key))
        .route("/prontera/status", get(status))
        .route("/prontera/metrics", get(metrics))
        .route("/prontera/online", get(online_players))
        .route("/prontera/mail/system", post(system_mail))
        .with_state(state)
}

#[derive(Deserialize)]
struct LoginForm {
    identity: Option<String>,
    credential: Option<String>,
}

async fn login(
    State(state): State<HttpState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Form(form): Form<LoginForm>,
) -> Response {
    let address = client_address(peer);
    if !state.limiter.allow(address) {
        return (StatusCode::TOO_MANY_REQUESTS, "").into_response();
    }
    let identity = form.identity.unwrap_or_default();
    let credential = form.credential.unwrap_or_default();
    let outcome = match state
        .accounts
        .login_or_register(&identity, &credential, "game", &address.to_string())
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            tracing::error!(%error, "login failed");
            return Json(json!({ "code": 500 })).into_response();
        }
    };
    match outcome {
        LoginOutcome::Ok(account) => match state.accounts.issue_token("sdk", &account, 16).await {
            Ok(token) => Json(json!({ "code": 0, "data": { "token": token } })).into_response(),
            Err(error) => {
                tracing::error!(%error, "token issue failed");
                Json(json!({ "code": 500 })).into_response()
            }
        },
        other => {
            tracing::debug!(?other, "login refused");
            Json(json!({ "code": 401 })).into_response()
        }
    }
}

async fn serverlist(
    State(state): State<HttpState>,
    headers: HeaderMap,
    axum::extract::Path(big_area): axum::extract::Path<i32>,
) -> Response {
    let host = advertised_host(&headers, &state.config);
    let micro = format!("{}:{}", host, state.config.micro_port);
    let game = format!("{}:{}", host, state.config.game_port);
    let ext = json!({
        "playbook_id": 0,
        "season": 1,
        "is_cross_area": false,
        "need_in_white": false,
        "utc_offset_seconds": state.config.utc_offset_seconds,
        "tz": state.config.tz,
        "areas": [{ "area": state.config.area, "name": state.config.area_name, "big_area": big_area }]
    });
    let body = json!({
        "code": 0,
        "data": {
            "big_area": big_area,
            "gate_address": [micro],
            "ms_gate": [micro],
            "clusters": [{
                "cluster_id": state.config.cluster_id,
                "name": state.config.cluster_name,
                "state": 1,
                "game_gate": [game],
                "ext": serde_json::to_string(&ext).unwrap_or_default()
            }]
        }
    });
    (
        [(axum::http::header::CONTENT_TYPE, "text/plain")],
        format!("RO3_RECOVERY_JSON:{}", body),
    )
        .into_response()
}

async fn gate_key(State(state): State<HttpState>) -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "application/x-pem-file")],
        state.gate_public_pem.clone(),
    )
        .into_response()
}

async fn status(State(state): State<HttpState>) -> Json<serde_json::Value> {
    let online = state.online.load(Ordering::Relaxed);
    Json(json!({ "code": 0, "online": online, "data": { "online": online } }))
}

async fn online_players(
    State(state): State<HttpState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !operator_allowed(&state, peer, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({ "online": state.online.load(Ordering::Relaxed) })).into_response()
}

async fn metrics(
    State(state): State<HttpState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !operator_allowed(&state, peer, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json((state.metrics)()).into_response()
}

async fn system_mail(
    State(state): State<HttpState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    request: Result<Json<SystemMailRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if !operator_allowed(&state, peer, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(sender) = &state.system_mail else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Json(request) = match request {
        Ok(request) => request,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    match sender.deliver(request).await {
        Ok(mail_id) => Json(json!({ "code": 0, "data": { "mail_id": mail_id } })).into_response(),
        Err(error) if error == "recipient role does not exist" => {
            StatusCode::NOT_FOUND.into_response()
        }
        Err(error) if error == "bad mail request" => StatusCode::BAD_REQUEST.into_response(),
        Err(error) => {
            tracing::error!(%error, "system mail delivery failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn operator_allowed(state: &HttpState, peer: SocketAddr, headers: &HeaderMap) -> bool {
    let Some(expected) = state.config.operator_token.as_deref() else {
        return false;
    };
    if !peer.ip().is_loopback() {
        return false;
    }
    // A proxy on the same host would also appear as loopback; refuse forwarded requests.
    if headers.contains_key("x-forwarded-for")
        || headers.contains_key("forwarded")
        || headers.contains_key("x-real-ip")
    {
        return false;
    }
    let Some(provided) = headers.get("x-prontera-operator") else {
        return false;
    };
    let Ok(provided) = provided.to_str() else {
        return false;
    };
    constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

/// The address advertised to the client: the request's IP literal when it is a public
/// address, otherwise the configured public host.
fn advertised_host(headers: &HeaderMap, config: &HttpConfig) -> String {
    let Some(host) = headers.get(axum::http::header::HOST) else {
        return config.public_host.clone();
    };
    let host = host.to_str().unwrap_or("").trim();
    let without_port = host
        .rsplit_once(':')
        .filter(|(_, port)| port.parse::<u16>().is_ok())
        .map(|(host, _)| host.trim_matches(['[', ']']))
        .unwrap_or(host.trim_matches(['[', ']']));
    match without_port.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) if !ip.is_loopback() && !ip.is_unspecified() => ip.to_string(),
        Ok(IpAddr::V6(ip)) if !ip.is_loopback() && !ip.is_unspecified() => {
            format!("[{ip}]")
        }
        _ => config.public_host.clone(),
    }
}

fn client_address(peer: SocketAddr) -> IpAddr {
    match peer.ip() {
        IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some() => IpAddr::V4(ip.to_ipv4_mapped().unwrap()),
        other => other,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// A fixed-window per-address limiter for credential checks. The map is hard-capped; at capacity
/// expired entries are removed, then the oldest window (ties by address) is evicted.
pub struct RateLimiter {
    per_minute: u32,
    windows: Mutex<HashMap<IpAddr, (Instant, u32)>>,
}

const MAX_WINDOWS: usize = 4096;

impl RateLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self {
            per_minute: per_minute.max(1),
            windows: Mutex::new(HashMap::new()),
        }
    }

    pub fn allow(&self, address: IpAddr) -> bool {
        self.allow_at(address, Instant::now())
    }

    fn allow_at(&self, address: IpAddr, now: Instant) -> bool {
        let mut windows = self.windows.lock();
        if windows.len() >= MAX_WINDOWS && !windows.contains_key(&address) {
            let before = windows.len();
            windows.retain(|_, (start, _)| now.duration_since(*start) < Duration::from_secs(60));
            if windows.len() >= MAX_WINDOWS {
                let oldest = windows
                    .iter()
                    .min_by(|(left, left_window), (right, right_window)| {
                        left_window
                            .0
                            .cmp(&right_window.0)
                            .then_with(|| left.cmp(right))
                    })
                    .map(|(address, _)| *address);
                if let Some(oldest) = oldest {
                    windows.remove(&oldest);
                }
            }
            debug_assert!(windows.len() < before || windows.len() == MAX_WINDOWS - 1);
        }
        let entry = windows.entry(address).or_insert((now, 0));
        if now.duration_since(entry.0) >= Duration::from_secs(60) {
            *entry = (now, 0);
        }
        if entry.1 >= self.per_minute {
            return false;
        }
        entry.1 += 1;
        true
    }
}

/// JSON body helper for operator responses.
#[derive(Serialize)]
pub struct OperatorError {
    pub error: &'static str,
}

pub fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// Convenience for tests: a made-up IPv4 address.
pub fn test_peer() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50000)
}

#[allow(dead_code)]
fn unused_v6(_: Ipv6Addr) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_resolution_prefers_public_literals() {
        let config = HttpConfig::default();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::HOST,
            "203.0.113.5:5380".parse().unwrap(),
        );
        assert_eq!(advertised_host(&headers, &config), "203.0.113.5");
        headers.insert(axum::http::header::HOST, "localhost:5380".parse().unwrap());
        assert_eq!(advertised_host(&headers, &config), "127.0.0.1");
    }

    #[test]
    fn server_list_cluster_id_is_numeric() {
        let value = json!({ "cluster_id": HttpConfig::default().cluster_id });
        assert_eq!(value["cluster_id"], json!(1));
    }

    #[test]
    fn limiter_blocks_the_21st_attempt() {
        let limiter = RateLimiter::new(20);
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        for _ in 0..20 {
            assert!(limiter.allow(ip));
        }
        assert!(!limiter.allow(ip));
    }

    #[test]
    fn limiter_expires_windows_and_caps_source_ip_churn() {
        let limiter = RateLimiter::new(1);
        let start = Instant::now();
        for value in 0..20_000_u32 {
            assert!(limiter.allow_at(IpAddr::V4(Ipv4Addr::from(value)), start));
        }
        assert_eq!(limiter.windows.lock().len(), MAX_WINDOWS);
        let later = start + Duration::from_secs(60);
        assert!(limiter.allow_at(IpAddr::V4(Ipv4Addr::UNSPECIFIED), later));
        assert_eq!(limiter.windows.lock().len(), 1);
        assert!(!limiter.allow_at(IpAddr::V4(Ipv4Addr::UNSPECIFIED), later));
        assert!(limiter.allow_at(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            later + Duration::from_secs(60)
        ));
    }
}
