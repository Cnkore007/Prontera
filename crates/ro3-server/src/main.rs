//! Prontera server: configuration, listeners and shutdown.
//!
//! Three listeners share one process and one database:
//!
//! * HTTP (default 5380): SDK login, server list, gate public key, status;
//! * MicroGate (20000): login verification and the role list over Phonest;
//! * GameGate (33100): the encrypted game channel and the role screen.
//!
//! The game loop is a dedicated thread (see `ro3-world`); everything else is async.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::Parser;
use serde::Deserialize;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use ro3_crypto::GateCrypto;
use ro3_db::{AccountStore, Db, DbConfig, GiftCodeStore, RoleStore};
use ro3_http::{HttpConfig, HttpState, SystemMailRequest, SystemMailSender};
use ro3_micro::{
    spawn_micro_gate, ClusterConfig, GateAuthRegistry, MicroGateState, MicroRouter,
    MicroServiceState,
};
use ro3_world::{spawn_game_gate, GameGateState, WorldConfig, WorldHandle};

mod glory_rank;

#[derive(Parser)]
#[command(name = "prontera-server", about = "Prontera game server")]
struct Args {
    /// Path to the TOML configuration (defaults are used when absent).
    #[arg(long, default_value = "prontera.toml")]
    config: PathBuf,
}

struct HttpMailSender {
    mail: ro3_micro::MailService,
}

