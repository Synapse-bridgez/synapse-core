# Query Result Caching Layer

## Overview

The query result caching layer provides sophisticated caching for expensive aggregate queries with automatic cache invalidation based on data changes. This reduces database load for frequently accessed dashboard statistics and analytics.

## Features

✅ **Cache aggregate query results** - Status counts, daily totals, asset statistics  
✅ **Automatic cache invalidation** - Transactional invalidation on data changes  
✅ **Cache warming on startup** - Pre-populate cache with common queries  
✅ **Cache hit/miss metrics** - Exposed via `/cache/metrics` endpoint  
✅ **Configurable TTL per query type** - Different expiration times for different queries  
✅ **Tenant-scoped keys** - Cache entries are isolated per tenant

## Architecture

### Input validation

All `QueryCache` Redis operations validate keys, patterns, values, and TTLs via [`CacheValidator`](../src/cache/validation.rs) before network I/O. See [Cache Input Validation](./cache-input-validation.md) for rules, security rationale, and troubleshooting.

### Components

1. **QueryCache Service** (`src/services/query_cache.rs`)
   - Redis-backed caching layer
   - Generic get/set operations with TTL support
   - Pattern-based and exact key invalidation
   - Atomic hit/miss metrics tracking

2. **Cache Key Generation**

   Every key is prefixed with the tenant id so that tenants never share cached
   results. The tenant id is taken from the request context (see
   `src/middleware/tenant.rs`).

   - `cache_key_status_counts(tenant)` → `"query:{tenant}:status_counts"`
   - `cache_key_daily_totals(tenant, days)` → `"query:{tenant}:daily_totals:{days}"`
   - `cache_key_asset_stats(tenant)` → `"query:{tenant}:asset_stats"`
   - `cache_key_asset_total(tenant, asset)` → `"query:{tenant}:asset_total:{asset}"`

3. **Invalidation Hooks**
   - `insert_transaction()` - Invalidates after transaction insert
   - `update_transactions_settlement()` - Invalidates after settlement
   - `settle_asset()` - Invalidates after settlement commit
   - `process_transaction()` - Invalidates after status update
   - `requeue_dlq()` - Invalidates after DLQ requeue
   - `force_complete_transaction()` - Invalidates in GraphQL/CLI

## Configuration

### Cache TTL Settings

```rust
CacheConfig {
    status_counts_ttl: 300,    // 5 minutes
    daily_totals_ttl: 3600,    // 1 hour
    asset_stats_ttl: 600,      // 10 minutes
    memory_cache_size: 1000,   // max entries in the in-memory LRU cache
    memory_cache_ttl: 30,      // seconds; in-memory entry expiry
}
```

Customize by modifying `CacheConfig::default()` in `src/services/query_cache.rs`.

### Environment Variables

| Variable | Default | Read by | Purpose |
|----------|---------|---------|---------|
| `REDIS_URL` | `redis://localhost:6379` | Redis client setup | Redis connection string |
| `REDIS_POOL_SIZE` | `16` | Redis pool setup | Maximum pooled Redis connections |
| `REDIS_POOL_TIMEOUT_SECS` | `5` | Redis pool setup | Timeout (seconds) waiting for a pooled connection |
| `MEMORY_CACHE_SIZE` | `1000` | `QueryCache` | Capacity of the in-memory `LruCache<String, CacheEntry>` |
| `MEMORY_CACHE_TTL_SECS` | `30` | `QueryCache` | Per-entry `expires_at` for in-memory entries (seconds) |

```bash
REDIS_URL=redis://localhost:6379
REDIS_POOL_SIZE=16
REDIS_POOL_TIMEOUT_SECS=5
MEMORY_CACHE_SIZE=1000
MEMORY_CACHE_TTL_SECS=30
```

`MEMORY_CACHE_SIZE` and `MEMORY_CACHE_TTL_SECS` are read when the `QueryCache`
is constructed and populate `CacheConfig::memory_cache_size` and
`CacheConfig::memory_cache_ttl` respectively.
=======

