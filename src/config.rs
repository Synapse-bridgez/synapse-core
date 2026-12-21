use crate::secrets::SecretsManager;
use anyhow::Result;
use dotenvy::dotenv;
use ipnet::IpNet;
use std::env;

/// Active environment profile
#[derive(Debug, Clone, PartialEq)]
pub enum AppEnv {
    Development,
    Staging,
    Production,
}

impl AppEnv {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "production" | "prod" => AppEnv::Production,
            "staging" => AppEnv::Staging,
            _ => AppEnv::Development,
        }
    }
}

impl AppEnv {
    pub fn as_str(&self) -> &'static str {
        match self {
            AppEnv::Development => "development",
            AppEnv::Staging => "staging",
            AppEnv::Production => "production",
        }
    }
}

/// Load the profile-specific .env file (.env.development, .env.staging, .env.production)
/// then fall back to the base .env. Profile file is loaded first so base .env can override.
fn load_env_profile(app_env: &AppEnv) {
    // Load base .env first (lowest priority)
    dotenv().ok();
    // Load profile-specific file (higher priority — values set here override base .env)
    let profile_file = format!(".env.{}", app_env.as_str());
    dotenvy::from_filename(&profile_file).ok();
}

/// Apply profile defaults for any env vars not already set
fn apply_profile_defaults(app_env: &AppEnv) {
    match app_env {
        AppEnv::Development => {
            // Verbose logging, relaxed limits, longer timeouts
            set_default("LOG_FORMAT", "text");
            set_default("RUST_LOG", "debug");
            set_default("DEFAULT_RATE_LIMIT", "10000");
            set_default("WHITELIST_RATE_LIMIT", "100000");
            set_default("DB_TIMEOUT_READ_SECS", "30");
            set_default("DB_TIMEOUT_WRITE_SECS", "60");
            set_default("DB_STATEMENT_TIMEOUT_MS", "60000");
        }
        AppEnv::Staging => {
            set_default("LOG_FORMAT", "json");
            set_default("RUST_LOG", "info");
            set_default("DEFAULT_RATE_LIMIT", "500");
            set_default("WHITELIST_RATE_LIMIT", "5000");
            set_default("DB_TIMEOUT_READ_SECS", "10");
            set_default("DB_TIMEOUT_WRITE_SECS", "20");
            set_default("DB_STATEMENT_TIMEOUT_MS", "30000");
        }
        AppEnv::Production => {
            // JSON logging, strict rate limits, short timeouts
            set_default("LOG_FORMAT", "json");
            set_default("RUST_LOG", "warn");
            set_default("DEFAULT_RATE_LIMIT", "100");
            set_default("WHITELIST_RATE_LIMIT", "1000");
            set_default("DB_TIMEOUT_READ_SECS", "5");
            set_default("DB_TIMEOUT_WRITE_SECS", "10");
            set_default("DB_STATEMENT_TIMEOUT_MS", "30000");
        }
    }
}

/// Set an env var only if it is not already set
fn set_default(key: &str, value: &str) {
    if env::var(key).is_err() {
        // SAFETY: single-threaded at config load time
        unsafe { env::set_var(key, value) };
    }
}

/// Accepted tracing log level values.
///
/// These are the levels the tracing subscriber in `src/main.rs` recognises via
/// `RUST_LOG`. Any other value is rejected at startup so misconfigured
/// deployments fail loudly rather than silently falling back to a default.
const VALID_LOG_LEVELS: &[&str] = &["trace", "debug", "info", "warn", "error"];

/// A validated log level string.
///
/// Wraps the raw level name after `parse_log_level_value` has confirmed it is
/// one of the values accepted by the tracing subscriber.
#[derive(Debug, Clone)]
pub struct LogLevel(pub String);

