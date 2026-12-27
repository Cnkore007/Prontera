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
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::to_bytes;
use axum::extract::Request;
use axum::extract::{ConnectInfo, Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use ro3_db::{
    AccountStore, CreateGiftCodes, CreateGiftCodesResult, GiftCodeStore, LoginOutcome, RoleStore,
};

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

#[derive(Debug, Default)]
pub struct HttpMetrics {
    pub login_rate_limited: AtomicU64,
    pub login_refused: AtomicU64,
    pub gift_rate_limited_ip: AtomicU64,
    pub gift_rate_limited_account: AtomicU64,
    pub gift_auth_refused: AtomicU64,
    pub gift_role_mismatch: AtomicU64,
    pub gift_invalid_code: AtomicU64,
    pub operator_denied: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct HttpMetricsSnapshot {
    pub login_rate_limited: u64,
    pub login_refused: u64,
    pub gift_rate_limited_ip: u64,
    pub gift_rate_limited_account: u64,
    pub gift_auth_refused: u64,
    pub gift_role_mismatch: u64,
    pub gift_invalid_code: u64,
    pub operator_denied: u64,
}

impl HttpMetrics {
    pub fn snapshot(&self) -> HttpMetricsSnapshot {
        HttpMetricsSnapshot {
            login_rate_limited: self.login_rate_limited.load(Ordering::Relaxed),
            login_refused: self.login_refused.load(Ordering::Relaxed),
            gift_rate_limited_ip: self.gift_rate_limited_ip.load(Ordering::Relaxed),
            gift_rate_limited_account: self.gift_rate_limited_account.load(Ordering::Relaxed),
            gift_auth_refused: self.gift_auth_refused.load(Ordering::Relaxed),
            gift_role_mismatch: self.gift_role_mismatch.load(Ordering::Relaxed),
            gift_invalid_code: self.gift_invalid_code.load(Ordering::Relaxed),
            operator_denied: self.operator_denied.load(Ordering::Relaxed),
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
    pub metrics_counters: Arc<HttpMetrics>,
    pub system_mail: Option<Arc<dyn SystemMailSender>>,
    pub gift_codes: Arc<GiftCodeStore>,
    pub roles: Arc<RoleStore>,
    pub game_data: Arc<ro3_data::GameData>,
    pub gift_account_limiter: Arc<AccountRateLimiter>,
    pub gift_ip_limiter: Arc<RateLimiter>,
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
            accounts: accounts.clone(),
            gate_public_pem,
            online,
            limiter,
            metrics,
            metrics_counters: Arc::new(HttpMetrics::default()),
            system_mail: None,
            gift_codes: Arc::new(GiftCodeStore::new(accounts.db().clone())),
            roles: Arc::new(RoleStore::new(accounts.db().clone(), 6)),
            game_data: Arc::new(ro3_data::GameData::load(std::env::temp_dir())),
            gift_account_limiter: Arc::new(AccountRateLimiter::new(10)),
            gift_ip_limiter: Arc::new(RateLimiter::new(10)),
        }
    }

    pub fn with_gift_codes(
        mut self,
        gift_codes: Arc<GiftCodeStore>,
        roles: Arc<RoleStore>,
        game_data: Arc<ro3_data::GameData>,
        gift_account_limiter: Arc<AccountRateLimiter>,
    ) -> Self {
        self.gift_codes = gift_codes;
        self.roles = roles;
        self.game_data = game_data;
        self.gift_account_limiter = gift_account_limiter;
        self
    }

    pub fn with_http_metrics(mut self, metrics_counters: Arc<HttpMetrics>) -> Self {
        self.metrics_counters = metrics_counters;
        self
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
        .route("/gift-card/use/v2", post(gift_card_use))
        .route("/prontera/gift-codes", post(create_gift_codes))
        .route("/prontera/gift-codes/disable", post(disable_gift_code))
        .with_state(state)
}

#[derive(Deserialize)]
struct GiftCardRequest {
    account_id: Option<String>,
    account_token: Option<String>,
    role_id: Option<String>,
    gift_card_code: Option<String>,
}

#[derive(Serialize)]
struct GiftCardAnswer {
    code: i32,
    message: String,
}

fn gift_answer(code: i32) -> GiftCardAnswer {
    GiftCardAnswer {
        code,
        message: match code {
            1959 => "Redeemed. The rewards were sent to your mailbox.",
            1961 => "Invalid request.",
            1962 => "Your login is no longer valid. Please log in again.",
            1963 => "This character does not belong to your account.",
            1964 => "Invalid code.",
            1965 => "This code is no longer active.",
            1966 => "This code is not active yet.",
            1967 => "This code has expired.",
            1968 => "This code has been fully redeemed.",
            1969 => "You have already redeemed this code.",
            1970 => "This code cannot be redeemed right now.",
            1971 => "Too many attempts. Please try again in a minute.",
            _ => "The code could not be redeemed. Please try again later.",
        }
        .to_owned(),
    }
}

fn gift_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

async fn read_gift_request(request: Request) -> Option<GiftCardRequest> {
    let bytes = to_bytes(request.into_body(), 8192).await.ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    Some(GiftCardRequest {
        account_id: value.get("account_id").and_then(gift_text),
        account_token: value.get("account_token").and_then(gift_text),
        role_id: value.get("role_id").and_then(gift_text),
        gift_card_code: value.get("gift_card_code").and_then(gift_text),
    })
}

async fn gift_card_use(
    State(state): State<HttpState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Json<GiftCardAnswer> {
    if !state.gift_ip_limiter.allow(client_address(peer)) {
        state
            .metrics_counters
            .gift_rate_limited_ip
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1971));
    }
    let Some(request) = read_gift_request(request).await else {
        return Json(gift_answer(1961));
    };
    let Some(account_id) = request.account_id.as_deref() else {
        state
            .metrics_counters
            .gift_auth_refused
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1962));
    };
    let Some(account_token) = request.account_token.as_deref() else {
        state
            .metrics_counters
            .gift_auth_refused
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1962));
    };
    let account = match state.accounts.resolve_token("engine", account_token).await {
        Ok(Some(account)) if account == account_id => account,
        _ => {
            state
                .metrics_counters
                .gift_auth_refused
                .fetch_add(1, Ordering::Relaxed);
            return Json(gift_answer(1962));
        }
    };
    if !state.gift_account_limiter.allow(&account) {
        state
            .metrics_counters
            .gift_rate_limited_account
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1971));
    }
    let role_id = request
        .role_id
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok());
    let Some(role_id) = role_id.filter(|value| *value > 0) else {
        state
            .metrics_counters
            .gift_role_mismatch
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1963));
    };
    let owned = match state.roles.get(role_id).await {
        Ok(Some(role)) => role.account == account,
        _ => false,
    };
    if !owned {
        state
            .metrics_counters
            .gift_role_mismatch
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1963));
    }
    let Some(code) = request
        .gift_card_code
        .as_deref()
        .map(str::trim)
        .filter(|code| !code.is_empty() && code.len() <= 64)
    else {
        state
            .metrics_counters
            .gift_invalid_code
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1964));
    };
    let Some(saved) = state.gift_codes.read(code, &account).await.ok().flatten() else {
        state
            .metrics_counters
            .gift_invalid_code
            .fetch_add(1, Ordering::Relaxed);
        return Json(gift_answer(1964));
    };
    let now = unix_now();
    if let Some(refusal) = saved.refusal(now) {
        return Json(gift_answer(refusal));
    }
    let Some(attachments) = parse_gift_items(state.game_data.as_ref(), &saved.items) else {
        return Json(gift_answer(1970));
    };
    let result = state
        .gift_codes
        .redeem(
            code,
            &account,
            role_id,
            now,
            move |conn, redeemed, source_key| {
                ro3_db::gift_codes::write_gift_mail(
                    conn,
                    role_id,
                    now,
                    &redeemed.code,
                    source_key,
                    attachments,
                )
                .map_err(|error| error.to_string())
            },
        )
        .await;
    match result {
        Ok(Ok(_)) => {
            tracing::info!(%account, role_id, code, "gift code redeemed");
            Json(gift_answer(1959))
        }
        Ok(Err(code)) => {
            match code {
                1963 => {
                    state
                        .metrics_counters
                        .gift_role_mismatch
                        .fetch_add(1, Ordering::Relaxed);
                }
                1964 => {
                    state
                        .metrics_counters
                        .gift_invalid_code
                        .fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
            Json(gift_answer(code))
        }
        Err(error) => {
            tracing::error!(%error, "gift code redemption failed");
            Json(gift_answer(1972))
        }
    }
}

fn parse_gift_items(
    data: &ro3_data::GameData,
    raw: &str,
) -> Option<Vec<ro3_db::mailbox::MailAttachment>> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let rows = value.as_array()?;
    if rows.is_empty() {
        return None;
    }
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let pair = row.as_array()?;
        if pair.len() != 2 {
            return None;
        }
        let entry = i32::try_from(pair[0].as_i64()?).ok()?;
        let count = pair[1].as_i64()?;
        if entry <= 0
            || count <= 0
            || count > i64::from(i32::MAX)
            || data.row("ItemConfig", i64::from(entry)).is_none()
        {
            return None;
        }
        items.push(ro3_db::mailbox::MailAttachment { entry, count });
    }
    Some(items)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Deserialize)]
