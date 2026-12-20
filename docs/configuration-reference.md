# Configuration Reference

This document is the authoritative reference for the environment-driven configuration surface of the service. It enumerates every environment variable read in `src/config.rs`, along with its type, default value, and whether it is required.

> **Note:** `src/config.rs` is the source of truth. If this document and the source disagree, the source wins — please open an issue so the reference can be updated.

## Conventions

- **Required** — the service will fail to start if the variable is unset (or empty, where noted).
- **Default** — the value used when the variable is unset. `—` means there is no default and the variable is required.
- **Type** — the parsed type in `src/config.rs` (`String`, `u16`, `bool`, `Duration`, `Url`, etc.).
- **Deprecated** — the variable is still read for backwards compatibility but should not be used in new deployments.

## Core / runtime

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `APP_ENV` | `String` | `development` | No | One of `development`, `staging`, `production`. |
| `APP_NAME` | `String` | `stellar-insights` | No | Used in logs and metrics labels. |
| `HOST` | `String` | `0.0.0.0` | No | Bind address for the HTTP server. |
| `PORT` | `u16` | `8080` | No | Bind port for the HTTP server. |
| `LOG_LEVEL` | `String` | `info` | No | `trace`, `debug`, `info`, `warn`, `error`. |
| `LOG_FORMAT` | `String` | `json` | No | `json` or `pretty`. |
| `RUST_LOG` | `String` | — | No | Standard `tracing` filter override; takes precedence over `LOG_LEVEL` when set. |

## Database

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `DATABASE_URL` | `String` | — | **Yes** | PostgreSQL connection string. |
| `DATABASE_MAX_CONNECTIONS` | `u32` | `10` | No | Connection pool size. |
| `DATABASE_MIN_CONNECTIONS` | `u32` | `1` | No | Minimum idle connections. |
| `DATABASE_CONNECT_TIMEOUT` | `Duration` (seconds) | `30` | No | Connection acquisition timeout. |
| `DATABASE_IDLE_TIMEOUT` | `Duration` (seconds) | `600` | No | Idle connection reclamation. |
| `DATABASE_MAX_LIFETIME` | `Duration` (seconds) | `1800` | No | Maximum connection lifetime. |
| `DATABASE_SSL_MODE` | `String` | `prefer` | No | `disable`, `prefer`, `require`, `verify-ca`, `verify-full`. |
| `RUN_MIGRATIONS` | `bool` | `true` | No | Apply pending migrations on startup. |

## Redis / cache

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `REDIS_URL` | `String` | — | No | When unset, the in-process cache is used. |
| `REDIS_POOL_SIZE` | `u32` | `10` | No | Redis connection pool size. |
| `REDIS_CONNECT_TIMEOUT` | `Duration` (seconds) | `5` | No | Connection timeout. |
| `CACHE_TTL` | `Duration` (seconds) | `300` | No | Default cache entry TTL. |

## Stellar / Horizon

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `STELLAR_NETWORK` | `String` | `testnet` | No | `testnet`, `mainnet`, or `futurenet`. |
| `HORIZON_URL` | `String` | `https://horizon-testnet.stellar.org` | No | Horizon API base URL. |
| `HORIZON_TIMEOUT` | `Duration` (seconds) | `10` | No | Per-request timeout. |
| `HORIZON_RETRY_ATTEMPTS` | `u32` | `3` | No | Retry attempts on transient failures. |
| `HORIZON_RETRY_BACKOFF` | `Duration` (milliseconds) | `500` | No | Base backoff between retries. |
| `STELLAR_PASSPHRASE` | `String` | network default | No | Overrides the network passphrase. |
| `SOROBAN_RPC_URL` | `String` | — | No | Soroban RPC endpoint; required for contract features. |
| `SOROBAN_RPC_TIMEOUT` | `Duration` (seconds) | `10` | No | Per-request timeout. |

## Authentication / security

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `JWT_SECRET` | `String` | — | **Yes** (in production) | Signing secret for access tokens. |
| `JWT_EXPIRY` | `Duration` (seconds) | `3600` | No | Access token lifetime. |
| `JWT_REFRESH_EXPIRY` | `Duration` (seconds) | `604800` | No | Refresh token lifetime. |
| `JWT_ISSUER` | `String` | `stellar-insights` | No | `iss` claim value. |
| `JWT_AUDIENCE` | `String` | `stellar-insights` | No | `aud` claim value. |
| `API_KEY_HEADER` | `String` | `x-api-key` | No | Header name used for API key auth. |
| `CORS_ALLOWED_ORIGINS` | `String` (comma-separated) | `*` | No | Allowed CORS origins. |
| `RATE_LIMIT_REQUESTS` | `u32` | `100` | No | Requests per window per client. |
| `RATE_LIMIT_WINDOW` | `Duration` (seconds) | `60` | No | Rate-limit window length. |
| `TRUST_PROXY_HEADERS` | `bool` | `false` | No | Honour `X-Forwarded-For` / `X-Forwarded-Proto`. |

## Observability

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `METRICS_ENABLED` | `bool` | `true` | No | Expose Prometheus metrics endpoint. |
| `METRICS_PATH` | `String` | `/metrics` | No | Metrics endpoint path. |
| `TRACING_ENABLED` | `bool` | `false` | No | Enable distributed tracing. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | `String` | — | No | OTLP collector endpoint; required when tracing is enabled. |
| `OTEL_SERVICE_NAME` | `String` | value of `APP_NAME` | No | Service name reported to the collector. |
| `HEALTH_CHECK_PATH` | `String` | `/health` | No | Liveness/readiness endpoint path. |

