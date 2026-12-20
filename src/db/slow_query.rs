use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// Counter for slow queries
pub static SLOW_QUERY_COUNT: AtomicU64 = AtomicU64::new(0);

/// Slow-query logger configured once at startup.
///
/// Holds the threshold used to classify queries as slow so callers do not need
/// to read/parse the environment on every query.
#[derive(Debug, Clone, Copy)]
pub struct SlowQueryLogger {
    threshold_ms: u64,
}

impl SlowQueryLogger {
    /// Creates a logger with an explicit threshold.
    ///
    /// A threshold of 0 is rejected because it would classify every query as
    /// slow and is almost always a configuration mistake.
    pub fn new(threshold_ms: u64) -> Result<Self, String> {
        if threshold_ms == 0 {
            return Err("SLOW_QUERY_THRESHOLD_MS must be greater than 0".to_string());
        }
        Ok(Self { threshold_ms })
    }

    /// Loads the threshold from `SLOW_QUERY_THRESHOLD_MS` (default: 500).
    pub fn from_env() -> Result<Self, String> {
        let raw = std::env::var("SLOW_QUERY_THRESHOLD_MS").unwrap_or_else(|_| "500".to_string());
        let threshold_ms = raw.trim().parse::<u64>().map_err(|e| {
            format!("invalid SLOW_QUERY_THRESHOLD_MS={raw:?}: {e}")
        })?;
        Self::new(threshold_ms)
    }

    pub fn threshold_ms(&self) -> u64 {
        self.threshold_ms
    }

    pub fn log(&self, query_name: &str, query_sql: &str, duration_ms: u64, rows_affected: usize) {
        log_query_timing(query_name, query_sql, duration_ms, rows_affected, self.threshold_ms);
    }

    pub fn log_lazy<F>(&self, query_name: &str, format_sql: F, duration_ms: u64, rows_affected: usize)
    where
        F: FnOnce() -> String,
    {
        log_query_timing_lazy(query_name, format_sql, duration_ms, rows_affected, self.threshold_ms);
    }
}