struct DisableGiftCode {
    code: String,
    disabled: bool,
}

async fn create_gift_codes(
    State(state): State<HttpState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    request: Result<Json<CreateGiftCodes>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if !operator_allowed(&state, peer, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Json(request) = match request {
        Ok(request) => request,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let actor = headers
        .get("x-prontera-operator")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("operator");
    match state.gift_codes.create(actor, request, unix_now()).await {
        Ok(CreateGiftCodesResult::Created(codes)) => {
            Json(json!({ "code": 0, "codes": codes })).into_response()
        }
        Ok(CreateGiftCodesResult::Invalid) => Json(json!({ "code": 1961 })).into_response(),
        Ok(CreateGiftCodesResult::Duplicate) => Json(json!({ "code": 1964 })).into_response(),
        Err(error) => {
            tracing::error!(%error, "gift code creation failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn disable_gift_code(
    State(state): State<HttpState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    request: Result<Json<DisableGiftCode>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if !operator_allowed(&state, peer, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Json(request) = match request {
        Ok(request) => request,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let actor = headers
        .get("x-prontera-operator")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("operator");
    match state
        .gift_codes
        .set_disabled(actor, &request.code, request.disabled, unix_now())
        .await
    {
        Ok(Some(disabled)) => Json(json!({ "code": 0, "disabled": disabled })).into_response(),
        Ok(None) => Json(json!({ "code": 1964 })).into_response(),
        Err(error) => {
            tracing::error!(%error, "gift code update failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub struct AccountRateLimiter {
    per_minute: u32,
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl AccountRateLimiter {
    pub fn new(per_minute: u32) -> Self {
        Self {
            per_minute: per_minute.max(1),
            windows: Mutex::new(HashMap::new()),
        }
    }

    pub fn allow(&self, account: &str) -> bool {
        self.allow_at(account, Instant::now())
    }

    fn allow_at(&self, account: &str, now: Instant) -> bool {
        let mut windows = self.windows.lock();
        if windows.len() >= MAX_WINDOWS && !windows.contains_key(account) {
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
                    .map(|(account, _)| account.clone());
                if let Some(oldest) = oldest {
                    windows.remove(&oldest);
                }
            }
        }
        let entry = windows.entry(account.to_owned()).or_insert((now, 0));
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
        state
            .metrics_counters
            .login_rate_limited
            .fetch_add(1, Ordering::Relaxed);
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
            state
                .metrics_counters
                .login_refused
                .fetch_add(1, Ordering::Relaxed);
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
    let allowed = check_operator_allowed(state, peer, headers);
    if !allowed {
        state
            .metrics_counters
            .operator_denied
            .fetch_add(1, Ordering::Relaxed);
    }
    allowed
}

fn check_operator_allowed(state: &HttpState, peer: SocketAddr, headers: &HeaderMap) -> bool {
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
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                IpAddr::V4(v4)
            } else {
                IpAddr::V6(ip)
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    struct GiftFixture {
        _root: std::path::PathBuf,
        state: HttpState,
        token: String,
        role_id: i64,
    }

    impl GiftFixture {
        async fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "ro3-http-gift-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(root.join("config")).unwrap();
            std::fs::write(
                root.join("config/ItemConfig.json"),
                serde_json::to_vec(&serde_json::json!({
                    "501": {"_iID": 501, "_iType": 2, "_iStackLimit": 10}
                }))
                .unwrap(),
            )
            .unwrap();
            let db =
                Arc::new(ro3_db::Db::open(ro3_db::DbConfig::new(root.join("db.sqlite"))).unwrap());
            let accounts = Arc::new(AccountStore::new(db.clone(), true));
            assert!(matches!(
                accounts
                    .login_or_register("alice", "secret", "test", "127.0.0.1")
                    .await
                    .unwrap(),
                LoginOutcome::Ok(_)
            ));
            let token = accounts.issue_token("engine", "alice", 16).await.unwrap();
            let roles = Arc::new(RoleStore::new(db.clone(), 6));
            let role = roles
                .create(ro3_db::roles::NewRole {
                    account: "alice",
                    area: 1,
                    name: "HttpGift",
                    sex: 1,
                    career: 1000,
                    hair: 1,
                    spawn: ro3_db::roles::Spawn::default(),
                })
                .await
                .unwrap();
            let config = Arc::new(HttpConfig {
                operator_token: Some("operator-secret".into()),
                ..Default::default()
            });
            let state = HttpState::new(
                config,
                accounts,
                "test-key".into(),
                Arc::new(AtomicU64::new(0)),
                Arc::new(|| json!({})),
            )
            .with_gift_codes(
                Arc::new(GiftCodeStore::new(db)),
                roles,
                Arc::new(ro3_data::GameData::load(&root)),
                Arc::new(AccountRateLimiter::new(100)),
            );
            Self {
                _root: root,
                state,
                token,
                role_id: role.id,
            }
        }

        fn body(&self, code: &str, account: &str, token: &str, role_id: i64) -> Request {
            Request::builder()
                .uri("/gift-card/use/v2")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::to_vec(&json!({
                        "account_id": account,
                        "account_token": token,
                        "role_id": role_id,
                        "gift_card_code": code
                    }))
                    .unwrap(),
                ))
                .unwrap()
        }

        async fn redeem(
            &self,
            code: &str,
            account: &str,
            token: &str,
            role_id: i64,
        ) -> serde_json::Value {
            let response = gift_card_use(
                State(self.state.clone()),
                ConnectInfo(test_peer()),
                self.body(code, account, token, role_id),
            )
            .await;
            serde_json::to_value(response.0).unwrap()
        }
    }

    #[tokio::test]
    async fn gift_http_contract_authenticates_and_delivers_once() {
        let fixture = GiftFixture::new().await;
        assert!(matches!(
            fixture
                .state
                .gift_codes
                .create(
                    "operator",
                    CreateGiftCodes {
                        codes: vec!["HTTP".into()],
                        items: "[[501,2]]".into(),
                        max_uses: 0,
                        per_account: 1,
                        starts_utc: None,
                        expires_utc: None,
                        note: None,
                    },
                    unix_now(),
                )
                .await
                .unwrap(),
            CreateGiftCodesResult::Created(_)
        ));
        assert_eq!(
            fixture
                .redeem("HTTP", "alice", "wrong", fixture.role_id)
                .await["code"],
            1962
        );
        assert_eq!(
            fixture
                .redeem("HTTP", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1959
        );
        assert_eq!(
            fixture
                .redeem("HTTP", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1969
        );
        let raw = fixture
            .state
            .roles
            .db()
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT payload FROM mailbox WHERE role_id = ?1",
                    [fixture.role_id],
                    |row| row.get::<_, Vec<u8>>(0),
                )?)
            })
            .await
            .unwrap();
        let mail: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(mail["Letters"].as_array().unwrap().len(), 1);
        assert_eq!(mail["Letters"][0]["Title"], "Gift code reward");
        assert_eq!(mail["Letters"][0]["Attachments"][0]["Count"], 2);
        let _ = std::fs::remove_dir_all(fixture._root);
    }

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

    #[test]
    fn http_metrics_snapshot_defaults_to_zero() {
        let metrics = HttpMetrics::default();
        let snap = metrics.snapshot();
        assert_eq!(snap, HttpMetricsSnapshot::default());
        let json = serde_json::to_value(snap).unwrap();
        assert_eq!(
            json,
            json!({
                "login_rate_limited": 0,
                "login_refused": 0,
                "gift_rate_limited_ip": 0,
                "gift_rate_limited_account": 0,
                "gift_auth_refused": 0,
                "gift_role_mismatch": 0,
                "gift_invalid_code": 0,
                "operator_denied": 0,
            })
        );
    }

    #[tokio::test]
    async fn login_refusals_and_rate_limits_increment_counters() {
        let fixture = GiftFixture::new().await;
        let shared = Arc::new(HttpMetrics::default());
        let config = Arc::new(HttpConfig {
            login_attempts_per_minute: 1,
            ..(*fixture.state.config).clone()
        });
        let state = HttpState::new(
            config,
            fixture.state.accounts.clone(),
            "test-key".into(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(|| json!({})),
        )
        .with_http_metrics(shared.clone());

        let refused = login(
            State(state.clone()),
            ConnectInfo(test_peer()),
            Form(LoginForm {
                identity: Some("alice".into()),
                credential: Some("wrong-secret".into()),
            }),
        )
        .await;
        assert_eq!(refused.status(), StatusCode::OK);
        let body = to_bytes(refused.into_body(), 1024).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["code"], 401);

        let limited = login(
            State(state),
            ConnectInfo(test_peer()),
            Form(LoginForm {
                identity: Some("alice".into()),
                credential: Some("secret".into()),
            }),
        )
        .await;
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

        assert_eq!(
            shared.snapshot(),
            HttpMetricsSnapshot {
                login_rate_limited: 1,
                login_refused: 1,
                ..HttpMetricsSnapshot::default()
            }
        );
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn gift_refusals_and_rate_limits_increment_counters() {
        let mut fixture = GiftFixture::new().await;
        let shared = Arc::new(HttpMetrics::default());
        fixture.state = fixture.state.with_http_metrics(shared.clone());

        // 1962: missing account_id, missing account_token, invalid token.
        let missing_account = Request::builder()
            .uri("/gift-card/use/v2")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "account_token": fixture.token,
                    "role_id": fixture.role_id,
                    "gift_card_code": "NOPE"
                }))
                .unwrap(),
            ))
            .unwrap();
        assert_eq!(
            gift_card_use(
                State(fixture.state.clone()),
                ConnectInfo(test_peer()),
                missing_account,
            )
            .await
            .0
            .code,
            1962
        );
        let missing_token = Request::builder()
            .uri("/gift-card/use/v2")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "account_id": "alice",
                    "role_id": fixture.role_id,
                    "gift_card_code": "NOPE"
                }))
                .unwrap(),
            ))
            .unwrap();
        assert_eq!(
            gift_card_use(
                State(fixture.state.clone()),
                ConnectInfo(test_peer()),
                missing_token,
            )
            .await
            .0
            .code,
            1962
        );
        assert_eq!(
            fixture
                .redeem("NOPE", "alice", "wrong-token", fixture.role_id)
                .await["code"],
            1962
        );

        // 1963: invalid role_id and unowned role_id.
        assert_eq!(
            fixture.redeem("NOPE", "alice", &fixture.token, 0).await["code"],
            1963
        );
        assert_eq!(
            fixture
                .redeem("NOPE", "alice", &fixture.token, fixture.role_id + 999)
                .await["code"],
            1963
        );

        // 1964: blank code and unknown code.
        assert_eq!(
            fixture
                .redeem("   ", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1964
        );
        assert_eq!(
            fixture
                .redeem("UNKNOWN", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1964
        );

        // 1971: account limiter.
        fixture.state.gift_account_limiter = Arc::new(AccountRateLimiter::new(1));
        assert_eq!(
            fixture
                .redeem("UNKNOWN", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1964
        );
        assert_eq!(
            fixture
                .redeem("UNKNOWN", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1971
        );

        // 1971: IP limiter.
        fixture.state.gift_ip_limiter = Arc::new(RateLimiter::new(1));
        assert_eq!(
            fixture
                .redeem("UNKNOWN", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1971
        );
        assert_eq!(
            fixture
                .redeem("UNKNOWN", "alice", &fixture.token, fixture.role_id)
                .await["code"],
            1971
        );

        assert_eq!(
            shared.snapshot(),
            HttpMetricsSnapshot {
                gift_rate_limited_ip: 1,
                gift_rate_limited_account: 2,
                gift_auth_refused: 3,
                gift_role_mismatch: 2,
                gift_invalid_code: 3,
                ..HttpMetricsSnapshot::default()
            }
        );
        let _ = std::fs::remove_dir_all(fixture._root);
    }

    #[tokio::test]
    async fn operator_denied_increments_on_every_rejection_path() {
        let fixture = GiftFixture::new().await;
        let shared = Arc::new(HttpMetrics::default());
        let state = fixture.state.with_http_metrics(shared.clone());

        let no_token_config = Arc::new(HttpConfig {
            operator_token: None,
            ..(*state.config).clone()
        });
        let no_token_state = HttpState::new(
            no_token_config,
            state.accounts.clone(),
            "test-key".into(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(|| json!({})),
        )
        .with_http_metrics(shared.clone());

        let mut valid_headers = HeaderMap::new();
        valid_headers.insert("x-prontera-operator", "operator-secret".parse().unwrap());
        let remote_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)), 40000);

        // 1. No configured operator token.
        assert!(!operator_allowed(
            &no_token_state,
            test_peer(),
            &valid_headers
        ));
        // 2. Non-loopback peer.
        assert!(!operator_allowed(&state, remote_peer, &valid_headers));
        // 3-5. Proxy forwarding headers.
        for header_name in ["x-forwarded-for", "forwarded", "x-real-ip"] {
            let mut headers = valid_headers.clone();
            headers.insert(header_name, "203.0.113.10".parse().unwrap());
            assert!(!operator_allowed(&state, test_peer(), &headers));
        }
        // 6. Missing operator header.
        assert!(!operator_allowed(&state, test_peer(), &HeaderMap::new()));
        // 7. Wrong operator header via /prontera/metrics handler.
        let mut wrong_headers = HeaderMap::new();
        wrong_headers.insert("x-prontera-operator", "wrong".parse().unwrap());
        let denied = metrics(
            State(state.clone()),
            ConnectInfo(test_peer()),
            wrong_headers,
        )
        .await;
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);

        // Allowed request must not increment operator_denied.
        let allowed = metrics(State(state), ConnectInfo(test_peer()), valid_headers).await;
        assert_eq!(allowed.status(), StatusCode::OK);

        assert_eq!(
            shared.snapshot(),
            HttpMetricsSnapshot {
                operator_denied: 7,
                ..HttpMetricsSnapshot::default()
            }
        );
        let _ = std::fs::remove_dir_all(fixture._root);
    }
}
