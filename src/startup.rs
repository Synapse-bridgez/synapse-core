use crate::config::Config;
use anyhow::{Context, Result};
use sqlx::PgPool;
use std::time::Duration;

pub struct ValidationReport {
    pub environment: bool,
    pub database: bool,
    pub redis: bool,
    pub horizon: bool,
    pub errors: Vec<String>,
}

impl ValidationReport {
    pub fn is_valid(&self) -> bool {
        self.environment && self.database && self.redis && self.horizon
    }

    pub fn print(&self) {
        println!("\n=== Startup Validation Report ===");
        println!("Environment Variables: {}", status(self.environment));
        println!("Database Connectivity: {}", status(self.database));
        println!("Redis Connectivity:    {}", status(self.redis));
        println!("Horizon Connectivity:  {}", status(self.horizon));

        if !self.errors.is_empty() {
            println!("\nErrors:");
            for error in &self.errors {
                println!("  ❌ {error}");
            }
        }

        println!(
            "\nOverall Status: {}",
            if self.is_valid() {
                "✅ PASS"
            } else {
                "❌ FAIL"
            }
        );
        println!("=================================\n");
    }
}

fn status(ok: bool) -> &'static str {
    if ok {
        "✅ OK"
    } else {
        "❌ FAIL"
    }
}

pub async fn validate_environment(config: &Config, pool: &PgPool) -> Result<ValidationReport> {
    let mut report = ValidationReport {
        environment: true,
        database: true,
        redis: true,
        horizon: true,
        errors: Vec::new(),
    };

    // Validate environment variables
    if let Err(e) = validate_env_vars(config) {
        report.environment = false;
        tracing::error!(error = %e, "startup configuration validation failed");
        report.errors.push(format!("Environment: {e}"));
    }

    // Validate database
    if let Err(e) = validate_database(pool).await {
        report.database = false;
        report.errors.push(format!("Database: {e}"));
    }

    // Validate Redis
    if let Err(e) = validate_redis(&config.redis_url).await {
        report.redis = false;
        report.errors.push(format!("Redis: {e}"));
    }

    // Validate Horizon
    if let Err(e) = validate_horizon(&config.stellar_horizon_url).await {
        report.horizon = false;
        report.errors.push(format!("Horizon: {e}"));
    }

    Ok(report)
}

fn validate_env_vars(config: &Config) -> Result<()> {
    // Collect every problem, then fail once, so all of them can be fixed in a
    // single pass instead of one restart per key.
    let mut problems: Vec<String> = Vec::new();

    if config.database_url.as_str().is_empty() {
        problems.push("DATABASE_URL is empty".to_string());
    }
    if config.stellar_horizon_url.is_empty() {
        problems.push("STELLAR_HORIZON_URL is empty".to_string());
    } else if let Err(e) = url::Url::parse(&config.stellar_horizon_url) {
        problems.push(format!(
            "STELLAR_HORIZON_URL is not a valid URL (expected e.g. https://horizon-testnet.stellar.org): {e}"
        ));
    }
    if config.redis_url.is_empty() {
        problems.push("REDIS_URL is empty".to_string());
    } else if let Err(e) = redis::Client::open(config.redis_url.as_str()) {
        problems.push(format!(
            "REDIS_URL is not a valid Redis URL (expected e.g. redis://localhost:6379): {e}"
        ));
    }
    if config.server_port == 0 {
        problems.push("SERVER_PORT must be greater than 0".to_string());
    }

    // Validate configured IP filter ranges so a malformed CIDR fails startup
    // instead of silently never matching.
    if let Err(e) = crate::middleware::ip_filter::validate_cidr_list(&config.whitelisted_ips) {
        problems.push(format!("WHITELISTED_IPS: {e}"));
    }

    if problems.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("invalid configuration: {}", problems.join("; "))
    }
}

async fn validate_database(pool: &PgPool) -> Result<()> {
    sqlx::query("SELECT 1")
        .fetch_one(pool)
        .await
        .context("Failed to connect to database")?;

    // Check if migrations are up to date
    let applied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .context("Failed to check migrations table")?;

    if applied == 0 {
        anyhow::bail!("No migrations applied");
    }

    Ok(())
}

async fn validate_redis(redis_url: &str) -> Result<()> {
    let client = redis::Client::open(redis_url)
        .context("REDIS_URL is not a valid Redis URL (expected e.g. redis://localhost:6379)")?;

    let mut conn = client
        .get_multiplexed_tokio_connection()
        .await
        .context("Failed to connect to Redis")?;

    redis::cmd("PING")
        .query_async::<_, String>(&mut conn)
        .await
        .context("Redis PING failed")?;

    Ok(())
}