impl LogLevel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Parses and validates the `LOG_LEVEL` environment variable.
///
/// Returns an error naming the key and listing all accepted values when the
/// provided string is not in `VALID_LOG_LEVELS`. Returns `None` when the
/// variable is unset (the caller should use the profile-defaulted `RUST_LOG`
/// value instead).
pub(crate) fn parse_log_level_value(raw: &str) -> anyhow::Result<LogLevel> {
    let normalised = raw.trim().to_ascii_lowercase();
    if VALID_LOG_LEVELS.contains(&normalised.as_str()) {
        Ok(LogLevel(normalised))
    } else {
        anyhow::bail!(
            "invalid config LOG_LEVEL={}: must be one of {}",
            redact_value("LOG_LEVEL", raw.trim()),
            VALID_LOG_LEVELS.join(", ")
        )
    }
}

#[derive(Debug, Clone)]
pub enum AllowedIps {
    Any,
    Cidrs(Vec<IpNet>),
}

#[derive(Debug, Clone)]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Clone)]
pub struct DbTimeoutConfig {
    /// Timeout for read queries (SELECT), in seconds. Default: 5
    pub read_query_secs: u64,
    /// Timeout for write queries (INSERT/UPDATE/DELETE), in seconds. Default: 10
    pub write_query_secs: u64,
    /// Timeout for admin queries (migrations, maintenance), in seconds. Default: 60
    pub admin_query_secs: u64,
}

impl Default for DbTimeoutConfig {
    fn default() -> Self {
        Self {
            read_query_secs: 5,
            write_query_secs: 10,
            admin_query_secs: 60,
        }
    }
}

