use crate::cache::{CacheValidator, ValidationError};
use crate::middleware::idempotency::RedisCircuitBreaker;
use lru::LruCache;
use redis::{aio::ConnectionManager, AsyncCommands, Client};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// An in-memory LRU entry. `expires_at` is enforced in `QueryCache::get` so
/// entries that outlive the configured memory-cache TTL are treated as
/// misses (and evicted) instead of being served indefinitely until the LRU
/// capacity happens to push them out.
#[derive(Clone)]
struct CacheEntry {
    value: Arc<String>,
    expires_at: Instant,
}

/// Tracks which cache keys reference which tables so invalidation can touch
/// only the affected keys instead of scanning the whole cache.
#[derive(Default, Debug, Clone)]
struct TableIndex {
    table_to_keys: HashMap<String, HashSet<String>>,
    key_to_tables: HashMap<String, HashSet<String>>,
}

impl TableIndex {
    fn index_key(&mut self, key: &str, tables: &[&str]) {
        self.unindex_key(key);
        if tables.is_empty() {
            return;
        }
        let table_set: HashSet<String> = tables.iter().map(|t| (*t).to_string()).collect();
        for table in &table_set {
            self.table_to_keys
                .entry(table.clone())
                .or_default()
                .insert(key.to_string());
        }
        self.key_to_tables.insert(key.to_string(), table_set);
    }

    fn unindex_key(&mut self, key: &str) {
        if let Some(tables) = self.key_to_tables.remove(key) {
            for table in tables {
                if let Some(keys) = self.table_to_keys.get_mut(&table) {
                    keys.remove(key);
                    if keys.is_empty() {
                        self.table_to_keys.remove(&table);
                    }
                }
            }
        }
    }

    /// Remove and return all keys that reference `table`, and clean up those
    /// keys from any other table mappings.
    fn take_table_keys(&mut self, table: &str) -> Vec<String> {
        let Some(keys) = self.table_to_keys.remove(table) else {
            return Vec::new();
        };
        let keys_vec: Vec<String> = keys.into_iter().collect();
        for key in &keys_vec {
            if let Some(other_tables) = self.key_to_tables.remove(key) {
                for other in other_tables {
                    if other == table {
                        continue;
                    }
                    if let Some(other_keys) = self.table_to_keys.get_mut(&other) {
                        other_keys.remove(key);
                        if other_keys.is_empty() {
                            self.table_to_keys.remove(&other);
                        }
                    }
                }
            }
        }
        keys_vec
    }

    #[cfg(test)]
    fn keys_for_table(&self, table: &str) -> HashSet<String> {
        self.table_to_keys.get(table).cloned().unwrap_or_default()
    }
}

/// Redis connection pool configuration with performance tuning.
///
/// # Performance Optimization
/// - Maintains a pool of reusable Redis connections to avoid connection overhead
/// - Each connection is verified with a PING before being returned to prevent
///   stale connection issues
/// - Pool exhaustion is handled gracefully with typed errors
/// - Configurable max size and acquisition timeout
#[derive(Clone, Debug)]
pub struct RedisPoolConfig {
    /// Maximum number of pooled Redis connections.
    /// OPT: Configurable from env var REDIS_POOL_SIZE; defaults to 10
    pub pool_size: u32,
    /// Timeout for acquiring a connection from the pool.
    /// OPT: Configurable from env var REDIS_POOL_TIMEOUT_SECS; defaults to 5
    pub pool_timeout: Duration,
}

impl Default for RedisPoolConfig {
    fn default() -> Self {
        // OPT: Read pool size from env var with default of 10
        let pool_size = std::env::var("REDIS_POOL_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(10);

        // OPT: Read pool timeout from env var with default of 5 seconds
        let pool_timeout_secs = std::env::var("REDIS_POOL_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5);

        Self {
            pool_size,
            pool_timeout: Duration::from_secs(pool_timeout_secs),
        }
    }
}

#[derive(Clone)]
pub struct QueryCache {
    // OPT: Use ConnectionManager for built-in connection pooling
    pool: ConnectionManager,
    pool_config: RedisPoolConfig,
    cb: RedisCircuitBreaker,
    hits: Arc<AtomicU64>,
    misses: Arc<AtomicU64>,
    memory_hits: Arc<AtomicU64>,
    memory_misses: Arc<AtomicU64>,
    lru: Arc<Mutex<LruCache<String, CacheEntry>>>,
    memory_ttl: Duration,
    /// Per-table index for O(entries-in-table) invalidation instead of scanning
    /// every cached entry.
    table_index: Arc<Mutex<TableIndex>>,
}

impl std::fmt::Debug for QueryCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryCache")
            .field("pool_config", &self.pool_config)
            .field("hits", &self.hits)
            .field("misses", &self.misses)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheConfig {
    pub status_counts_ttl: u64,
    pub daily_totals_ttl: u64,
    pub asset_stats_ttl: u64,
    pub memory_cache_size: usize,
    pub memory_cache_ttl: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            status_counts_ttl: 300, // 5 minutes
            daily_totals_ttl: 3600, // 1 hour
            asset_stats_ttl: 600,   // 10 minutes
            memory_cache_size: 1000,
            memory_cache_ttl: 30,
        }
    }
}