/// Fails loudly at startup if the role the app is connected as can bypass
/// Row-Level Security. A correctly-written RLS policy (see
/// `migrations/20260501000000_tenant_rls.sql`) is silently ignored by any
/// role with `rolbypassrls = true` — which every Postgres superuser has
/// unconditionally, including the `initdb` bootstrap role every
/// docker-compose file and CI workflow in this repo connected the app
/// itself as before this fix. (It is not inherited by roles that role
/// subsequently creates — a freshly `CREATE ROLE`'d role defaults to
/// `rolbypassrls = false` regardless of who creates it; the exposure here
/// was specifically that the app connected *as* the bootstrap superuser,
/// not as some other role descended from it.) Catching this at connection
/// time rather than relying on infra config staying correct is deliberate:
/// a misconfigured `DATABASE_URL` should refuse to start the process, not
/// silently leak every tenant's data to every other tenant.
pub async fn assert_no_bypassrls(pool: &PgPool) -> Result<()> {
    let bypasses_rls: bool =
        sqlx::query_scalar("SELECT rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(pool)
            .await
            .context("failed to check rolbypassrls for the connected database role")?;

    if bypasses_rls {
        anyhow::bail!(
            "refusing to start: the connected database role has BYPASSRLS set, which \
             silently disables every Row-Level Security policy in this codebase \
             (tenant isolation on transactions/settlements). Connect as a restricted \
             role instead — see scripts/db-init/01-create-app-role.sql."
        );
    }

    Ok(())
}

async fn validate_horizon(horizon_url: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;

    let response = client
        .get(horizon_url)
        .send()
        .await
        .context("Failed to connect to Horizon")?;

    if !response.status().is_success() {
        anyhow::bail!("Horizon returned status: {}", response.status());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config_base() -> Config {
        Config {
            app_env: crate::config::AppEnv::Development,
            server_port: 3000,
            database_url: crate::config::DatabaseUrl::parse("postgres://localhost:5432/test").unwrap(),
            database_replica_url: None,
            backup_database_url: None,
            stellar_horizon_url: "https://horizon-testnet.stellar.org".to_string(),
            anchor_webhook_secret: "test".to_string(),
            redis_url: "redis://localhost:6379".to_string(),
            default_rate_limit: 100,
            whitelist_rate_limit: 1000,
            whitelisted_ips: String::new(),
            log_format: crate::config::LogFormat::Text,
            allowed_ips: crate::config::AllowedIps::Any,
            trusted_proxy_depth: 1,
            backup_dir: "/tmp".to_string(),
            backup_encryption_key: None,
            db_timeouts: crate::config::DbTimeoutConfig::default(),
            otlp_endpoint: None,
            cors_allowed_origins: vec![],
            max_pending_queue: 10000,
            webhook_replay_window_secs: 300,
            db_min_connections: 5,
            db_max_connections: 50,
            db_statement_timeout_ms: 30000,
            db_idle_timeout_secs: 600,
            db_long_running_statement_timeout_ms: 300000,
            processor_workers: 4,
            processor_batch_size: 50,
            processor_poll_interval_ms: 1000,
            processor_min_batch: 10,
            processor_max_batch: 500,
            processor_scaling_factor: 0.5,
            slow_query_threshold_ms: 500,
            feature_flag_cache_ttl_secs: 30,
            feature_flag_cache_max_entries: 1024,
            settlement_max_batch_size: 10_000,
            settlement_min_tx_count: 1,
        }
    }

    #[test]
    fn test_empty_database_url_is_rejected_when_the_config_is_built() {
        // An empty URL can no longer be put into a Config: DatabaseUrl refuses
        // it at construction, so validate_env_vars never sees one.
        assert!(crate::config::DatabaseUrl::parse("").is_err());
    }

    #[test]
    fn test_validate_env_vars_invalid_url() {
        let config = Config {
            stellar_horizon_url: "not-a-url".to_string(),
            ..test_config_base()
        };

        let err = validate_env_vars(&config).unwrap_err().to_string();
        assert!(
            err.contains("STELLAR_HORIZON_URL"),
            "error should name the rejected key, got: {err}"
        );
    }

    #[test]
    fn test_validate_env_vars_invalid_redis_url_names_key() {
        let config = Config {
            redis_url: "not-a-redis-url".to_string(),
            ..test_config_base()
        };

        let err = validate_env_vars(&config).unwrap_err().to_string();
        assert!(
            err.contains("REDIS_URL"),
            "error should name the rejected key, got: {err}"
        );
    }

    #[test]
    fn test_validate_env_vars_zero_port_names_key() {
        let config = Config {
            server_port: 0,
            ..test_config_base()
        };

        let err = validate_env_vars(&config).unwrap_err().to_string();
        assert!(
            err.contains("SERVER_PORT"),
            "error should name the rejected key, got: {err}"
        );
    }

    #[test]
    fn test_validate_env_vars_rejects_malformed_cidr() {
        let config = Config {
            whitelisted_ips: "10.0.0.0/33".to_string(),
            ..test_config_base()
        };

        let err = validate_env_vars(&config).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("10.0.0.0/33"),
            "error should name the offending entry, got: {msg}"
        );
    }

    #[test]
    fn test_validate_env_vars_accepts_valid_cidr_list() {
        let config = Config {
            whitelisted_ips: "10.0.0.0/8, 192.168.1.0/24".to_string(),
            ..test_config_base()
        };

        assert!(validate_env_vars(&config).is_ok());
    }
}
