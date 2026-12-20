# Database Reconnection Logic

This document explains the database reconnection and retry strategy used by the Database module.

## Goal

Provide a secure and predictable strategy for recovering from transient PostgreSQL failures without leaking sensitive details or retrying permanent errors.

## Retry and Reconnection Strategy

The database layer relies on `sqlx` for connection pooling and query execution. Transient failures are handled explicitly using the retry utility in `src/utils/retry.rs`.

### Transient error classification

The helper `crate::utils::retry::is_transient_db_error` marks the following cases as retryable:

- `sqlx::Error::Io(_)`
- `sqlx::Error::PoolTimedOut`
- PostgreSQL connection errors such as `connection reset`, `could not connect`, and recognized SQLSTATE codes
- Deadlock (`40P01`) and serialization failure (`40001`)

Permanent errors such as `RowNotFound` or `PoolClosed` are not retried.

### Exponential backoff

`crate::utils::retry::retry_with_backoff` provides:

- configurable `max_retries`
- base delay in milliseconds
- exponential backoff with a jitter window
- a hard cap at 10 seconds per retry
- retry metrics emitted via tracing

This lets database queries recover from brief outages or connection hiccups while preventing hot loops.

## Connection Pool Behavior

The Database module provides pooled connections via `src/db/mod.rs` and `src/db/pool_manager.rs`.

### Pool creation

- `create_pool` builds a PostgreSQL pool with statement timeout and idle timeout configured from application settings.
- Each connection is warmed up with `SELECT 1` during startup.
- The warm-up step is intentionally fail-open: failures are logged but do not make pool creation brittle.
- When reconnection attempts are exhausted, the returned error includes the last attempt's underlying cause (via the error source chain or formatted message) so failures can be diagnosed from logs. Connection strings and credentials are never included in that error.

### Statement timeouts

- Read-tier queries use shorter timeouts.
- Write-tier queries use longer, but bounded timeouts.
- Timeouts are enforced at query execution, and timed-out connections are dropped to prevent slow queries from monopolizing the pool.

## Security Guidance

- Never log raw connection strings.
- Log only the query label, timeout tier, and retry metadata when a retry occurs.
- Sensitive values such as tokens, passwords, or tenant secrets must never appear in retry diagnostics.
- Enforce tenant context using `queries::set_tenant_context` so PostgreSQL row-level security remains effective.

## Usage

When writing new database code:

- Prefer `with_timeout(QueryTier::Read, ..., ...)` for SELECT queries.
- Prefer `with_timeout(QueryTier::Write, ..., ...)` for INSERT/UPDATE/DELETE operations.
- Use `crate::utils::retry::retry_with_backoff` for operations that may hit transient connection or serialization failures.
- Keep retry counts conservative and avoid retrying non-idempotent operations without explicit safeguards.

## Related Files

- `src/db/mod.rs`
- `src/db/queries.rs`
- `src/utils/retry.rs`

## Which failures are retried (telemetry exporter)

`ReconnectionManager::run_with_retry` (in `src/telemetry/reconnection.rs`) retries only failures that can succeed later: transport errors and 5xx responses. A 4xx response (for example `401` or `403`) is returned at once as `ExportFailure::Status { status, body }`, so the error text carries the status code and body. A 4xx does not count toward `max_failures` and does not advance the backoff, because a retry cannot fix a bad credential or request. The backoff schedule itself is unchanged.

### Exhaustion logging

When the retry loop gives up after exhausting its attempts, an `error`-level log line is emitted that includes:

- `attempts`: the number of attempts actually made
- `max_attempts`: the configured maximum number of attempts
- `last_error`: the message of the last error encountered

These fields make it possible to tell from logs whether the reconnection loop ran at all and why it ultimately failed.
