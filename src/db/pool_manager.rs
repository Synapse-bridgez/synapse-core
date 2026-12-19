use sqlx::{pool::PoolConnection, postgres::PgPoolOptions, PgPool, Postgres};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::RwLock;

/// How long a pool waits for a free connection before giving up.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// Number of attempts made when establishing a pool connection.
const CONNECT_MAX_ATTEMPTS: u32 = 3;

/// Base delay between connection attempts; doubled on each retry.
const CONNECT_RETRY_BASE_DELAY: Duration = Duration::from_millis(100);

/// A pool could not be established after exhausting its reconnection attempts.
///
/// The last underlying connection error is preserved as the `source` so the
/// failure can be diagnosed from logs. The database URL and credentials are
/// never included.
#[derive(Debug, thiserror::Error)]
#[error("pool unavailable after {attempts} connection attempts: {source}")]
pub struct PoolUnavailableError {
    pub attempts: u32,
    #[source]
    pub source: sqlx::Error,
}

/// A connection could not be acquired from a pool.
///
/// Carries what an operator needs to tell "the pool is too small" from "the
/// database is down": how long the caller waited, the pool's configured
/// maximum, and the original `sqlx` error as the `source`.
#[derive(Debug, thiserror::Error)]
#[error(
    "failed to acquire a database connection after waiting {waited:?}      (max_connections={max_connections}): {source}"
)]
pub struct PoolAcquireError {
    pub waited: Duration,
    pub max_connections: u32,
    #[source]
    pub source: sqlx::Error,
}

/// Acquires a connection from `pool`, reporting the wait time and pool limit
/// (and keeping the `sqlx` error as the source) if that fails. The acquisition
/// itself and its timeout are the pool's own.
pub async fn acquire_with_context(
    pool: &PgPool,
) -> Result<PoolConnection<Postgres>, PoolAcquireError> {
    let started = Instant::now();
    pool.acquire().await.map_err(|source| PoolAcquireError {
        waited: started.elapsed(),
        max_connections: pool.options().get_max_connections(),
        source,
    })
}

#[derive(Clone)]
pub struct PoolManager {
    primary: PgPool,
    replica: Option<PgPool>,
    failover_state: Arc<RwLock<FailoverState>>,
    stats_cache: Arc<RwLock<StatsCache>>,
    stats_ttl: Duration,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct FailoverState {
    primary_healthy: bool,
    replica_healthy: bool,
}

/// Snapshot of pool statistics served to health probes. Fields mirror the
/// documented shape in `docs/pool_monitoring.md` and must stay unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolStats {
    pub primary_size: u32,
    pub primary_idle: u32,
    pub replica_size: u32,
    pub replica_idle: u32,
}

#[derive(Debug, Clone)]
struct StatsCache {
    snapshot: Option<PoolStats>,
    fetched_at: Option<std::time::Instant>,
}

impl StatsCache {
    fn new() -> Self {
        Self {
            snapshot: None,
            fetched_at: None,
        }
    }

    fn is_fresh(&self, ttl: Duration) -> bool {
        match (self.snapshot.is_some(), self.fetched_at) {
            (true, Some(at)) => at.elapsed() < ttl,
            _ => false,
        }
    }
}

impl PoolManager {
    pub async fn new(
        primary_url: &str,
        replica_url: Option<&str>,
        max_connections: u32,
    ) -> Result<Self, sqlx::Error> {
        Self::with_stats_ttl(
            primary_url,
            replica_url,
            max_connections,
            Duration::from_secs(1),
        )
        .await
    }

    /// Build a `PoolManager` with a configurable statistics cache window.
    pub async fn with_stats_ttl(
        primary_url: &str,
        replica_url: Option<&str>,
        max_connections: u32,
        stats_ttl: Duration,
    ) -> Result<Self, sqlx::Error> {
        let primary = connect_with_retries(CONNECT_MAX_ATTEMPTS, || {
            build_pool(primary_url, max_connections)
        })
        .await
        .map_err(|err| err.source)?;

        let replica = if let Some(url) = replica_url {
            Some(
                connect_with_retries(CONNECT_MAX_ATTEMPTS, || build_pool(url, max_connections))
                    .await
                    .map_err(|err| err.source)?,
            )
        } else {
            None
        };

        Ok(Self {
            primary,
            replica,
            failover_state: Arc::new(RwLock::new(FailoverState {
                primary_healthy: true,
                replica_healthy: true,
            })),
            stats_cache: Arc::new(RwLock::new(StatsCache::new())),
            stats_ttl,
        })
    }

    pub fn primary(&self) -> &PgPool {
        &self.primary
    }

    pub fn replica(&self) -> Option<&PgPool> {
        self.replica.as_ref()
    }

    /// Statistics for the primary pool, used by the health/readiness checks.
    pub fn primary_stats(&self) -> PoolStats {
        PoolStats::from_pool(&self.primary)
    }

    pub async fn read_pool(&self) -> (&PgPool, bool) {
        let state = self.failover_state.read().await;

        if let Some(replica) = &self.replica {
            if state.replica_healthy {
                tracing::info!("Routing read query to replica database");
                return (replica, true);
            }
        }

        (&self.primary, false)
    }

    pub async fn get_read_pool(&self) -> &PgPool {
        self.read_pool().await.0
    }

    pub async fn get_write_pool(&self) -> &PgPool {
        &self.primary
    }