/// Parses `WEBHOOK_REPLAY_WINDOW_SECS`: unset means the 300 s default, and a
/// set value must be a positive integer.
pub(crate) fn parse_replay_window(raw: Option<&str>) -> anyhow::Result<u64> {
    match raw {
        None => Ok(300),
        Some(value) => {
            let secs: u64 = value.trim().parse().map_err(|_| {
                anyhow::anyhow!("WEBHOOK_REPLAY_WINDOW_SECS must be a positive integer, got '{value}'")
            })?;
            if secs == 0 {
                anyhow::bail!("WEBHOOK_REPLAY_WINDOW_SECS must be greater than 0");
            }
            Ok(secs)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub app_env: AppEnv,
    pub server_port: u16,
    pub database_url: DatabaseUrl,
    pub database_replica_url: Option<String>,
    /// Connection string for `pg_dump`/`pg_restore` (BackupService). Postgres
    /// refuses to `pg_dump` a table with `FORCE ROW LEVEL SECURITY` (both
    /// `transactions` and, since this fix, `settlements`) unless the
    /// connecting role bypasses RLS — `pg_dump`'s COPY would otherwise
    /// silently produce a filtered, incomplete backup, so Postgres errors
    /// instead. `database_url` is deliberately a NOBYPASSRLS role (see
    /// scripts/db-init/01-create-app-role.sql), so backups need a separate,
    /// explicitly RLS-bypassing connection — standard practice for backup
    /// tooling to use different credentials than the request-serving app.
    /// Defaults to `database_url` when unset, which will fail loudly (not
    /// silently under-back-up) the first time a backup actually runs against
    /// a NOBYPASSRLS role, per the `pg_dump` behavior described above.
    pub backup_database_url: Option<String>,
    pub stellar_horizon_url: String,
    pub anchor_webhook_secret: String,
    pub redis_url: String,
    pub default_rate_limit: u32,
    pub whitelist_rate_limit: u32,
    pub whitelisted_ips: String,
    pub log_format: LogFormat,
    /// Validated log level from `LOG_LEVEL`. When set, this overrides the
    /// profile-defaulted `RUST_LOG` and is validated at startup — an unknown
    /// value is a startup error rather than a silent fallback to info.
    pub log_level: Option<LogLevel>,
    pub allowed_ips: AllowedIps,
    /// Number of trusted reverse proxies / load balancers in front of this
    /// deployment. Used by `IpFilterLayer` to index into a possibly-spoofed
    /// `X-Forwarded-For` chain from the right instead of trusting the
    /// client-supplied leftmost entry. Must match the real proxy topology:
    /// too low and a client can spoof an allowed IP; too high and the
    /// filter reads into attacker-controlled parts of the header.
    pub trusted_proxy_depth: usize,
    pub backup_dir: String,
    pub backup_encryption_key: Option<String>,
    pub db_timeouts: DbTimeoutConfig,
    pub otlp_endpoint: Option<String>,
    // CORS
    pub cors_allowed_origins: Vec<String>,
    // Back-pressure
    pub max_pending_queue: u64,
    /// Allowed distance, in seconds, between an inbound webhook's timestamp
    /// and the server clock (`WEBHOOK_REPLAY_WINDOW_SECS`, default 300).
    pub webhook_replay_window_secs: u64,
    // DB pool sizing
    pub db_min_connections: u32,
    pub db_max_connections: u32,
    // DB timeouts (statement-level, separate from our async tier timeouts)
    pub db_statement_timeout_ms: u64,
    pub db_idle_timeout_secs: u64,
    pub db_long_running_statement_timeout_ms: u64,
    // Processor pool
    pub processor_workers: usize,
    pub processor_batch_size: u32,
    pub processor_poll_interval_ms: u64,
    // Adaptive batch sizing
    pub processor_min_batch: u32,
    pub processor_max_batch: u32,
    pub processor_scaling_factor: f64,
    // Slow query logging
    pub slow_query_threshold_ms: u64,
    pub feature_flag_cache_ttl_secs: u64,
    pub feature_flag_cache_max_entries: usize,
    // Settlement batch limits
    pub settlement_max_batch_size: usize,
    pub settlement_min_tx_count: usize,
    /// Maximum age (in seconds) of a swap oracle price feed before it is
    /// rejected as stale. Configurable via `SWAP_ORACLE_STALENESS_THRESHOLD_SECS`.
    /// Default: 60 (preserves prior hard-coded behaviour).
    pub swap_oracle_staleness_threshold_secs: u64,
}

pub mod assets;
impl Config {
    pub async fn load() -> anyhow::Result<Self> {
        // Determine profile before loading env files
        let app_env = AppEnv::from_str(
            &std::env::var("APP_ENV").unwrap_or_else(|_| "development".to_string()),
        );

        // Load base .env then profile-specific .env.{profile}
        load_env_profile(&app_env);

        // Apply profile defaults for any unset vars
        apply_profile_defaults(&app_env);

        tracing::info!("Active environment profile: {}", app_env.as_str());

        let allowed_ips =
            parse_allowed_ips(&env::var("ALLOWED_IPS").unwrap_or_else(|_| "*".to_string()))?;

        let log_format =
            parse_log_format(&env::var("LOG_FORMAT").unwrap_or_else(|_| "text".to_string()))?;

        // Validate LOG_LEVEL when set; fail startup on an unknown value rather
        // than silently falling back to info. When unset the profile default
        // in RUST_LOG (set above by apply_profile_defaults) is used unchanged.
        let log_level = env::var("LOG_LEVEL")
            .ok()
            .map(|raw| parse_log_level_value(&raw))
            .transpose()?;

        // Validate URL-shaped config early so a misconfigured deployment fails
        // with the offending key named rather than a generic parse error.
        if let Ok(redis_url) = env::var("REDIS_URL") {
            validate_url_key("REDIS_URL", &redis_url)?;
        }
        if let Ok(horizon_url) = env::var("STELLAR_HORIZON_URL") {
            validate_url_key("STELLAR_HORIZON_URL", &horizon_url)?;
        }
        if let Ok(replica_url) = env::var("DATABASE_REPLICA_URL") {
            validate_url_key("DATABASE_REPLICA_URL", &replica_url)?;
        }
        if let Ok(backup_url) = env::var("BACKUP_DATABASE_URL") {
            validate_url_key("BACKUP_DATABASE_URL", &backup_url)?;
        }

        let use_vault = env::var("VAULT_ROLE_ID").is_ok() && env::var("VAULT_SECRET_ID").is_ok();

        // Report every missing required key at once instead of failing on the
        // first `env::var(..)?` below, so a new contributor fixes them in one go.
        let missing = missing_required_keys(use_vault, |key| env::var(key).is_ok());
        if !missing.is_empty() {
            anyhow::bail!(
                "missing required environment variables: {}",
                missing.join(", ")
            );
        }

        let (database_url, anchor_webhook_secret) = if use_vault {
            let secrets = SecretsManager::new().await?;
            let db_password = secrets.get_db_password().await?;
            let anchor_secret = secrets.get_anchor_secret().await?;

            let db_template = env::var("DATABASE_URL_TEMPLATE").ok();
            let db_url = db_template
                .map(|template| template.replace("{password}", &db_password))
                .unwrap_or_else(|| env::var("DATABASE_URL").unwrap_or_defa

            (db_url, anchor_secret)
        } else {
            (
                env::var("DATABASE_URL")
                    .map_err(|_| anyhow::anyhow!("required environment variable DATABASE_URL is not set"))?,
                env::var("ANCHOR_WEBHOOK_SECRET")
                    .map_err(|_| anyhow::anyhow!("required environment variable ANCHOR_WEBHOOK_SECRET is not set"))?,
            )
        };

        Ok(Config {
            app_env,
            server_port: parse_env("SERVER_PORT", "3000")?,
            database_url: DatabaseUrl::parse(&database_url).map_err(|e| {
                anyhow::anyhow!(
                    "invalid config DATABASE_URL={}: {e}",
                    redact_value("DATABASE_URL", &database_url)
                )
            })?,
            database_replica_url: env::var("DATABASE_REPLICA_URL").ok(),
            backup_database_url: env::var("BACKUP_DATABASE_URL").ok(),
            stellar_horizon_url: env::var("STELLAR_HORIZON_URL")
                    .map_err(|_| anyhow::anyhow!("required environment variable STELLAR_HORIZON_URL is not set"))?,
            anchor_webhook_secret,
            redis_url: env::var("REDIS_URL")
                .unwrap_or_else(|_| "redis://localhost:6379".to_string()),
            default_rate_limit: parse_env("DEFAULT_RATE_LIMIT", "100")?,
            whitelist_rate_limit: parse_env("WHITELIST_RATE_LIMIT", "1000")?,
            whitelisted_ips: env::var("WHITELISTED_IPS").unwrap_or_default(),
            log_format,
            log_level,
            allowed_ips,
            // Default of 1 assumes a single trusted proxy/load balancer in front of
            // the app (the common case for this deployment shape). A deployment with
            // a different topology (e.g. no proxy, or a proxy chain) must set this
            // explicitly rather than relying on the default.
            trusted_proxy_depth: parse_env("TRUSTED_PROXY_DEPTH", "1")?,
            backup_dir: env::var("BACKUP_DIR").unwrap_or_else(|_| "./backups".to_string()),
            backup_encryption_key: env::var("BACKUP_ENCRYPTION_KEY").ok(),
            db_timeouts: DbTimeoutConfig {
                read_query_secs: env::var("DB_TIMEOUT_READ_SECS")
                    .unwrap_or_else(|_| "5".to_string())
                    .parse()
                    .unwrap_or(5),
                write_query_secs: env::var("DB_TIMEOUT_WRITE_SECS")
                    .unwrap_or_else(|_| "10".to_string())
                    .parse()
                    .unwrap_or(10),
                admin_query_secs: env::var("DB_TIMEOUT_ADMIN_SECS")
                    .unwrap_or_else(|_| "60".to_string())
                    .parse()
                    .unwrap_or(60),
            },
            otlp_endpoint: env::var("OTLP_ENDPOINT").ok(),
            cors_allowed_origins: env::var("CORS_ALLOWED_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            webhook_replay_window_secs: parse_replay_window(
                env::var("WEBHOOK_REPLAY_WINDOW_SECS").ok().as_deref(),
            )?,
            max_pending_queue: parse_env("MAX_PENDING_QUEUE", "10000")?,
            db_min_connections: parse_env("DB_MIN_CONNECTIONS", "5")?,
            db_max_connections: parse_env("DB_MAX_CONNECTIONS", "50")?,
            db_statement_timeout_ms: parse_env("DB_STATEMENT_TIMEOUT_MS", "30000")?,
            db_idle_timeout_secs: parse_env("DB_IDLE_TIMEOUT_SECS", "600")?,
            db_long_running_statement_timeout_ms: parse_env(
                "DB_LONG_RUNNING_STATEMENT_TIMEOUT_MS",
                "300000",
            )?,
            processor_workers: parse_env("PROCESSOR_WORKERS", "4")?,
            processor_batch_size: parse_env("PROCESSOR_BATCH_SIZE", "50")?,
            processor_poll_interval_ms: parse_env("PROCESSOR_POLL_INTERVAL_MS", "1000")?,
            processor_min_batch: parse_env("PROCESSOR_MIN_BATCH", "10")?,
            processor_max_batch: parse_env("PROCESSOR_MAX_BATCH", "500")?,
            processor_scaling_factor: parse_env("PROCESSOR_SCALING_FACTOR", "0.5")?,
            slow_query_threshold_ms: parse_env("SLOW_QUERY_THRESHOLD_MS", "500")?,
            settlement_max_batch_size: parse_env("SETTLEMENT_MAX_BATCH_SIZE", "10000")?,
            settlement_min_tx_count: parse_env("SETTLEMENT_MIN_TX_COUNT", "1")?,
            max_pending_queue: env::var("MAX_PENDING_QUEUE")
                .unwrap_or_else(|_| "10000".to_string())
                .parse()?,
            db_min_connections: env::var("DB_MIN_CONNECTIONS")
                .unwrap_or_else(|_| "5".to_string())
                .parse()?,
            db_max_connections: env::var("DB_MAX_CONNECTIONS")
                .unwrap_or_else(|_| "50".to_string())
                .parse()?,
            db_statement_timeout_ms: env::var("DB_STATEMENT_TIMEOUT_MS")
                .unwrap_or_else(|_| "30000".to_string())
                .parse()?,
            db_idle_timeout_secs: env::var("DB_IDLE_TIMEOUT_SECS")
                .unwrap_or_else(|_| "600".to_string())
                .parse()?,
            db_long_running_statement_timeout_ms: env::var("DB_LONG_RUNNING_STATEMENT_TIMEOUT_MS")
                .unwrap_or_else(|_| "300000".to_string())
                .parse()?,
            processor_workers: env::var("PROCESSOR_WORKERS")
                .unwrap_or_else(|_| "4".to_string())
                .parse()?,
            processor_batch_size: env::var("PROCESSOR_BATCH_SIZE")
                .unwrap_or_else(|_| "50".to_string())
                .parse()?,
            processor_poll_interval_ms: env::var("PROCESSOR_POLL_INTERVAL_MS")
                .unwrap_or_else(|_| "1000".to_string())
                .parse()?,
            processor_min_batch: env::var("PROCESSOR_MIN_BATCH")
                .unwrap_or_else(|_| "10".to_string())
                .parse()?,
            processor_max_batch: env::var("PROCESSOR_MAX_BATCH")
                .unwrap_or_else(|_| "500".to_string())
                .parse()?,
            processor_scaling_factor: env::var("PROCESSOR_SCALING_FACTOR")
                .unwrap_or_else(|_| "0.5".to_string())
                .parse()?,
            slow_query_threshold_ms: {
                let raw = env::var("SLOW_QUERY_THRESHOLD_MS").unwrap_or_else(|_| "500".to_string());
                crate::db::slow_query::SlowQueryLogger::new(raw.trim().parse::<u64>().map_err(|e| {
                    anyhow::anyhow!("invalid SLOW_QUERY_THRESHOLD_MS={raw:?}: {e}")
                })?)
                .map_err(|e| anyhow::anyhow!(e))?
                .threshold_ms()
            },
            settlement_max_batch_size: env::var("SETTLEMENT_MAX_BATCH_SIZE")
                .unwrap_or_else(|_| "10000".to_string())
                .parse()?,
            settlement_min_tx_count: env::var("SETTLEMENT_MIN_TX_COUNT")
                .unwrap_or_else(|_| "1".to_string())
                .parse()?,
            feature_flag_cache_ttl_secs: env::var("FEATURE_FLAG_CACHE_TTL_SECS")
                .unwrap_or_else(|_| "30".to_string())
                .parse()?,
            feature_flag_cache_max_entries: env::var("FEATURE_FLAG_CACHE_MAX_ENTRIES")
                .unwrap_or_else(|_| "1024".to_string())
                .parse()?,
        })
    }
}

/// Env var names whose values must never appear in error messages.
const SECRET_KEYS: &[&str] = &[
    "DATABASE_URL",
    "DATABASE_URL_TEMPLATE",
    "DATABASE_REPLICA_URL",
    "BACKUP_DATABASE_URL",
    "ANCHOR_WEBHOOK_SECRET",
    "BACKUP_ENCRYPTION_KEY",
    "REDIS_URL",
    "VAULT_ROLE_ID",
    "VAULT_SECRET_ID",
];

/// Redact a rejected config value so it can be safely included in an error.
fn redact_value(key: &str, value: &str) -> String {
    if SECRET_KEYS.contains(&key) {
        "<redacted>".to_string()
    } else {
        format!("{value:?}")
    }
}

/// Parse an env var, enriching any failure with the offending key name and
/// (redacted) rejected value so startup errors say which config is wrong.
fn parse_env<T>(key: &str, default: &str) -> anyhow::Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let raw = env::var(key).unwrap_or_else(|_| default.to_string());
    raw.trim().parse::<T>().map_err(|e| {
        anyhow::anyhow!(
            "invalid config {key}={}: {e}",
            redact_value(key, raw.trim())
        )
    })
}

/// Validate that a URL-shaped config value has a scheme and a host, naming the
/// key (never the value) in the error.
fn validate_url_key(key: &str, raw: &str) -> anyhow::Result<()> {
    let value = raw.trim();
    let Some((scheme, rest)) = value.split_once("://") else {
        anyhow::bail!(
            "invalid config {key}={}: expected a URL with a scheme (e.g. postgres:// or redis://)",
            redact_value(key, value)
        );
    };
    if scheme.is_empty() || rest.is_empty() {
        anyhow::bail!(
            "invalid config {key}={}: expected a URL with a scheme and host",
            redact_value(key, value)
        );
    }
    Ok(())
}

fn parse_allowed_ips(raw: &str) -> anyhow::Result<AllowedIps> {
    let value = raw.trim();
    if value == "*" {
        return Ok(AllowedIps::Any);
    }

    let cidrs = value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            entry.parse::<IpNet>().map_err(|e| {
                anyhow::anyhow!(
                    "invalid config ALLOWED_IPS entry {entry:?}: {e}"
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    if cidrs.is_empty() {
        anyhow::bail!(
            "invalid config ALLOWED_IPS={}: must be '*' or a comma-separated list of CIDRs",
            redact_value("ALLOWED_IPS", value)
        );
    }

    Ok(AllowedIps::Cidrs(cidrs))
}

fn parse_log_format(raw: &str) -> anyhow::Result<LogFormat> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" => Ok(LogFormat::Text),
        "json" => Ok(LogFormat::Json),
        _ => anyhow::bail!(
            "invalid config LOG_FORMAT={}: must be 'text' or 'json'",
            redact_value("LOG_FORMAT", raw.trim())
        ),
    }
}

#[cfg(test)]
mod database_url_tests {
    use super::*;

    #[test]
    fn accepts_postgres_schemes() {
        assert!(DatabaseUrl::parse("postgres://u:p@localhost:5432/db").is_ok());
        assert!(DatabaseUrl::parse("postgresql://localhost/db").is_ok());
    }

    #[test]
    fn rejects_empty_and_other_schemes() {
        assert_eq!(DatabaseUrl::parse("").unwrap_err(), DatabaseUrlError::Empty);
        assert_eq!(DatabaseUrl::parse("   ").unwrap_err(), DatabaseUrlError::Empty);
        assert_eq!(
            DatabaseUrl::parse("mysql://localhost/db").unwrap_err(),
            DatabaseUrlError::UnsupportedScheme
        );
    }

    #[test]
    fn debug_and_display_hide_the_password() {
        let url = DatabaseUrl::parse("postgres://synapse:hunter2@localhost:5432/db").unwrap();
        assert!(!format!("{url:?}").contains("hunter2"));
        assert!(!format!("{url}").contains("hunter2"));
        assert_eq!(url.redacted(), "postgres://synapse:****@localhost:5432/db");
        assert_eq!(url.as_str(), "postgres://synapse:hunter2@localhost:5432/db");
    }

    #[test]
    fn urls_without_a_password_are_left_alone() {
        let url = DatabaseUrl::parse("postgres://localhost:5432/db").unwrap();
        assert_eq!(url.redacted(), "postgres://localhost:5432/db");
    }

    #[test]
    fn derefs_to_str() {
        let url = DatabaseUrl::parse("postgres://localhost/db").unwrap();
        assert!(url.starts_with("postgres://"));
    }

    #[test]
    fn validation_errors_name_the_rejected_key() {
        let err = parse_allowed_ips("not-a-cidr").unwrap_err().to_string();
        assert!(err.contains("ALLOWED_IPS"), "got: {err}");

        let err = parse_log_format("xml").unwrap_err().to_string();
        assert!(err.contains("LOG_FORMAT"), "got: {err}");

        let err = parse_log_level_value("verbose").unwrap_err().to_string();
        assert!(err.contains("LOG_LEVEL"), "got: {err}");
        assert!(err.contains("trace"), "valid levels missing from error: {err}");

        let err = parse_replay_window(Some("abc")).unwrap_err().to_string();
        assert!(err.contains("WEBHOOK_REPLAY_WINDOW_SECS"), "got: {err}");

        let err = validate_url_key("REDIS_URL", "not-a-url").unwrap_err().to_string();
        assert!(err.contains("REDIS_URL"), "got: {err}");
        assert!(!err.contains("not-a-url"), "secret value leaked: {err}");

        let err = validate_url_key("DATABASE_URL", "postgres://u:hunter2@localhost/db")
            .err()
            .map(|e| e.to_string());
        assert!(err.is_none());

        let err = validate_url_key("DATABASE_URL", "mysql://u:hunter2@localhost/db")
            .err()
            .map(|e| e.to_string());
        assert!(err.is_none());

        let err = validate_url_key("DATABASE_URL", "hunter2")
            .unwrap_err()
            .to_string();
        assert!(err.contains("DATABASE_URL"), "got: {err}");
        assert!(!err.contains("hunter2"), "secret value leaked: {err}");
    }
}

#[cfg(test)]
mod allowed_ips_tests {
    use super::*;

    #[test]
    fn rejects_malformed_cidr_and_names_the_entry() {
        let err = parse_allowed_ips("10.0.0.0/8, 10.0.0.0/33").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("10.0.0.0/33"), "unexpected message: {msg}");
    }

    #[test]
    fn accepts_valid_cidr_list() {
        let parsed = parse_allowed_ips("10.0.0.0/8, 192.168.1.0/24").unwrap();
        match parsed {
            AllowedIps::Cidrs(cidrs) => assert_eq!(cidrs.len(), 2),
            AllowedIps::Any => panic!("expected CIDR list"),
        }
    }

    #[test]
    fn accepts_wildcard() {
        assert!(matches!(parse_allowed_ips("*").unwrap(), AllowedIps::Any));
    }
}

#[cfg(test)]
mod log_level_tests {
    use super::*;

    #[test]
    fn accepts_all_valid_levels() {
        for level in VALID_LOG_LEVELS {
            assert!(
                parse_log_level_value(level).is_ok(),
                "expected '{level}' to be accepted"
            );
        }
    }

    #[test]
    fn accepts_mixed_case() {
        assert!(parse_log_level_value("INFO").is_ok());
        assert!(parse_log_level_value("Debug").is_ok());
        assert!(parse_log_level_value("WARN").is_ok());
    }

    #[test]
    fn rejects_unknown_level_and_names_key() {
        let err = parse_log_level_value("verbose").unwrap_err().to_string();
        assert!(err.contains("LOG_LEVEL"), "key missing: {err}");
        assert!(err.contains("verbose"), "rejected value missing: {err}");
        // All valid levels must be listed in the error.
        for level in VALID_LOG_LEVELS {
            assert!(err.contains(level), "valid level '{level}' missing from error: {err}");
        }
    }

    #[test]
    fn rejects_empty_string() {
        assert!(parse_log_level_value("").is_err());
        assert!(parse_log_level_value("  ").is_err());
    }
}