## Usage

### Querying with Cache

The cache is automatically used by stats endpoints:

```bash
# Status counts (cached for 5 minutes)
GET /stats/status

# Daily totals (cached for 1 hour)
GET /stats/daily?days=7

# Asset statistics (cached for 10 minutes)
GET /stats/assets
```

### Cache Metrics

Monitor cache performance:

```bash
GET /cache/metrics
```

Response:
```json
{
  "hits": 1250,
  "misses": 48,
  "total": 1298,
  "hit_rate": 96.3
}
```

### Manual Cache Warming

Cache warming happens automatically on startup. To manually trigger:

```rust
let cache_config = CacheConfig::default();
query_cache.warm_cache(&pool, &cache_config).await?;
```

## Cache Invalidation Strategy

### Transactional Invalidation

Cache invalidation is **always performed after successful database commits** to ensure consistency:

```rust
// Example from insert_transaction
db_tx.commit().await?;  // Commit first
invalidate_transaction_caches(&asset_code).await;  // Then invalidate
```

### Invalidation Patterns

Invalidation uses the same tenant-scoped key shape as reads, so a write for a
given tenant only clears that tenant's entries:

1. **Status counts** - `query:{tenant}:status_counts`
2. **Daily totals** - `query:{tenant}:daily_totals:*` (all day ranges)
3. **Asset stats** - `query:{tenant}:asset_stats`
4. **Asset total** - `query:{tenant}:asset_total:{asset_code}` (specific asset)

### Write Operations with Invalidation

| Operation | Location | Invalidates |
|-----------|----------|-------------|
| Insert transaction | `db/queries.rs::insert_transaction` | All query caches for asset |
| Update settlement | `db/queries.rs::update_transactions_settlement` | Via settlement service |
| Settle asset | `services/settlement.rs::settle_asset` | All query caches for asset |
| Process transaction | `services/transaction_processor.rs::process_transaction` | All query caches for asset |
| Requeue DLQ | `services/transaction_processor.rs::requeue_dlq` | All query caches for asset |
| Force complete (GraphQL) | `graphql/resolvers/transaction.rs` | All query caches for asset |
| Force complete (CLI) | `cli.rs::handle_tx_force_complete` | All query caches for asset |
| Batch processor | `services/processor.rs::process_batch` | All affected assets |

## Implementation Details

### Cache Flow

```
┌─────────────┐
│   Request   │
└──────┬──────┘
       │
       ▼
┌─────────────────┐
│  Check Cache    │◄─── Hit: Return cached result
└──────┬──────────┘
       │ Miss
       ▼
┌─────────────────┐
│  Query Database │
└──────┬──────────┘
       │
       ▼
┌─────────────────┐
│  Store in Cache │
└──────┬──────────┘
       │
       ▼
┌─────────────────┐
│  Return Result  │
└─────────────────┘
```

### Invalidation Flow

```
┌──────────────────┐
│  Write Operation │
└────────┬─────────┘
         │
         ▼
┌──────────────────┐
│  Begin TX        │
└────────┬─────────┘
         │
         ▼
┌──────────────────┐
│  Execute Query   │
└────────┬─────────┘
         │
         ▼
┌──────────────────┐
│  Commit TX       │
└────────┬─────────┘
         │
         ▼
┌──────────────────┐
│  Invalidate      │
│  Cache Keys      │
└──────────────────┘
```

## Testing

### Unit Tests

```bash
cargo test query_cache
```

Tests include:
- Basic get/set operations
- Cache miss handling
- Metrics tracking
- Pattern-based invalidation
- Configuration defaults
- Tenant isolation (identical queries for different tenants get distinct entries)

### Integration Tests

Cache is automatically initialized in all integration tests with Redis connection.

## Performance Considerations

### Cache Hit Rate

Target: **>90%** for production workloads

