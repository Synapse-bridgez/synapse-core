# Circuit Breaker for Stellar Horizon

## Overview

The Stellar Horizon client now includes a circuit breaker pattern to protect the system from cascading failures when the Horizon API is down or experiencing issues.

## How It Works

The circuit breaker has three states:

1. **Closed** (Normal): Requests pass through to Horizon API
2. **Open** (Fail Fast): Requests are immediately rejected without calling the API
3. **Half-Open** (Probing): After a timeout, the circuit allows test requests to check if the service has recovered

## Configuration

### Default Configuration

```rust
let client = HorizonClient::new("https://horizon-testnet.stellar.org".to_string());
```

Default settings:
- **Failure Threshold**: 3 consecutive failures
- **Reset Timeout**: 60-120 seconds (with jitter)

### Custom Configuration

```rust
let client = HorizonClient::with_circuit_breaker(
    "https://horizon-testnet.stellar.org".to_string(),
    5,    // failure_threshold: number of consecutive failures before opening
    30,   // reset_timeout_secs: seconds to wait before attempting recovery
);
```

## Usage

The circuit breaker is transparent to the caller:

```rust
match client.get_account(address).await {
    Ok(account) => {
        // Handle successful response
    },
    Err(HorizonError::CircuitBreakerOpen(msg)) => {
        // Circuit breaker is open - Horizon is likely down
        // Return 503 Service Unavailable or retry later
    },
    Err(HorizonError::RequestError(e)) => {
        // Network or HTTP error
    },
    Err(HorizonError::AccountNotFound(addr)) => {
        // Account doesn't exist
    },
    Err(e) => {
        // Other errors
    }
}
```

## Monitoring

Check the circuit breaker state:

```rust
let state = client.circuit_state();
// Returns: "closed" or "open"
```

This can be exposed via metrics or health check endpoints.

## Benefits

1. **Prevents Resource Exhaustion**: Worker threads don't pile up waiting for timeouts
2. **Fast Failure**: Immediate rejection when the service is known to be down
3. **Automatic Recovery**: Automatically probes for service recovery
4. **Configurable**: Adjust thresholds based on your requirements

## Implementation Details

- Uses the `failsafe` crate for circuit breaker logic
- Failure policy: Consecutive failures (not percentage-based)
- Backoff strategy: Equal jittered (prevents thundering herd)
- Thread-safe: Can be cloned and shared across async tasks

## Testing

Run the circuit breaker tests:

```bash
cargo test --bin synapse-core stellar::client::tests::test_circuit_breaker
```

## Future Enhancements

- Expose circuit breaker metrics via Prometheus (see Issue #14)
- Add circuit breaker state to `/health` endpoint
- Configurable failure policies (e.g., percentage-based)
- Per-endpoint circuit breakers for fine-grained control

## Redis-backed breaker and the half-open probe

`src/services/circuit_breaker.rs` contains a separate, generic `CircuitBreaker` that wraps any async call with `call()`. It keeps its state in memory and persists it to Redis (key `cb:state:<service_name>`) when it opens, so a restart does not forget that a dependency is down. It is built with a service name, a Redis client, a failure threshold and a reset timeout.

### State transitions

| From      | Event                                              | To        |
| --------- | -------------------------------------------------- | --------- |
| Closed    | A call fails and the failure count reaches the threshold | Open |
| Open      | A call arrives before `reset_timeout` has elapsed  | Open (the call is rejected with `CircuitBreakerError::Open` and `f` is not run) |
| Open      | A call arrives after `reset_timeout` has elapsed   | Half-Open (that call runs as the probe) |
| Half-Open | The probe succeeds                                 | Closed (failure count, `opened_at` and `last_error` are cleared) |
| Half-Open | The probe fails                                    | Open (`opened_at` is reset, so a new `reset_timeout` starts) |

When the breaker is open (or re-opened after a failed half-open probe), the
returned error includes the last triggering failure message. The breaker also
stores `last_error` and `opened_at` in its in-memory state (and persisted Redis
state) so operators can see why the circuit opened.

### How the probe works

- There is no separate probe request. The first call that arrives after the reset timeout moves the breaker to Half-Open and is executed as the probe.
- The failure count is not cleared when entering Half-Open, so it is still at or above the threshold. Any failure of the probe therefore re-opens the breaker immediately and writes the new state to Redis.
- The breaker does not limit concurrency in Half-Open: calls that arrive while the probe is in flight also run. Their results update the same state, and the last result to finish decides whether the breaker ends up Closed or Open.
- The persisted state expires after `reset_timeout` seconds, so a stale Open record is dropped on its own after a restart.
- `load_from_redis()` restores a persisted state; call it at startup if the state should survive restarts.
- `get_state()` returns a snapshot (`state`, `opened_at`, `failure_count`, `last_error`) for health checks and metrics.

- Failure threshold: 5 consecutive failures
- Reset timeout: 60 seconds
- Backoff strategy: Exponential (10s to 60s)

### Custom Configuration

```rust
use std::time::Duration;

let client = HorizonClient::with_circuit_breaker_config(
    "https://horizon-testnet.stellar.org".to_string(),
    3,                              // failure_threshold: open after 3 failures
    Duration::from_secs(30),        // reset_timeout: try again after 30s
);
```

## Error Handling

When the circuit breaker is open, API calls return:

```rust
Err(HorizonError::CircuitBreakerOpen)
```

This allows the application to:
- Return appropriate error responses to users
- Implement fallback logic
- Avoid wasting resources on doomed requests

## Implementation Details

- Uses the `failsafe` crate for circuit breaker logic
- Wraps all `HorizonClient` API calls automatically
- Thread-safe and can be cloned across async tasks
- Consecutive failures policy: opens after N consecutive failures
- Exponential backoff: gradually increases wait time between retry attempts

## Future Enhancements

- Expose circuit breaker state via metrics endpoint (see Issue #14)
- Add configurable failure predicates (e.g., only count 5xx errors)
- Implement custom instrumentation for logging state transitions
>>>>>>> refs/remotes/origin/feature/issue-18-circuit-breaker

### Error contract for callers of the Redis-backed breaker

`CircuitBreaker::call` returns:

| Situation | Result |
|-----------|--------|
| Breaker closed, call succeeds | `Ok(value)` |
| Breaker closed, call fails | the call's own error, unchanged |
| Breaker open, reset timeout not elapsed | `CircuitBreakerError::Open` (the call is not made) |
| Half-open probe fails | `CircuitBreakerError::ProbeFailed`, with the probe's error as its `source()` |

A failed half-open probe is still recorded and re-opens the breaker exactly as before; only the error returned changes. Callers can downcast to `CircuitBreakerError` to tell "the breaker is open" apart from "the downstream failed", and walk `source()` on `ProbeFailed` for the downstream cause.

### Observability

The generic Redis-backed breaker emits the `circuit_breaker_opened_total` counter (registered in `src/metrics.rs`) each time it transitions into the `Open` state. The metric is labeled with `breaker_name` (the `service_name` passed to the constructor) so dashboards can break down trips by dependency. It is incremented exactly once per `Closed -> Open` or `HalfOpen -> Open` transition (not on repeated calls while already open).
