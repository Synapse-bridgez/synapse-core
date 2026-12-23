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

/// Spawn a background job, naming the failing subsystem in the returned error
/// and logging it before the caller exits the process.
pub fn spawn_background_job<F, Fut>(job_name: &str, spawn_fn: F) -> Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let handle = std::thread::Builder::new()
        .name(job_name.to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build runtime for background job");
            if let Err(e) = rt.block_on(spawn_fn()) {
                tracing::error!(job = job_name, error = %e, "background job exited with error");
            }
        });

    match handle {
        Ok(_) => Ok(()),
        Err(e) => {
            let err = anyhow::anyhow!("failed to spawn background job '{job_name}': {e}");
            tracing::error!(job = job_name, error = %e, "failed to spawn background job");
            Err(err)
        }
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

    #[test]
    fn spawn_background_job_names_failing_subsystem() {
        // Force a spawn failure by using an invalid thread name containing a
        // NUL byte, which std::thread::Builder::spawn rejects.
        let err = spawn_background_job("scheduler\0", || async { Ok(()) })
            .expect_err("spawn should fail for an invalid thread name");
        let msg = err.to_string();
        assert!(
            msg.contains("scheduler"),
            "error message should name the failing job, got: {msg}"
        );
    }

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
            db_timeouts: crate::c