Monitor via `/cache/metrics` endpoint. Low hit rates may indicate:
- TTL too short
- High write volume causing frequent invalidations
- Cache warming not covering common queries

### Memory Usage

`QueryCache` keeps two tiers of cached results:

1. **In-memory LRU cache** — an `LruCache<String, CacheEntry>` bounded by
   `MEMORY_CACHE_SIZE` (env `MEMORY_CACHE_SIZE`, default `1000`). Each entry
   stores the cached value plus an `expires_at` timestamp derived from
   `MEMORY_CACHE_TTL_SECS` (env `MEMORY_CACHE_TTL_SECS`, default `30` seconds).
   Memory here is bounded by the entry count, not by TTL.
2. **Redis** — entries are written with the per-query TTLs from `CacheConfig`
   (`status_counts_ttl`, `daily_totals_ttl`, `asset_stats_ttl`). Redis memory
   scales with the number of unique query patterns, the number of tenants, the
   size of result sets, and those TTLs.

Typical memory per cached query: **1-10 KB**

### Eviction

There is no fixed-size LRU eviction policy applied to Redis, and no
`maxmemory`-style configuration key is read by the cache. Eviction works as
follows:

- **On write (capacity eviction):** when a new entry is inserted into the
  in-memory `LruCache` and the cache is already at `MEMORY_CACHE_SIZE`, the
  least-recently-used entry is evicted to make room. This happens synchronously
  on the write path.
- **On read (expiry eviction):** `QueryCache::get` checks each entry's
  `expires_at`. An expired entry is treated as a cache miss and evicted from the
  in-memory cache rather than being returned.
- **Redis entries** are not evicted by the cache itself; they expire according
  to the TTL passed to Redis on `set`.

#### Cost of eviction on write

Eviction is not free. Because the in-memory cache is an `LruCache`, inserting a
new entry at capacity requires the cache to scan/touch its internal ordering to
identify and remove the least-recently-used entry before the insert can
complete. That work happens inline on the write path, so a write that triggers
eviction is measurably more expensive than one that does not. Operators should
size `MEMORY_CACHE_SIZE` with this in mind: a very small cache causes frequent
evictions (and therefore frequent scans) on every write, while a very large
cache increases per-process memory and lengthens the scan. The default of
`1000` is a reasonable starting point; tune it against observed write latency
rather than assuming a fixed-size LRU policy that the cache does not implement.

### Invalidation Overhead

Invalidation is **non-blocking** and uses fire-and-forget pattern:
```rust
let _ = cache.invalidate("pattern").await;
```

Failed invalidations are logged but don't block the write operation.

## Troubleshooting

### Cache Not Working

1. Check Redis connection:
   ```bash
   redis-cli ping
   ```

2. Verify `REDIS_URL` environment variable

3. Check logs for cache initialization:
   ```
   Query cache initialized
   Cache warming completed
   ```

### High Cache Miss Rate

1. Check TTL configuration - may be too short
2. Verify cache warming is running on startup
3. Check for high write volume causing frequent invalidations
4. Check `MEMORY_CACHE_SIZE` and `MEMORY_CACHE_TTL_SECS` - a small in-memory
   cache or short in-memory TTL causes frequent evictions and misses

### Stale Data

If seeing stale cached data:
1. Verify all write operations have invalidation hooks
2. Check that invalidation happens **after** commit
3. Manually invalidate: `cache.invalidate("query:*").await`

## Future Enhancements

- [ ] Cache compression for large result sets
- [ ] Distributed cache invalidation for multi-instance deployments
- [ ] Cache preloading based on access patterns
- [ ] Cache stampede prevention with locking

## References

- Issue: #170 Database Query Result Caching Layer
- Issue: #1646 Tenant-scoped query cache keys
- Dependencies: #3 (Database Setup), #64 (Redis Integration)
- Implementation: `src/services/query_cache.rs`
- Tests: `tests/query_cache_test.rs`