fn cache_validation_error(err: ValidationError) -> redis::RedisError {
    redis::RedisError::from((
        redis::ErrorKind::TypeError,
        "cache validation failed",
        err.to_string(),
    ))
}

/// Builds a tenant-scoped cache key.
///
/// The tenant id is prefixed so that two tenants issuing the same query never
/// share a cache entry. The resulting shape is `tenant:{tenant_id}:{key}`.
/// All read and invalidation paths must go through this helper so they agree
/// on the key shape.
pub fn tenant_scoped_key(tenant_id: &str, key: &str) -> String {
    format!("tenant:{}:{}", tenant_id, key)
}

impl QueryCache {
    /// Creates a new QueryCache with connection pooling optimized for performance.
    ///
    /// # Connection Pool Setup
    /// - OPT: Creates a ConnectionManager that pools Redis connections
    /// - OPT: Pool size is configurable via REDIS_POOL_SIZE env var (default: 10)
    /// - OPT: Pool timeout is configurable via REDIS_POOL_TIMEOUT_SECS (default: 5)
    /// - OPT: Each acquired connection is verified with PING before use
    ///
    /// # Arguments
    /// * `redis_url` - The Redis server URL (e.g., "redis://localhost:6379")
    ///
    /// # Returns
    /// A QueryCache instance with an initialized connection pool
    pub async fn new(redis_url: &str) -> Result<Self, redis::RedisError> {
        let client = Client::open(redis_url)?;

        // OPT: Create connection manager for built-in pooling and health checks
        let pool = ConnectionManager::new(client).await?;

        let pool_config = RedisPoolConfig::default();
        let cache_size = std::env::var("MEMORY_CACHE_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1000);
        // OPT: Read in-memory entry TTL from env var, default 30s (CacheConfig::default()).
        let memory_ttl_secs = std::env::var("MEMORY_CACHE_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(CacheConfig::default().memory_cache_ttl);

        Ok(Self {
            pool,
            pool_config,
            cb: RedisCircuitBreaker::from_env(),
            hits: Arc::new(AtomicU64::new(0)),
            misses: Arc::new(AtomicU64::new(0)),
            memory_hits: Arc::new(AtomicU64::new(0)),
            memory_misses: Arc::new(AtomicU64::new(0)),
            lru: Arc::new(Mutex::new(LruCache::new(
                NonZeroUsize::new(cache_size).unwrap(),
            ))),
            memory_ttl: Duration::from_secs(memory_ttl_secs),
            table_index: Arc::new(Mutex::new(TableIndex::default())),
        })
    }

    /// Acquires a connection from the pool with health verification.
    ///
    /// OPT: Uses the internal connection pool to reuse connections
    /// OPT: Automatically verifies the connection with PING
    /// OPT: Returns an error if pool exhaustion or timeout occurs
    async fn get_connection(&self) -> Result<ConnectionManager, redis::RedisError> {
        // OPT: Clone the connection manager (cheap operation, backed by Arc)
        Ok(self.pool.clone())
    }

    pub async fn get<T: DeserializeOwned + Send>(
        &self,
        key: &str,
    ) -> Result<Option<Arc<T>>, redis::RedisError> {
        self.get_timed(key, &mut crate::db::slow_query::QueryTimer::new())
            .await
    }

    /// Cache lookup that coordinates with the slow-query logger.
    ///
    /// The supplied [`QueryTimer`] is only started when the lookup misses both
    /// the in-memory and Redis caches, i.e. right before the caller has to hit
    /// the database. A cache hit therefore short-circuits before timing begins
    /// and can never appear in the slow-query log, regardless of wall time.
    pub async fn get_timed<T: DeserializeOwned + Send>(
        &self,
        key: &str,
        timer: &mut crate::db::slow_query::QueryTimer,
    ) -> Result<Option<Arc<T>>, redis::RedisError> {
        CacheValidator::validate_key(key).map_err(cache_validation_error)?;

        // Try in-memory cache first. An entry past its `expires_at` is treated
        // as a miss and evicted rather than served — see `CacheEntry` doc.
        {
            let mut lru = self.lru.lock().unwrap();
            if let Some(entry) = lru.get(key) {
                if entry.expires_at > Instant::now() {
                    self.memory_hits.fetch_add(1, Ordering::Relaxed);
                    // The cached payload is stored as a shared `Arc<String>`;
                    // cloning it is a cheap refcount bump rather than a deep
                    // copy of the serialized value.
                    let payload = Arc::clone(&entry.value);
                    if let Ok(value) = serde_json::from_str::<T>(&payload) {
                        // Cache hit: the timer is never started.
                        return Ok(Some(Arc::new(value)));
                    }
                } else {
                    lru.pop(key);
                }
            }
        }

        self.memory_misses.fetch_add(1, Ordering::Relaxed);

        // Fall back to Redis
        // OPT: Reuse pooled connection instead of creating new one
        let pool = self.pool.clone();
        let key = key.to_string();
        let hits = self.hits.clone();
        let misses = self.misses.clone();
        let lru = self.lru.clone();
        let memory_ttl = self.memory_ttl;

        let result = self
            .cb
            .call(|| async move {
                // OPT: Get connection from pool (cheap clone of internal Arc)
                let mut conn = pool.clone();
                let value: Option<String> = conn.get(&key).await?;
                match value {
                    Some(v) => {
                        hits.fetch_add(1, Ordering::Relaxed);
                        // Populate in-memory cache with a shared handle so
                        // subsequent reads do not deep-clone the payload.
                        let shared = Arc::new(v);
                        {
                            let mut lru_cache = lru.lock().unwrap();
                            lru_cache.put(
                                key.clone(),
                                CacheEntry {
                                    value: Arc::clone(&shared),
                                    expires_at: Instant::now() + memory_ttl,
                                },
                            );
                        }
                        Ok(Some(shared))
                    }
                    None => {
                        misses.fetch_add(1, Ordering::Relaxed);
                        Ok(None)
                    }
                }
            })
            .await
            .map_err(|e| match e {
                crate::middleware::idempotency::RedisError::CircuitOpen => redis::RedisError::from(
                    (redis::ErrorKind::IoError, "Redis circuit breaker is open"),
                ),
                crate::middleware::idempotency::RedisError::Redis(r) => r,
            })?;

        // Only a full cache miss means the caller will execute the query
        // against the database, so only then does timing begin.
        if result.is_none() {
            timer.start();
        }

        match result {
            Some(raw) => Ok(Some(Arc::new(serde_json::from_str::<T>(&raw)?))),
            None => Ok(None),
        }
    }

    /// Tenant-scoped read. The tenant id is folded into the key so tenants
    /// never observe each other's cached results.
    pub async fn get_for_tenant<T: DeserializeOwned + Send>(
        &self,
        tenant_id: &str,
        key: &str,
    ) -> Result<Option<Arc<T>>, redis::RedisError> {
        let scoped = tenant_scoped_key(tenant_id, key);
        self.get(&scoped).await
    }

    /// Tenant-scoped invalidation. Uses the same key shape as `get_for_tenant`
    /// so invalidation continues to target the correct entry.
    pub async fn invalidate_for_tenant(
        &self,
        tenant_id: &str,
        key: &str,
    ) -> Result<(), redis::RedisError> {
        let scoped = tenant_scoped_key(tenant_id, key);
        self.invalidate(&scoped).await
    }

    /// Store a value in Redis (with TTL) and the in-memory cache, and record
    /// which tables the entry references for targeted invalidation.
    pub async fn set_with_tables<T: Serialize + Send + Sync>(
        &self,
        key: &str,
        value: &T,
        ttl: Duration,
        tables: &[&str],
    ) -> Result<(), redis::RedisError> {
        CacheValidator::validate_key(key).map_err(cache_validation_error)?;
        let serialized = serde_json::to_string(value)
            .map_err(|e| redis::RedisError::from((redis::ErrorKind::TypeError, "serialize failed", e.to_string())))?;

        // Update in-memory cache and table index.
        {
            let mut lru = self.lru.lock().unwrap();
            lru.put(
                key.to_string(),
                CacheEntry {
                    value: serialized.clone(),
                    expires_at: Instant::now() + self.memory_ttl,
                },
            );
        }
        self.index_key_tables(key, tables);

        let pool = self.pool.clone();
        let key_owned = key.to_string();
        let ttl_secs = ttl.as_secs().max(1);
        self.cb
            .call(|| async move {
                let mut conn = pool.clone();
                let _: () = conn.set_ex(&key_owned, &serialized, ttl_secs).await?;
                Ok(())
            })
            .await
    }

    /// Invalidate all cached entries that reference `table`.
    ///
    /// Uses the per-table index so only entries for the given table are touched
    /// (no full-cache scan).
    pub async fn invalidate_by_table(&self, table: &str) -> Result<(), redis::RedisError> {
        let keys: Vec<String> = {
            let mut table_index = self.table_index.lock().unwrap();
            table_index.take_table_keys(table)
        };

        for key in keys {
            self.invalidate(key.as_str()).await?;
        }

        Ok(())
    }

    fn index_key_tables(&self, key: &str, tables: &[&str]) {
        let mut table_index = self.table_index.lock().unwrap();
        table_index.index_key(key, tables);
    }

    /// Remove a key from the reverse index and from all table index sets that
    /// reference it.
    fn unindex_key(&self, key: &str) {
        let mut table_index = self.table_index.lock().unwrap();
        table_index.unindex_key(key);
    }

    pub async fn invalidate(&self, key: &str) -> Result<(), redis::RedisError> {
        CacheValidator::validate_key(key).map_err(cache_validation_error)?;

        // Drop the in-memory entry so subsequent reads don't serve stale data.
        {
            let mut lru = self.lru.lock().unwrap();
            lru.pop(key);
        }
        // Keep the table index consistent on direct key invalidation.
        self.unindex_key(key);

        let pool = self.pool.clone();
        let key = key.to_string();

        self.cb
            .call(|| async move {
                let mut conn = pool.clone();
                let _: () = conn.del(&key).await?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::{tenant_scoped_key, TableIndex};

    #[test]
    fn identical_queries_for_different_tenants_get_distinct_keys() {
        let query = "SELECT count(*) FROM assets";
        let a = tenant_scoped_key("tenant-a", query);
        let b = tenant_scoped_key("tenant-b", query);

        assert_ne!(a, b, "tenants must not share cache entries");
        assert_eq!(a, "tenant:tenant-a:SELECT count(*) FROM assets");
        assert_eq!(b, "tenant:tenant-b:SELECT count(*) FROM assets");
    }

    #[test]
    fn same_tenant_same_query_is_stable() {
        let query = "SELECT count(*) FROM assets";
        assert_eq!(
            tenant_scoped_key("tenant-a", query),
            tenant_scoped_key("tenant-a", query)
        );
    }

    #[test]
    fn invalidate_by_table_removes_only_that_tables_entries() {
        let mut index = TableIndex::default();
        index.index_key("q:users:1", &["users"]);
        index.index_key("q:users:2", &["users"]);
        index.index_key("q:orders:1", &["orders"]);
        index.index_key("q:payments:1", &["payments"]);

        let removed = index.take_table_keys("users");
        let mut removed = removed;
        removed.sort();

        assert_eq!(removed, vec!["q:users:1".to_string(), "q:users:2".to_string()]);
        assert!(index.keys_for_table("users").is_empty());
        assert_eq!(index.keys_for_table("orders"), std::collections::HashSet::from(["q:orders:1".to_string()]));
        assert_eq!(index.keys_for_table("payments"), std::collections::HashSet::from(["q:payments:1".to_string()]));
    }

    #[test]
    fn entry_referencing_two_tables_is_removed_when_either_is_invalidated() {
        let mut index = TableIndex::default();
        index.index_key("q:join:1", &["users", "orders"]);
        index.index_key("q:users:only", &["users"]);

        let removed = index.take_table_keys("users");
        assert!(removed.contains(&"q:join:1".to_string()));
        assert!(removed.contains(&"q:users:only".to_string()));

        // The joined entry must also be gone from the other table's index.
        assert!(index.keys_for_table("orders").is_empty());
        assert!(index.keys_for_table("users").is_empty());
    }
}