    /// Acquires a connection from the primary pool, with wait time and pool
    /// limits in the error if the pool is exhausted.
    pub async fn acquire_write(&self) -> Result<PoolConnection<Postgres>, PoolAcquireError> {
        acquire_with_context(&self.primary).await
    }

    /// Acquires a connection from the pool chosen by [`read_pool`](Self::read_pool),
    /// with wait time and pool limits in the error if the pool is exhausted.
    pub async fn acquire_read(&self) -> Result<PoolConnection<Postgres>, PoolAcquireError> {
        let (pool, _is_replica) = self.read_pool().await;
        acquire_with_context(pool).await
    }

    /// Gracefully drain and close the primary pool and, if configured, the
    /// replica pool. Mirrors [`crate::db::graceful_shutdown`] so that
    /// `PoolManager`'s pools are drained on process shutdown alongside the
    /// application's main pool, instead of being dropped mid-query.
    pub async fn graceful_shutdown(&self) {
        crate::db::graceful_shutdown(&self.primary).await;
        if let Some(replica) = &self.replica {
            crate::db::graceful_shutdown(replica).await;
        }
    }
}

fn build_pool(
    url: &str,
    max_connections: u32,
) -> impl std::future::Future<Output = Result<PgPool, sqlx::Error>> + '_ {
    PgPoolOptions::new()
        .max_connections(max_connections)
        // Fail fast instead of hanging when the pool is exhausted.
        .acquire_timeout(ACQUIRE_TIMEOUT)
        // Defaults every pooled connection to RLS admin context — see
        // crate::db::set_session_admin_context for why this is required now
        // that the app's role no longer bypasses RLS.
        .after_connect(|conn, _meta| {
            Box::pin(async move { crate::db::set_session_admin_context(conn).await })
        })
        .connect(url)
}

/// Runs `attempt` up to `max_attempts` times with exponential backoff, returning
/// the last underlying error if every attempt fails.
async fn connect_with_retries<F, Fut, T>(
    max_attempts: u32,
    mut attempt: F,
) -> Result<T, PoolUnavailableError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, sqlx::Error>>,
{
    let mut delay = CONNECT_RETRY_BASE_DELAY;
    let mut last_error: Option<sqlx::Error> = None;

    for attempt_number in 1..=max_attempts {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(err) => {
                last_error = Some(err);
                if attempt_number < max_attempts {
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2);
                }
            }
        }
    }

    Err(PoolUnavailableError {
        attempts: max_attempts,
        source: last_error.expect("at least one attempt must have been made"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test for issue #1060 Part B: `PoolManager`'s pools were
    /// never drained on shutdown, only dropped — any in-flight query on them
    /// would be abruptly cut regardless of the main pool's graceful drain.
    #[tokio::test]
    async fn graceful_shutdown_closes_the_primary_pool() {
        let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://synapse:synapse@localhost:5432/synapse_test".to_string()
        });
        let manager = match PoolManager::new(&database_url, None, 2).await {
            Ok(manager) => manager,
            Err(_) => {
                eprintln!(
                    "skipping graceful_shutdown_closes_the_primary_pool: database not reachable"
                );
                return;
            }
        };

        assert!(!manager.primary().is_closed());
        manager.graceful_shutdown().await;
        assert!(
            manager.primary().is_closed(),
            "graceful_shutdown must close the primary pool, not just drop its handle"
        );
    }

    /// Regression test for issue #1647: two calls within the cache window must
    /// return the same snapshot instead of re-querying pool statistics.
    #[tokio::test]
    async fn stats_are_cached_within_the_ttl_window() {
        let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://synapse:synapse@localhost:5432/synapse_test".to_string()
        });
        let manager = match PoolManager::with_stats_ttl(
            &database_url,
            None,
            2,
            Duration::from_secs(60),
        )
        .await
        {
            Ok(manager) => manager,
            Err(_) => {
                eprintln!("skipping stats_are_cached_within_the_ttl_window: database not reachable");
                return;
            }
        };

        let first = manager.stats().await;
        let second = manager.stats().await;
        assert_eq!(
            first, second,
            "two calls within the cache window must return the same snapshot"
        );
    }

    /// Regression test for issue #1819: when reconnection attempts are
    /// exhausted, the returned error must include the last underlying error.
    #[tokio::test]
    async fn exhausted_reconnects_preserve_last_error() {
        let mut attempts = 0u32;
        let result: Result<(), PoolUnavailableError> =
            connect_with_retries(CONNECT_MAX_ATTEMPTS, || {
                attempts += 1;
                let attempt_number = attempts;
                async move {
                    Err(sqlx::Error::Protocol(format!(
                        "connection refused on attempt {attempt_number}"
                    )))
                }
            })
            .await;

        let err = result.expect_err("all attempts fail, so an error is returned");
        assert_eq!(attempts, CONNECT_MAX_ATTEMPTS);
        assert_eq!(err.attempts, CONNECT_MAX_ATTEMPTS);

        let message = err.to_string();
        assert!(
            message.contains(&format!(
                "connection refused on attempt {CONNECT_MAX_ATTEMPTS}"
            )),
            "final error must include the last attempt's cause, got: {message}"
        );
        let source = std::error::Error::source(&err).expect("source error must be attached");
        assert!(source
            .to_string()
            .contains(&format!(
                "connection refused on attempt {CONNECT_MAX_ATTEMPTS}"
            )));
    }
}