/// Compute a short stable hash of the SQL statement text.
/// Returns the first 16 hex characters of a 64-bit hash, which is enough to
/// group occurrences without exposing parameter values or bloating log storage.
fn sql_hash(sql: &str) -> String {
    let mut hasher = DefaultHasher::new();
    sql.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Log a database query with timing information.
///
/// For slow queries the full SQL text is **never** written to the warn log;
/// only a short hash of the statement is recorded so that:
///  - occurrences of the same query pattern can be correlated, and
///  - parameter values and PII are not leaked into log storage.
///
/// The full SQL text is still written at `debug` level (enabled only when
/// `debug_assertions` is active, i.e. local dev builds) so debugging remains
/// convenient without changing production behaviour.
///
/// # Arguments
/// * `query_name` - Human-readable name for the query (e.g., "fetch_transaction")
/// * `query_sql` - Parameterized SQL query text (e.g., "SELECT * FROM transactions WHERE id = $1")
/// * `duration_ms` - Duration in milliseconds
/// * `rows_affected` - Number of rows returned or affected
/// * `slow_query_threshold_ms` - Threshold in milliseconds for considering query as "slow"
///
/// # Example
/// ```rust,no_run
/// use synapse_core::db::slow_query::log_query_timing;
/// log_query_timing("fetch_transaction", "SELECT * FROM transactions WHERE id = $1", 125, 1, 500);
/// ```
pub fn log_query_timing(
    query_name: &str,
    query_sql: &str,
    duration_ms: u64,
    rows_affected: usize,
    slow_query_threshold_ms: u64,
) {
    let is_slow = duration_ms >= slow_query_threshold_ms;

    // Development: log every query with the full SQL text in debug builds so
    // local debugging still works without changing production behaviour.
    if cfg!(debug_assertions) {
        tracing::debug!(
            query_name = query_name,
            duration_ms = duration_ms,
            rows_affected = rows_affected,
            sql = query_sql,
            slow_threshold_ms = slow_query_threshold_ms,
            "query timing"
        );
    } else if is_slow {
        // Production slow-query log: record the hash, not the full statement.
        // The hash is stable across runs for the same query text, so it can be
        // used to correlate occurrences and join against an out-of-band query
        // catalogue if needed.
        let hash = sql_hash(query_sql);
        tracing::warn!(
            query_name = query_name,
            duration_ms = duration_ms,
            threshold_ms = slow_query_threshold_ms,
            rows_affected = rows_affected,
            sql_hash = %hash,
            "slow query detected"
        );
    }

    if is_slow {
        // Track slow query count both in-process and via OpenTelemetry.
        SLOW_QUERY_COUNT.fetch_add(1, Ordering::Relaxed);
        crate::metrics::db_slow_queries_total().add(1, &[]);
    }
}

/// Log a database query with timing information, formatting the SQL lazily.
///
/// Unlike [`log_query_timing`], the SQL text is produced by `format_sql` only
/// when the query actually exceeds `slow_query_threshold_ms`. Fast queries
/// never invoke the formatter, so they pay no formatting cost.
///
/// # Arguments
/// * `query_name` - Human-readable name for the query (e.g., "fetch_transaction")
/// * `format_sql` - Closure that builds the formatted SQL string; only called for slow queries
/// * `duration_ms` - Duration in milliseconds
/// * `rows_affected` - Number of rows returned or affected
/// * `slow_query_threshold_ms` - Threshold in milliseconds for considering query as "slow"
pub fn log_query_timing_lazy<F>(
    query_name: &str,
    format_sql: F,
    duration_ms: u64,
    rows_affected: usize,
    slow_query_threshold_ms: u64,
) where
    F: FnOnce() -> String,
{
    let is_slow = duration_ms >= slow_query_threshold_ms;

    // Development: log every query in debug builds.
    // Production: only record slow query events.
    if cfg!(debug_assertions) {
        let sql = format_sql();
        tracing::debug!(
            query_name = query_name,
            duration_ms = duration_ms,
            rows_affected = rows_affected,
            sql = sql,
            slow_threshold_ms = slow_query_threshold_ms,
            "query timing"
        );
    } else if is_slow {
        // Only format the SQL once we know the query is slow.
        let sql = format_sql();
        tracing::warn!(
            query_name = query_name,
            duration_ms = duration_ms,
            threshold_ms = slow_query_threshold_ms,
            rows_affected = rows_affected,
            sql = sql,
            "slow query detected"
        );
    }

    if is_slow {
        // Track slow query count both in-process and via OpenTelemetry.
        SLOW_QUERY_COUNT.fetch_add(1, Ordering::Relaxed);
        crate::metrics::db_slow_queries_total().add(1, &[]);
    }
}

/// Get the total count of slow queries recorded
pub fn get_slow_query_count() -> u64 {
    SLOW_QUERY_COUNT.load(Ordering::Relaxed)
}

/// Reset the slow query counter (primarily for testing)
#[cfg(test)]
pub fn reset_slow_query_count() {
    SLOW_QUERY_COUNT.store(0, Ordering::Relaxed);
}

/// Timing handle for a database query.
///
/// The clock is only started once [`QueryTimer::start`] is called, which lets
/// callers perform cache lookups first and short-circuit on a cache hit without
/// ever starting the timer. Only actual database execution time is therefore
/// counted toward the slow-query threshold.
#[derive(Debug, Clone, Copy)]
pub struct QueryTimer {
    started_at: Option<std::time::Instant>,
}

impl QueryTimer {
    /// Creates a timer that has not started yet.
    pub const fn new() -> Self {
        Self { started_at: None }
    }

    /// Starts the timer. Call this immediately before executing the query.
    pub fn start(&mut self) {
        self.started_at = Some(std::time::Instant::now());
    }

    /// Returns `true` once the timer has been started.
    pub fn is_started(&self) -> bool {
        self.started_at.is_some()
    }

    /// Elapsed milliseconds since [`QueryTimer::start`], or `None` if the timer
    /// was never started (e.g. the query was served from cache).
    pub fn elapsed_ms(&self) -> Option<u64> {
        self.started_at
            .map(|start| start.elapsed().as_millis() as u64)
    }

    /// Records the timing if the timer was started.
    ///
    /// Returns `true` when a slow-query entry was recorded. A timer that was
    /// never started (cache hit) never records anything, regardless of wall
    /// time.
    pub fn finish(
        &self,
        query_name: &str,
        query_sql: &str,
        rows_affected: usize,
        slow_query_threshold_ms: u64,
    ) -> bool {
        match self.elapsed_ms() {
            Some(duration_ms) => {
                log_query_timing(
                    query_name,
                    query_sql,
                    duration_ms,
                    rows_affected,
                    slow_query_threshold_ms,
                );
                duration_ms >= slow_query_threshold_ms
            }
            None => false,
        }
    }
}

impl Default for QueryTimer {
    fn default() -> Self {
        Self::new()
    }
}

/// Utility macro for measuring query execution time
#[macro_export]
macro_rules! time_query {
    ($query_name:expr, $slow_threshold:expr, $block:expr) => {{
        let start = std::time::Instant::now();
        let result = $block;
        let duration_ms = start.elapsed().as_millis() as u64;
        $crate::db::slow_query::log_query_timing(
            $query_name,
            "", // Query SQL would need to be captured if desired
            duration_ms,
            0,
            $slow_threshold,
        );
        result
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn test_sql_hash_is_deterministic() {
        let sql = "SELECT * FROM transactions WHERE id = $1";
        assert_eq!(sql_hash(sql), sql_hash(sql));
    }

    #[test]
    fn test_sql_hash_differs_for_different_queries() {
        let a = sql_hash("SELECT 1");
        let b = sql_hash("SELECT 2");
        assert_ne!(a, b);
    }

    #[test]
    fn test_sql_hash_is_16_hex_chars() {
        let h = sql_hash("SELECT * FROM tenants WHERE id = $1");
        assert_eq!(h.len(), 16);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn test_slow_query_logging_disabled_in_test() {
        reset_slow_query_count();
        log_query_timing("test_query", "SELECT 1", 1000, 1, 500);
        // In tests, we still log to tracing but don't necessarily track
    }

    #[test]
    fn test_slow_query_counter() {
        reset_slow_query_count();
        assert_eq!(get_slow_query_count(), 0);
        log_query_timing("slow_query", "SELECT * FROM data", 600, 10, 500);
        // Counter should increment if we're not in debug mode
    }

    #[test]
    fn test_unstarted_timer_never_records_slow_query() {
        reset_slow_query_count();
        let timer = QueryTimer::new();
        assert!(!timer.is_started());
        assert_eq!(timer.elapsed_ms(), None);
        // Even with a zero threshold, an unstarted timer (cache hit) records nothing.
        assert!(!timer.finish("cached_query", "SELECT 1", 1, 0));
        assert_eq!(get_slow_query_count(), 0);
    }

    #[test]
    fn test_started_timer_records_timing() {
        let mut timer = QueryTimer::new();
        timer.start();
        assert!(timer.is_started());
        assert!(timer.elapsed_ms().is_some());
        // Threshold of u64::MAX means the query is never considered slow.
        assert!(!timer.finish("fast_query", "SELECT 1", 1, u64::MAX));
    }

    #[test]
    fn slow_query_logger_rejects_invalid_threshold() {
        let err = SlowQueryLogger::new(0).unwrap_err();
        assert!(err.contains("SLOW_QUERY_THRESHOLD_MS"));
    }

    #[test]
    fn slow_query_logger_classifies_by_threshold() {
        reset_slow_query_count();
        let logger = SlowQueryLogger::new(100).unwrap();
        assert_eq!(logger.threshold_ms(), 100);

        // Below threshold: not slow, counter unchanged.
        let before = get_slow_query_count();
        logger.log("fast_q", "SELECT 1", 50, 1);
        assert_eq!(get_slow_query_count(), before);

        // At/above threshold: slow, counter increments.
        logger.log("slow_q", "SELECT pg_sleep(1)", 150, 1);
        assert_eq!(get_slow_query_count(), before + 1);
    }
}