## Background jobs / workers

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `WORKER_ENABLED` | `bool` | `true` | No | Run background workers in-process. |
| `WORKER_CONCURRENCY` | `u32` | `4` | No | Number of concurrent worker tasks. |
| `WORKER_POLL_INTERVAL` | `Duration` (seconds) | `5` | No | Poll interval for job queues. |
| `JOB_MAX_ATTEMPTS` | `u32` | `5` | No | Maximum retries per job. |
| `JOB_RETENTION` | `Duration` (seconds) | `86400` | No | How long completed jobs are retained. |

## Failover / high availability

| Variable | Type | Default | Required | Notes |
| --- | --- | --- | --- | --- |
| `FAILOVER_ENABLED` | `bool` | `false` | No | Enable primary/secondary failover. |
| `FAILOVER_PRIMARY_URL` | `String` | — | No | Primary upstream URL; required when failover is enabled. |
| `FAILOVER_SECONDARY_URL` | `String` | — | No | Secondary upstream URL; required when failover is enabled. |
| `FAILOVER_HEALTH_INTERVAL` | `Duration` (seconds) | `15` | No | Health probe interval. |
| `FAILOVER_FAILURE_THRESHOLD` | `u32` | `3` | No | Consecutive failures before switching. |
| `FAILOVER_RECOVERY_THRESHOLD` | `u32` | `2` | No | Consecutive successes before switching back. |
| `FAILOVER_TIMEOUT` | `Duration` (seconds) | `5` | No | Per-probe timeout. |

## Deprecated settings

The following variables are still read by `src/config.rs` for backwards compatibility but are deprecated. They will be removed in a future release.

| Variable | Type | Default | Required | Replacement | Notes |
| --- | --- | --- | --- | --- | --- |
| `DB_URL` | `String` | — | No | `DATABASE_URL` | Legacy alias; used only when `DATABASE_URL` is unset. |
| `REDIS_HOST` | `String` | — | No | `REDIS_URL` | Legacy host-only setting; combined with `REDIS_PORT`. |
| `REDIS_PORT` | `u16` | `6379` | No | `REDIS_URL` | Legacy port setting. |
| `STELLAR_HORIZON_URL` | `String` | — | No | `HORIZON_URL` | Legacy alias. |
| `SECRET_KEY` | `String` | — | No | `JWT_SECRET` | Legacy alias. |
| `ENABLE_METRICS` | `bool` | — | No | `METRICS_ENABLED` | Legacy alias. |
| `LOG_JSON` | `bool` | — | No | `LOG_FORMAT` | Legacy toggle; `true` maps to `json`, `false` to `pretty`. |

## Cross-check against `.env.example.failover`

`.env.example.failover` documents only a subset of the variables above. The following variables read in `src/config.rs` are **missing** from `.env.example.failover` and should be added there (or documented as intentionally omitted):

- `APP_ENV`
- `APP_NAME`
- `HOST`
- `PORT`
- `LOG_LEVEL`
- `LOG_FORMAT`
- `RUST_LOG`
- `DATABASE_MAX_CONNECTIONS`
- `DATABASE_MIN_CONNECTIONS`
- `DATABASE_CONNECT_TIMEOUT`
- `DATABASE_IDLE_TIMEOUT`
- `DATABASE_MAX_LIFETIME`
- `DATABASE_SSL_MODE`
- `RUN_MIGRATIONS`
- `REDIS_URL`
- `REDIS_POOL_SIZE`
- `REDIS_CONNECT_TIMEOUT`
- `CACHE_TTL`
- `STELLAR_NETWORK`
- `HORIZON_URL`
- `HORIZON_TIMEOUT`
- `HORIZON_RETRY_ATTEMPTS`
- `HORIZON_RETRY_BACKOFF`
- `STELLAR_PASSPHRASE`
- `SOROBAN_RPC_URL`
- `SOROBAN_RPC_TIMEOUT`
- `JWT_SECRET`
- `JWT_EXPIRY`
- `JWT_REFRESH_EXPIRY`
- `JWT_ISSUER`
- `JWT_AUDIENCE`
- `API_KEY_HEADER`
- `CORS_ALLOWED_ORIGINS`
- `RATE_LIMIT_REQUESTS`
- `RATE_LIMIT_WINDOW`
- `TRUST_PROXY_HEADERS`
- `METRICS_ENABLED`
- `METRICS_PATH`
- `TRACING_ENABLED`
- `OTEL_EXPORTER_OTLP_ENDPOINT`
- `OTEL_SERVICE_NAME`
- `HEALTH_CHECK_PATH`
- `WORKER_ENABLED`
- `WORKER_CONCURRENCY`
- `WORKER_POLL_INTERVAL`
- `JOB_MAX_ATTEMPTS`
- `JOB_RETENTION`
- `FAILOVER_HEALTH_INTERVAL`
- `FAILOVER_FAILURE_THRESHOLD`
- `FAILOVER_RECOVERY_THRESHOLD`
- `FAILOVER_TIMEOUT`
- `DB_URL` (deprecated)
- `REDIS_HOST` (deprecated)
- `REDIS_PORT` (deprecated)
- `STELLAR_HORIZON_URL` (deprecated)
- `SECRET_KEY` (deprecated)
- `ENABLE_METRICS` (deprecated)
- `LOG_JSON` (deprecated)

Variables present in `.env.example.failover` that are covered above include `DATABASE_URL`, `FAILOVER_ENABLED`, `FAILOVER_PRIMARY_URL`, and `FAILOVER_SECONDARY_URL`.

## Related documentation

- [Deployment](./deployment.md)
- [Setup](./setup.md)
- `.env.example.failover`, `.env.development`, `.env.production` — example environment files (partial subsets of this reference).