impl SystemMailSender for HttpMailSender {
    fn deliver<'a>(
        &'a self,
        request: SystemMailRequest,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        let attachments = request
            .attachments
            .into_iter()
            .map(|attachment| ro3_micro::MailAttachment {
                entry: attachment.entry,
                count: attachment.count,
            })
            .collect();
        Box::pin(self.mail.deliver_system_mail_with_attachments(
            request.role_id,
            request.title,
            request.content,
            attachments,
        ))
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
#[derive(Default)]
struct Config {
    server: ServerConfig,
    cluster: ClusterSettings,
    accounts: AccountsConfig,
    world: WorldSettings,
    localization: LocalizationConfig,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct ServerConfig {
    bind: String,
    public_host: String,
    http_port: u16,
    micro_port: u16,
    game_port: u16,
    data_dir: PathBuf,
    /// Client export root (`config/`, `sceneeditor/`, `nav/`); defaults to `data_dir`.
    game_data_dir: Option<PathBuf>,
    /// Maximum time live sessions may drain after SIGINT/SIGTERM (1..=3600 seconds).
    drain_timeout_seconds: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0".into(),
            public_host: "127.0.0.1".into(),
            http_port: 5380,
            micro_port: 20000,
            game_port: 33100,
            data_dir: PathBuf::from("data"),
            game_data_dir: None,
            drain_timeout_seconds: 120,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct ClusterSettings {
    id: i32,
    name: String,
    area: i32,
    area_name: String,
    big_area: i32,
    utc_offset_seconds: i64,
    tz: String,
}

impl Default for ClusterSettings {
    fn default() -> Self {
        Self {
            id: 1,
            name: "Prontera".into(),
            area: 1,
            area_name: "Prontera".into(),
            big_area: 168,
            utc_offset_seconds: 8 * 3600,
            tz: "Asia/Shanghai".into(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct AccountsConfig {
    allow_registration: bool,
    max_roles: usize,
    operator_token: Option<String>,
    login_attempts_per_minute: u32,
}

impl Default for AccountsConfig {
    fn default() -> Self {
        Self {
            allow_registration: true,
            max_roles: 6,
            operator_token: None,
            login_attempts_per_minute: 20,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct WorldSettings {
    tick_ms: u64,
    position_save_seconds: u64,
    /// `ServerOptions.WalkCheck`: "enforce" snaps a refused walk back, "log" lets it
    /// through, "off" accepts everything.
    walk_check: String,
    /// "instant" or the upstream "responders" founding flow.
    guild_founding: String,
    /// Case-insensitive substrings refused in guild-authored text.
    guild_blocked_words: Vec<String>,
    reconnect_grace_seconds: u64,
}

impl Default for WorldSettings {
    fn default() -> Self {
        Self {
            tick_ms: 50,
            position_save_seconds: 5,
            walk_check: "enforce".into(),
            guild_founding: "instant".into(),
            guild_blocked_words: Vec::new(),
            reconnect_grace_seconds: 60,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LocalizationConfig {
    /// Display-only locale for server-rendered text such as NPC names.
    locale: Option<String>,
    /// Directory containing `<locale>/text.json`; relative to the process working directory.
    dir: Option<PathBuf>,
}

fn load_config(path: &std::path::Path) -> Result<Config> {
    match ro3_data::read_regular_file(path, ro3_data::MAX_DATA_FILE_BYTES).and_then(|bytes| {
        String::from_utf8(bytes)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
    }) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            warn!(path = %path.display(), "configuration not found; using defaults");
            Ok(Config::default())
        }
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

const MAX_UTC_OFFSET_SECONDS: i64 = 14 * 3600;

fn config_warnings(config: &Config) -> Vec<String> {
    let mut warnings = Vec::new();
    let walk_check = config.world.walk_check.trim();
    if !matches!(walk_check, "enforce" | "log" | "off") {
        warnings.push(format!(
            "world.walk_check {:?} is unrecognized; falling back to \"log\" (expected \"enforce\", \"log\", or \"off\")",
            config.world.walk_check
        ));
    }
    let guild_founding = config.world.guild_founding.trim();
    if !guild_founding.eq_ignore_ascii_case("instant")
        && !guild_founding.eq_ignore_ascii_case("responders")
    {
        warnings.push(format!(
            "world.guild_founding {:?} is unrecognized; falling back to \"instant\" (expected \"instant\" or \"responders\")",
            config.world.guild_founding
        ));
    }
    warnings
}

fn validate_config(config: &Config) -> Result<()> {
    if config.server.public_host.trim().is_empty() {
        bail!("server.public_host must not be blank");
    }
    if config.server.data_dir.as_os_str().is_empty() {
        bail!("server.data_dir must not be empty");
    }
    for (name, port) in [
        ("server.http_port", config.server.http_port),
        ("server.micro_port", config.server.micro_port),
        ("server.game_port", config.server.game_port),
    ] {
        if port == 0 {
            bail!("{name} must be from 1 to 65535");
        }
    }
    if config.server.http_port == config.server.micro_port {
        bail!(
            "server.http_port and server.micro_port must be distinct (both are {})",
            config.server.http_port
        );
    }
    if config.server.http_port == config.server.game_port {
        bail!(
            "server.http_port and server.game_port must be distinct (both are {})",
            config.server.http_port
        );
    }
    if config.server.micro_port == config.server.game_port {
        bail!(
            "server.micro_port and server.game_port must be distinct (both are {})",
            config.server.micro_port
        );
    }
    if !(1..=3600).contains(&config.server.drain_timeout_seconds) {
        bail!("server.drain_timeout_seconds must be from 1 to 3600");
    }
    if !(-MAX_UTC_OFFSET_SECONDS..=MAX_UTC_OFFSET_SECONDS)
        .contains(&config.cluster.utc_offset_seconds)
    {
        bail!(
            "cluster.utc_offset_seconds must be from -{MAX_UTC_OFFSET_SECONDS} to {MAX_UTC_OFFSET_SECONDS} (-14h to +14h)"
        );
    }
    if !(1..=100).contains(&config.accounts.max_roles) {
        bail!("accounts.max_roles must be from 1 to 100");
    }
    if !(1..=10_000).contains(&config.accounts.login_attempts_per_minute) {
        bail!("accounts.login_attempts_per_minute must be from 1 to 10000");
    }
    // `tokio::time::interval` panics at zero; very long ticks also make a live server unusable.
    if !(1..=1000).contains(&config.world.tick_ms) {
        bail!("world.tick_ms must be from 1 to 1000");
    }
    if !(1..=3600).contains(&config.world.position_save_seconds) {
        bail!("world.position_save_seconds must be from 1 to 3600");
    }
    // Zero explicitly disables same-role reconnect grace (used by E2E scripts and documented in example config).
    if config.world.reconnect_grace_seconds > 3600 {
        bail!("world.reconnect_grace_seconds must be from 0 to 3600 (0 disables grace)");
    }
    for warning in config_warnings(config) {
        warn!("{warning}");
    }
    Ok(())
}

fn log_startup_summary(
    config: &Config,
    bind: IpAddr,
    walk_check: ro3_world::WalkCheck,
    guild_founding: ro3_world::GuildFoundingMode,
) {
    let operator_token_configured = config
        .accounts
        .operator_token
        .as_deref()
        .is_some_and(|token| !token.is_empty());
    info!(
        %bind,
        public_host = %config.server.public_host,
        http_port = config.server.http_port,
        micro_port = config.server.micro_port,
        game_port = config.server.game_port,
        data_dir = %config.server.data_dir.display(),
        drain_timeout_seconds = config.server.drain_timeout_seconds,
        cluster_id = config.cluster.id,
        utc_offset_seconds = config.cluster.utc_offset_seconds,
        allow_registration = config.accounts.allow_registration,
        max_roles = config.accounts.max_roles,
        login_attempts_per_minute = config.accounts.login_attempts_per_minute,
        operator_token_configured,
        tick_ms = config.world.tick_ms,
        position_save_seconds = config.world.position_save_seconds,
        reconnect_grace_seconds = config.world.reconnect_grace_seconds,
        ?walk_check,
        ?guild_founding,
        "configuration validated"
    );
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    let config = load_config(&args.config)?;
    let bind: IpAddr =
        config.server.bind.parse().with_context(|| {
            format!("server.bind {:?} is not an IP address", config.server.bind)
        })?;
    validate_config(&config)?;
    let walk_check = ro3_world::WalkCheck::from_option(&config.world.walk_check);
    let guild_founding = ro3_world::GuildFoundingMode::from_option(&config.world.guild_founding);
    log_startup_summary(&config, bind, walk_check, guild_founding);

    ro3_private_files::ensure_private_dir(&config.server.data_dir)?;
    let crypto = Arc::new(GateCrypto::load_or_create(&config.server.data_dir)?);
    let db = Arc::new(Db::open(DbConfig::new(
        config.server.data_dir.join("prontera.db"),
    ))?);
    let accounts = Arc::new(AccountStore::new(
        db.clone(),
        config.accounts.allow_registration,
    ));
    let roles = Arc::new(RoleStore::new(db.clone(), config.accounts.max_roles));
    let online = Arc::new(AtomicU64::new(0));
    let gate_auths = GateAuthRegistry::new();

    // The client's exported tables; without an export the server still runs with empty content.
    let game_data_root = config
        .server
        .game_data_dir
        .clone()
        .unwrap_or_else(|| config.server.data_dir.clone());
    let game_data = Arc::new(ro3_data::GameData::load_with_localization(
        game_data_root,
        ro3_data::localization::LocalizationSettings {
            locale: config.localization.locale.clone(),
            dir: config.localization.dir.clone(),
        },
    ));
    let world_data = Arc::new(ro3_data::WorldData::new(game_data.clone()));
    let server_open_time_secs = db
        .get_or_set_server_open_time(now_secs())
        .await
        .context("initialize durable server opening time")?;
    let social =
        ro3_micro::social::shared_state_with_data(db.clone(), roles.clone(), game_data.clone());

    let party_service = Arc::new(ro3_micro::services::PartyService::default());
    let world = WorldHandle::start(
        WorldConfig {
            tick_ms: config.world.tick_ms,
            max_roles_per_account: config.accounts.max_roles,
            position_save_interval: Duration::from_secs(config.world.position_save_seconds),
            server_open_time_secs,
            cluster_id: config.cluster.id,
            utc_offset_seconds: config.cluster.utc_offset_seconds,
            walk_check,
            guild_founding,
            guild_blocked_words: config.world.guild_blocked_words.clone(),
            reconnect_grace_seconds: config.world.reconnect_grace_seconds,
            mail: Some(social.mail.clone()),
            party_service: Some(party_service.clone()),
        },
        roles.clone(),
        world_data,
        online.clone(),
        gate_auths.clone(),
    );

    let net_metrics = Arc::new(ro3_net::Metrics::default());
    let http_metrics = Arc::new(ro3_http::HttpMetrics::default());
    let metrics_json = {
        let net = net_metrics.clone();
        let world_metrics = world.metrics.clone();
        let db = db.clone();
        let http = http_metrics.clone();
        Arc::new(move || {
            metrics::build_snapshot(
                net.snapshot(),
                &world_metrics,
                db.metrics(),
                http.snapshot(),
                ro3_net::message_metrics(),
            )
        }) as Arc<dyn Fn() -> serde_json::Value + Send + Sync>
    };

    let http_config = Arc::new(HttpConfig {
        bind,
        public_host: config.server.public_host.clone(),
        http_port: config.server.http_port,
        micro_port: config.server.micro_port,
        game_port: config.server.game_port,
        cluster_id: config.cluster.id,
        cluster_name: config.cluster.name.clone(),
        area_name: config.cluster.area_name.clone(),
        big_area: config.cluster.big_area,
        area: config.cluster.area,
        utc_offset_seconds: config.cluster.utc_offset_seconds,
        tz: config.cluster.tz.clone(),
        allow_registration: config.accounts.allow_registration,
        operator_token: config.accounts.operator_token.clone(),
        login_attempts_per_minute: config.accounts.login_attempts_per_minute,
    });
    let http_state = HttpState::new(
        http_config.clone(),
        accounts.clone(),
        crypto.public_key_pem().to_string(),
        online.clone(),
        metrics_json,
    )
    .with_http_metrics(http_metrics)
    .with_gift_codes(
        Arc::new(GiftCodeStore::new(db.clone())),
        roles.clone(),
        game_data.clone(),
        Arc::new(ro3_http::AccountRateLimiter::new(10)),
    )
    .with_system_mail_sender(Arc::new(HttpMailSender {
        mail: social.mail.clone(),
    }));
    let http_listener = tokio::net::TcpListener::bind(SocketAddr::new(bind, http_config.http_port))
        .await
        .with_context(|| format!("binding HTTP port {}", http_config.http_port))?;
    info!(port = http_config.http_port, "HTTP listening");
    let http_task = tokio::spawn(async move {
        let service =
            ro3_http::router(http_state).into_make_service_with_connect_info::<SocketAddr>();
        if let Err(error) = axum::serve(http_listener, service).await {
            warn!(%error, "HTTP server stopped");
        }
    });

    let micro_listener =
        tokio::net::TcpListener::bind(SocketAddr::new(bind, config.server.micro_port))
            .await
            .with_context(|| format!("binding MicroGate port {}", config.server.micro_port))?;
    info!(port = config.server.micro_port, "MicroGate listening");
    let rank = Arc::new(ro3_micro::rank::RankService::with_glory_repository(
        roles.clone(),
        game_data.clone(),
        Arc::new(glory_rank::WorldGloryRankRepository::new(
            roles.db().clone(),
        )),
    ));
    let mut micro_router = MicroRouter::with_rank_service(rank.clone());
    micro_router.party = party_service;
    let micro_state = Arc::new(MicroGateState {
        router: micro_router,
        services: MicroServiceState {
            accounts: accounts.clone(),
            roles: roles.clone(),
            cluster: ClusterConfig {
                id: config.cluster.id,
                name: config.cluster.name.clone(),
            },
            gate_auths,
            rank,
        },
        crypto: crypto.clone(),
    });
    let micro_task = spawn_micro_gate(micro_listener, micro_state, net_metrics.clone());

    let game_listener =
        tokio::net::TcpListener::bind(SocketAddr::new(bind, config.server.game_port))
            .await
            .with_context(|| format!("binding GameGate port {}", config.server.game_port))?;
    info!(port = config.server.game_port, "GameGate listening");
    let game_state = Arc::new(GameGateState {
        crypto: crypto.clone(),
        accounts,
        world: world.clone(),
    });
    let game_task = spawn_game_gate(game_listener, game_state, net_metrics.clone());

    let shutdown_signal = async {
        #[cfg(unix)]
        {
            let mut terminate =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("install SIGTERM handler");
            tokio::select! {
                result = tokio::signal::ctrl_c() => { result.ok(); }
                _ = terminate.recv() => {}
            }
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await.ok();
    };
    shutdown_signal.await;
    info!("shutting down");
    http_task.abort();
    micro_task.abort();
    game_task.abort();
    let _ = http_task.await;
    let _ = micro_task.await;
    let _ = game_task.await;
    let drain_timeout = Duration::from_secs(config.server.drain_timeout_seconds);
    let finalize_timeout = Duration::from_secs(5);
    let world_stopped = tokio::time::timeout(
        drain_timeout + finalize_timeout,
        world.shutdown_with_drain(drain_timeout),
    )
    .await;
    match world_stopped {
        Ok(Ok(())) => {}
        Ok(Err(error)) => bail!("world shutdown failed: {error}"),
        Err(_) => bail!("world shutdown exceeded its drain and finalization deadline"),
    }
    let flushed = tokio::time::timeout(finalize_timeout, db.flush()).await;
    match flushed {
        Ok(Ok(())) => {}
        Ok(Err(error)) => bail!("database flush on shutdown failed: {error:#}"),
        Err(error) => bail!("database flush on shutdown timed out: {error}"),
    }
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

mod metrics {
    use serde_json::{json, Value};

    pub(crate) fn build_snapshot(
        tcp: ro3_net::MetricsSnapshot,
        world_metrics: &ro3_world::WorldMetrics,
        db: ro3_db::MetricsSnapshot,
        http: ro3_http::HttpMetricsSnapshot,
        messages: &ro3_metrics::MessageMetrics,
    ) -> Value {
        let world = world_metrics.snapshot();
        let tick_duration_ms = world_metrics.tick_duration_snapshot();
        let walk_refused_total = world
            .walk_refused
            .saturating_add(world.walk_refused_log_only);
        let abnormal_movement_total = walk_refused_total
            .saturating_add(world.walk_dropped_dead_or_frozen)
            .saturating_add(world.walk_dropped_carry_predated)
            .saturating_add(world.ride_invalid_face_refused);
        let action_abuse_total = world
            .skill_cast_cooldown_refused
            .saturating_add(world.vehicle_out_of_range_refused);
        // `gate_reconnect_refused` is a superset of `gate_reconnect_rate_limited`,
        // so only count `gate_reconnect_refused` here to avoid double-counting.
        let gate_abuse_total = world
            .gate_unencrypted_connect_refused
            .saturating_add(world.gate_invalid_sign_refused)
            .saturating_add(world.gate_switch_account_mismatch)
            .saturating_add(world.gate_reconnect_refused)
            .saturating_add(world.gate_ip_conn_limited);
        let http_abuse_total = http
            .login_rate_limited
            .saturating_add(http.login_refused)
            .saturating_add(http.gift_rate_limited_ip)
            .saturating_add(http.gift_rate_limited_account)
            .saturating_add(http.gift_auth_refused)
            .saturating_add(http.gift_role_mismatch)
            .saturating_add(http.gift_invalid_code)
            .saturating_add(http.operator_denied);
        json!({
            "tcp": tcp,
            "world": {
                "messages": world.messages,
                "refused": world.refused,
                "role_selects": world.role_selects,
                "role_creates": world.role_creates,
                "walk_refused": world.walk_refused,
                "walk_refused_log_only": world.walk_refused_log_only,
                "walk_refused_nan": world.walk_refused_nan,
                "walk_refused_unwalkable": world.walk_refused_unwalkable,
                "walk_refused_blocked": world.walk_refused_blocked,
                "walk_refused_detour_too_long": world.walk_refused_detour_too_long,
                "walk_refused_too_fast": world.walk_refused_too_fast,
                "walk_dropped_dead_or_frozen": world.walk_dropped_dead_or_frozen,
                "walk_dropped_carry_predated": world.walk_dropped_carry_predated,
                "gate_unencrypted_connect_refused": world.gate_unencrypted_connect_refused,
                "gate_invalid_sign_refused": world.gate_invalid_sign_refused,
                "gate_switch_account_mismatch": world.gate_switch_account_mismatch,
                "gate_reconnect_rate_limited": world.gate_reconnect_rate_limited,
                "gate_reconnect_refused": world.gate_reconnect_refused,
                "gate_ip_conn_limited": world.gate_ip_conn_limited,
                "skill_cast_cooldown_refused": world.skill_cast_cooldown_refused,
                "ride_invalid_face_refused": world.ride_invalid_face_refused,
                "vehicle_out_of_range_refused": world.vehicle_out_of_range_refused,
                "ticks_total": world.ticks_total,
                "slow_ticks_total": world.slow_ticks_total,
                "max_tick_ms": world.max_tick_ms,
                "slow_tick_streak": world.slow_tick_streak,
                "slow_tick_max_streak": world.slow_tick_max_streak,
                "slow_tick_alerts_total": world.slow_tick_alerts_total,
                "tick_duration_ms": tick_duration_ms,
                "checkpoint_async_submitted": world.checkpoint_async_submitted,
                "checkpoint_async_coalesced": world.checkpoint_async_coalesced,
                "checkpoint_async_completed": world.checkpoint_async_completed,
                "checkpoint_async_failed": world.checkpoint_async_failed,
                "checkpoint_in_flight": world.checkpoint_in_flight,
            },
            "http": http,
            "anticheat": {
                "abnormal_movement_total": abnormal_movement_total,
                "action_abuse_total": action_abuse_total,
                "gate_abuse_total": gate_abuse_total,
                "http_abuse_total": http_abuse_total,
                "walk_refused_total": walk_refused_total,
                "walk_refused_log_only": world.walk_refused_log_only,
            },
            "alerts": {
                "slow_tick_streak": world.slow_tick_streak,
                "slow_tick_alert_active": world.slow_tick_alert_active(),
                "slow_tick_alerts_total": world.slow_tick_alerts_total,
                "checkpoint_failures_present": world.checkpoint_async_failed > 0,
            },
            "database": {
                "jobs_total": db.jobs_total,
                "groups_total": db.groups_total,
                "group_jobs_max": db.group_jobs_max,
                "failures_total": db.failures_total,
                "last_group_us": db.last_group_us,
            },
            "inbound": messages.inbound_snapshot(),
            "outbound": messages.outbound_snapshot(),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::BTreeSet;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        #[test]
        fn snapshot_is_additive_and_uses_upstream_histogram_shape() {
            let empty_messages = ro3_metrics::MessageMetrics::default();
            let empty_world = ro3_world::WorldMetrics::default();
            let tcp = || ro3_net::MetricsSnapshot {
                connections_active: 2,
                connections_total: 7,
                refused: 1,
                frames_in: 11,
                frames_out: 13,
                bytes_in: 1024,
                bytes_out: 2048,
            };
            let db = || ro3_db::MetricsSnapshot {
                jobs_total: 17,
                groups_total: 5,
                group_jobs_max: 4,
                failures_total: 1,
                last_group_us: 320,
            };
            let empty_http = ro3_http::HttpMetricsSnapshot::default();
            let empty = build_snapshot(tcp(), &empty_world, db(), empty_http, &empty_messages);
            assert_eq!(empty["inbound"], json!({}));
            assert_eq!(empty["outbound"], json!({}));
            assert!(!empty["inbound"].is_null());
            assert!(!empty["outbound"].is_null());
            assert_eq!(empty["world"]["walk_refused_log_only"], 0);
            assert_eq!(empty["world"]["walk_dropped_dead_or_frozen"], 0);
            assert_eq!(empty["world"]["walk_dropped_carry_predated"], 0);
            assert_eq!(empty["world"]["gate_unencrypted_connect_refused"], 0);
            assert_eq!(empty["world"]["gate_invalid_sign_refused"], 0);
            assert_eq!(empty["world"]["gate_switch_account_mismatch"], 0);
            assert_eq!(empty["world"]["gate_reconnect_rate_limited"], 0);
            assert_eq!(empty["world"]["gate_reconnect_refused"], 0);
            assert_eq!(empty["world"]["gate_ip_conn_limited"], 0);
            assert_eq!(empty["world"]["skill_cast_cooldown_refused"], 0);
            assert_eq!(empty["world"]["ride_invalid_face_refused"], 0);
            assert_eq!(empty["world"]["vehicle_out_of_range_refused"], 0);
            assert_eq!(empty["world"]["slow_tick_streak"], 0);
            assert_eq!(empty["world"]["tick_duration_ms"]["count"], 0);
            assert_eq!(
                empty["http"],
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
            assert_eq!(
                empty["anticheat"],
                json!({
                    "abnormal_movement_total": 0,
                    "action_abuse_total": 0,
                    "gate_abuse_total": 0,
                    "http_abuse_total": 0,
                    "walk_refused_total": 0,
                    "walk_refused_log_only": 0,
                })
            );
            assert_eq!(empty["alerts"]["slow_tick_streak"], 0);
            assert_eq!(empty["alerts"]["slow_tick_alert_active"], false);
            assert_eq!(empty["alerts"]["slow_tick_alerts_total"], 0);
            assert_eq!(empty["alerts"]["checkpoint_failures_present"], false);

            let world = ro3_world::WorldMetrics::default();
            world.messages.store(21, Ordering::Relaxed);
            world.refused.store(2, Ordering::Relaxed);
            world.role_selects.store(3, Ordering::Relaxed);
            world.role_creates.store(1, Ordering::Relaxed);
            world.record_walk_refusal(ro3_world::WalkRefusal::NotANumber, true);
            world.record_walk_refusal(ro3_world::WalkRefusal::UnwalkableCell, true);
            world.record_walk_refusal(ro3_world::WalkRefusal::Blocked, true);
            world.record_walk_refusal(ro3_world::WalkRefusal::DetourTooLong, true);
            world.record_walk_refusal(ro3_world::WalkRefusal::TooFast, false);
            world
                .walk_dropped_dead_or_frozen
                .store(2, Ordering::Relaxed);
            world
                .walk_dropped_carry_predated
                .store(3, Ordering::Relaxed);
            world
                .gate_unencrypted_connect_refused
                .store(1, Ordering::Relaxed);
            world.gate_invalid_sign_refused.store(2, Ordering::Relaxed);
            world
                .gate_switch_account_mismatch
                .store(3, Ordering::Relaxed);
            world
                .gate_reconnect_rate_limited
                .store(4, Ordering::Relaxed);
            // Superset of gate_reconnect_rate_limited (4 rate-limited + 2 other refusals).
            world.gate_reconnect_refused.store(6, Ordering::Relaxed);
            world.gate_ip_conn_limited.store(5, Ordering::Relaxed);
            world
                .skill_cast_cooldown_refused
                .store(7, Ordering::Relaxed);
            world.ride_invalid_face_refused.store(4, Ordering::Relaxed);
            world
                .vehicle_out_of_range_refused
                .store(9, Ordering::Relaxed);
            // Five consecutive slow ticks activate the slow-tick alert and record the histogram.
            for ms in [60, 62, 64, 66, 68] {
                assert!(world.record_tick_duration(ms, 50));
            }
            world
                .checkpoint_async_submitted
                .store(19, Ordering::Relaxed);
            world.checkpoint_async_coalesced.store(5, Ordering::Relaxed);
            world
                .checkpoint_async_completed
                .store(17, Ordering::Relaxed);
            world.checkpoint_async_failed.store(1, Ordering::Relaxed);
            world.checkpoint_in_flight.store(1, Ordering::Relaxed);

            let http = ro3_http::HttpMetricsSnapshot {
                login_rate_limited: 1,
                login_refused: 2,
                gift_rate_limited_ip: 3,
                gift_rate_limited_account: 4,
                gift_auth_refused: 5,
                gift_role_mismatch: 6,
                gift_invalid_code: 7,
                operator_denied: 8,
            };

            let messages = ro3_metrics::MessageMetrics::default();
            let measurement =
                messages.begin_inbound_at(31081, Instant::now() - Duration::from_millis(2));
            measurement.complete();
            drop(measurement);
            let failed = messages.begin_inbound(31081);
            drop(failed);
            messages.record_outbound(2, 128);
            messages.record_outbound(4, 64);

            let snapshot = build_snapshot(tcp(), &world, db(), http, &messages);

            // Existing tcp/world/database fields remain intact.
            assert_eq!(snapshot["tcp"]["connections_active"], 2);
            assert_eq!(snapshot["tcp"]["connections_total"], 7);
            assert_eq!(snapshot["tcp"]["refused"], 1);
            assert_eq!(snapshot["tcp"]["frames_in"], 11);
            assert_eq!(snapshot["tcp"]["frames_out"], 13);
            assert_eq!(snapshot["tcp"]["bytes_in"], 1024);
            assert_eq!(snapshot["tcp"]["bytes_out"], 2048);

            assert_eq!(snapshot["world"]["messages"], 21);
            assert_eq!(snapshot["world"]["refused"], 2);
            assert_eq!(snapshot["world"]["role_selects"], 3);
            assert_eq!(snapshot["world"]["role_creates"], 1);
            assert_eq!(snapshot["world"]["walk_refused"], 4);
            assert_eq!(snapshot["world"]["walk_refused_log_only"], 1);
            assert_eq!(snapshot["world"]["walk_refused_nan"], 1);
            assert_eq!(snapshot["world"]["walk_refused_unwalkable"], 1);
            assert_eq!(snapshot["world"]["walk_refused_blocked"], 1);
            assert_eq!(snapshot["world"]["walk_refused_detour_too_long"], 1);
            assert_eq!(snapshot["world"]["walk_refused_too_fast"], 1);
            assert_eq!(snapshot["world"]["walk_dropped_dead_or_frozen"], 2);
            assert_eq!(snapshot["world"]["walk_dropped_carry_predated"], 3);
            assert_eq!(snapshot["world"]["gate_unencrypted_connect_refused"], 1);
            assert_eq!(snapshot["world"]["gate_invalid_sign_refused"], 2);
            assert_eq!(snapshot["world"]["gate_switch_account_mismatch"], 3);
            assert_eq!(snapshot["world"]["gate_reconnect_rate_limited"], 4);
            assert_eq!(snapshot["world"]["gate_reconnect_refused"], 6);
            assert_eq!(snapshot["world"]["gate_ip_conn_limited"], 5);
            assert_eq!(snapshot["world"]["skill_cast_cooldown_refused"], 7);
            assert_eq!(snapshot["world"]["ride_invalid_face_refused"], 4);
            assert_eq!(snapshot["world"]["vehicle_out_of_range_refused"], 9);
            assert_eq!(snapshot["world"]["ticks_total"], 5);
            assert_eq!(snapshot["world"]["slow_ticks_total"], 5);
            assert_eq!(snapshot["world"]["max_tick_ms"], 68);
            assert_eq!(snapshot["world"]["slow_tick_streak"], 5);
            assert_eq!(snapshot["world"]["slow_tick_max_streak"], 5);
            assert_eq!(snapshot["world"]["slow_tick_alerts_total"], 1);
            assert_eq!(snapshot["world"]["checkpoint_async_submitted"], 19);
            assert_eq!(snapshot["world"]["checkpoint_async_coalesced"], 5);
            assert_eq!(snapshot["world"]["checkpoint_async_completed"], 17);
            assert_eq!(snapshot["world"]["checkpoint_async_failed"], 1);
            assert_eq!(snapshot["world"]["checkpoint_in_flight"], 1);

            assert_eq!(
                snapshot["http"],
                json!({
                    "login_rate_limited": 1,
                    "login_refused": 2,
                    "gift_rate_limited_ip": 3,
                    "gift_rate_limited_account": 4,
                    "gift_auth_refused": 5,
                    "gift_role_mismatch": 6,
                    "gift_invalid_code": 7,
                    "operator_denied": 8,
                })
            );
            // walk_refused_total = 4 + 1 = 5; abnormal_movement_total = 5 + 2 + 3 + 4 = 14.
            // action_abuse_total = 7 + 9 = 16.
            // gate_abuse_total = 1 + 2 + 3 + 6 + 5 = 17 (excludes rate_limited subset 4).
            // http_abuse_total = 1 + 2 + 3 + 4 + 5 + 6 + 7 + 8 = 36.
            assert_eq!(
                snapshot["anticheat"],
                json!({
                    "abnormal_movement_total": 14,
                    "action_abuse_total": 16,
                    "gate_abuse_total": 17,
                    "http_abuse_total": 36,
                    "walk_refused_total": 5,
                    "walk_refused_log_only": 1,
                })
            );

            let tick_hist = snapshot["world"]["tick_duration_ms"]
                .as_object()
                .expect("world.tick_duration_ms must be JSON object");
            let tick_hist_keys: BTreeSet<&str> = tick_hist.keys().map(String::as_str).collect();
            assert_eq!(
                tick_hist_keys,
                BTreeSet::from(["bounds", "buckets", "count", "max", "min", "p50", "p99", "sum"])
            );
            assert_eq!(tick_hist["count"], 5);
            assert_eq!(tick_hist["bounds"].as_array().unwrap().len(), 36);
            assert_eq!(tick_hist["buckets"].as_array().unwrap().len(), 36);
            assert_eq!(tick_hist["min"], 60.0);
            assert_eq!(tick_hist["max"], 68.0);
            assert_eq!(tick_hist["sum"], 320.0);

            assert_eq!(
                snapshot["alerts"],
                json!({
                    "slow_tick_streak": 5,
                    "slow_tick_alert_active": true,
                    "slow_tick_alerts_total": 1,
                    "checkpoint_failures_present": true,
                })
            );

            assert_eq!(snapshot["database"]["jobs_total"], 17);
            assert_eq!(snapshot["database"]["groups_total"], 5);
            assert_eq!(snapshot["database"]["group_jobs_max"], 4);
            assert_eq!(snapshot["database"]["failures_total"], 1);
            assert_eq!(snapshot["database"]["last_group_us"], 320);

            // Additive inbound/outbound objects serialize numeric IDs as string keys.
            let inbound = snapshot["inbound"]
                .as_object()
                .expect("inbound must be JSON object");
            assert_eq!(inbound.len(), 1);
            let walk = inbound
                .get("31081")
                .and_then(Value::as_object)
                .expect("inbound[\"31081\"] must exist");
            let inbound_keys: BTreeSet<&str> = walk.keys().map(String::as_str).collect();
            assert_eq!(
                inbound_keys,
                BTreeSet::from(["completed", "count", "failed", "handlingMs"])
            );
            assert_eq!(walk["count"], 2);
            assert_eq!(walk["completed"], 1);
            assert_eq!(walk["failed"], 1);

            let hist = walk["handlingMs"]
                .as_object()
                .expect("handlingMs must be JSON object");
            let hist_keys: BTreeSet<&str> = hist.keys().map(String::as_str).collect();
            assert_eq!(
                hist_keys,
                BTreeSet::from(["bounds", "buckets", "count", "max", "min", "p50", "p99", "sum"])
            );
            assert_eq!(hist["count"], 2);
            assert_eq!(hist["bounds"].as_array().unwrap().len(), 36);
            assert_eq!(hist["buckets"].as_array().unwrap().len(), 36);
            assert!(hist["sum"].as_f64().unwrap() >= 0.0);
            assert!(hist["max"].as_f64().unwrap() >= hist["min"].as_f64().unwrap());

            let outbound = snapshot["outbound"]
                .as_object()
                .expect("outbound must be JSON object");
            assert_eq!(outbound.len(), 2);
            let frame2 = outbound
                .get("2")
                .and_then(Value::as_object)
                .expect("outbound[\"2\"] must exist");
            let outbound_keys: BTreeSet<&str> = frame2.keys().map(String::as_str).collect();
            assert_eq!(outbound_keys, BTreeSet::from(["bytes", "count"]));
            assert_eq!(frame2["count"], 1);
            assert_eq!(frame2["bytes"], 128);
            assert_eq!(outbound["4"]["count"], 1);
            assert_eq!(outbound["4"]["bytes"], 64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_timeout_is_explicit_and_bounded() {
        let mut config = Config::default();
        assert_eq!(config.server.drain_timeout_seconds, 120);
        validate_config(&config).unwrap();
        config.server.drain_timeout_seconds = 0;
        assert!(validate_config(&config).is_err());
        config.server.drain_timeout_seconds = 3601;
        assert!(validate_config(&config).is_err());
        config.server.drain_timeout_seconds = 3600;
        validate_config(&config).unwrap();
    }

    #[test]
    fn world_tick_is_nonzero_and_bounded_before_world_start() {
        let mut config = Config::default();
        validate_config(&config).unwrap();
        config.world.tick_ms = 0;
        assert!(validate_config(&config).is_err());
        config.world.tick_ms = 1;
        validate_config(&config).unwrap();
        config.world.tick_ms = 1000;
        validate_config(&config).unwrap();
        config.world.tick_ms = 1001;
        assert!(validate_config(&config).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn config_loader_rejects_symlinks_and_oversize_files() {
        let root = std::env::temp_dir().join(format!(
            "ro3-server-config-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let target = root.join("real.toml");
        std::fs::write(&target, "[server]\ndrain_timeout_seconds = 2\n").unwrap();
        let link = root.join("prontera.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(load_config(&link).is_err());
        std::fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .unwrap()
            .set_len(ro3_data::MAX_DATA_FILE_BYTES + 1)
            .unwrap();
        assert!(load_config(&target).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn drain_timeout_loads_from_toml() {
        let config: Config = toml::from_str("[server]\ndrain_timeout_seconds = 2").unwrap();
        assert_eq!(config.server.drain_timeout_seconds, 2);
        validate_config(&config).unwrap();
    }

    #[test]
    fn ports_must_be_nonzero_and_pairwise_distinct() {
        let mut config = Config::default();
        config.server.http_port = 0;
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("server.http_port"));

        let mut config = Config::default();
        config.server.micro_port = 0;
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("server.micro_port"));

        let mut config = Config::default();
        config.server.game_port = 0;
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("server.game_port"));

        let mut config = Config::default();
        config.server.micro_port = config.server.http_port;
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("distinct"));

        let mut config = Config::default();
        config.server.game_port = config.server.http_port;
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("distinct"));

        let mut config = Config::default();
        config.server.game_port = config.server.micro_port;
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("distinct"));
    }

    #[test]
    fn public_host_and_data_dir_must_not_be_blank() {
        let mut config = Config::default();
        config.server.public_host = "   \t ".into();
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("server.public_host"));

        let mut config = Config::default();
        config.server.data_dir = PathBuf::new();
        assert!(validate_config(&config)
            .unwrap_err()
            .to_string()
            .contains("server.data_dir"));
    }

    #[test]
    fn position_save_and_reconnect_grace_are_bounded() {
        let mut config = Config::default();
        config.world.position_save_seconds = 0;
        assert!(validate_config(&config).is_err());
        config.world.position_save_seconds = 1;
        validate_config(&config).unwrap();
        config.world.position_save_seconds = 3600;
        validate_config(&config).unwrap();
        config.world.position_save_seconds = 3601;
        assert!(validate_config(&config).is_err());

        let mut config = Config::default();
        // Zero explicitly disables same-role reconnect grace.
        config.world.reconnect_grace_seconds = 0;
        validate_config(&config).unwrap();
        config.world.reconnect_grace_seconds = 3600;
        validate_config(&config).unwrap();
        config.world.reconnect_grace_seconds = 3601;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn account_limits_are_bounded() {
        let mut config = Config::default();
        config.accounts.max_roles = 0;
        assert!(validate_config(&config).is_err());
        config.accounts.max_roles = 1;
        validate_config(&config).unwrap();
        config.accounts.max_roles = 100;
        validate_config(&config).unwrap();
        config.accounts.max_roles = 101;
        assert!(validate_config(&config).is_err());

        let mut config = Config::default();
        config.accounts.login_attempts_per_minute = 0;
        assert!(validate_config(&config).is_err());
        config.accounts.login_attempts_per_minute = 1;
        validate_config(&config).unwrap();
        config.accounts.login_attempts_per_minute = 10_000;
        validate_config(&config).unwrap();
        config.accounts.login_attempts_per_minute = 10_001;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn utc_offset_is_bounded_to_plus_minus_14_hours() {
        let mut config = Config::default();
        config.cluster.utc_offset_seconds = -14 * 3600;
        validate_config(&config).unwrap();
        config.cluster.utc_offset_seconds = 14 * 3600;
        validate_config(&config).unwrap();
        config.cluster.utc_offset_seconds = -14 * 3600 - 1;
        assert!(validate_config(&config).is_err());
        config.cluster.utc_offset_seconds = 14 * 3600 + 1;
        assert!(validate_config(&config).is_err());
    }

    #[test]
    fn unrecognized_mode_options_warn_instead_of_failing() {
        let config = Config::default();
        assert!(config_warnings(&config).is_empty());

        let mut config = Config::default();
        config.world.walk_check = "log".into();
        config.world.guild_founding = "Responders".into();
        assert!(config_warnings(&config).is_empty());
        validate_config(&config).unwrap();

        let mut config = Config::default();
        config.world.walk_check = "off".into();
        config.world.guild_founding = "INSTANT".into();
        assert!(config_warnings(&config).is_empty());
        validate_config(&config).unwrap();

        let mut config = Config::default();
        config.world.walk_check = "ENFORCE".into();
        config.world.guild_founding = "unknown".into();
        let warnings = config_warnings(&config);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("world.walk_check"));
        assert!(warnings[0].contains("\"log\""));
        assert!(warnings[1].contains("world.guild_founding"));
        assert!(warnings[1].contains("\"instant\""));
        validate_config(&config).unwrap();
    }

    #[test]
    fn example_config_passes_validation_without_warnings() {
        let text = include_str!("../../../prontera.example.toml");
        let config: Config = toml::from_str(text).unwrap();
        assert!(config_warnings(&config).is_empty());
        validate_config(&config).unwrap();
    }
}
