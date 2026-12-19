use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::time::timeout;

/// Severity level for a dependency
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DependencySeverity {
    /// Critical dependency - if unhealthy, the overall service is unhealthy
    Critical,
    /// Non-critical dependency - if unhealthy, the service is degraded
    NonCritical,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub uptime_seconds: u64,
    pub db_latency_ms: Option<u64>,
    pub dependencies: HashMap<String, DependencyStatus>,
}

impl HealthResponse {
    /// Render the health response as a JSON body for assistive tools.
    ///
    /// The JSON includes a top-level `status` field and a `checks` map so
    /// screen readers and other clients can parse the overall state.
    pub fn to_json(&self) -> String {
        let checks: HashMap<&String, &DependencyStatus> = self.dependencies.iter().collect();
        let payload = serde_json::json!({
            "status": self.status,
            "version": self.version,
            "uptime_seconds": self.uptime_seconds,
            "checks": checks,
        });
        payload.to_string()
    }

    /// Render the health response as a plain-text fallback.
    pub fn to_plain_text(&self) -> String {
        format!(
            "status: {}\nversion: {}\nuptime_seconds: {}\n",
            self.status, self.version, self.uptime_seconds
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DependencyStatus {
    Healthy {
        status: String,
        severity: DependencySeverity,
        latency_ms: u64,
    },
    Unhealthy {
        status: String,
        severity: DependencySeverity,
        error: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

impl DependencyStatus {
    /// Build an unhealthy status with a sanitized `detail` string that names the
    /// dependency and carries a short error message without leaking connection
    /// strings or credentials.
    pub fn unhealthy(
        dependency: &str,
        severity: DependencySeverity,
        error: impl Into<String>,
    ) -> Self {
        let error = error.into();
        let detail = format!("{}: {}", dependency, sanitize_error(&error));
        DependencyStatus::Unhealthy {
            status: "unhealthy".to_string(),
            severity,
            error,
            detail: Some(detail),
        }
    }
}

/// Strip credentials and connection strings from an error message so it is
/// safe to expose in a health response body.
fn sanitize_error(error: &str) -> String {
    let mut message = error.to_string();

    // Redact anything that looks like a URL with embedded credentials.
    if let Some(start) = message.find("://") {
        let scheme_start = message[..start]
            .rfind(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            .map(|i| i + 1)
            .unwrap_or(0);
        let end = message[start + 3..]
            .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            .map(|i| start + 3 + i)
            .unwrap_or(message.len());
        message.replace_range(scheme_start..end, "<redacted>");
    }

    // Redact common credential key/value patterns.
    for key in ["password", "passwd", "secret", "token", "apikey", "api_key"] {
        let lower = message.to_lowercase();
        if let Some(idx) = lower.find(key) {
            let after = idx + key.len();
            let rest = &message[after..];
            if let Some(eq) = rest.find('=') {
                let value_start = after + eq + 1;
                let value_end = message[value_start..]
                    .find(|c: char| c.is_whitespace() || c == '&' || c == ';' || c == ',')
                    .map(|i| value_start + i)
                    .unwrap_or(message.len());
                message.replace_range(value_start..value_end, "<redacted>");
            }
        }
    }

    // Keep the detail short.
    const MAX_LEN: usize = 200;
    if message.len() > MAX_LEN {
        message.truncate(MAX_LEN);
        message.push_str("...");
    }

    message
}
=======

/// Health of a single component (for example the database) in the shape every
/// probe endpoint should use: a `status` string and, when the check was timed,
/// a `latency_ms`. Keeping one type here means `/health`, `/ready` and any
/// future probe serialise the same component the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentHealth {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

impl ComponentHealth {
    /// A component that answered its check, optionally with how long it took.
    pub fn ok(latency_ms: Option<u64>) -> Self {
        Self {
            status: "ok".to_string(),
            latency_ms,
        }
    }

    /// A component that did not answer its check.
    pub fn down() -> Self {
        Self {
            status: "down".to_string(),
            latency_ms: None,
        }
    }

    pub fn is_ok(&self) -> bool {
        self.status == "ok"
    }
}

#[async_trait]
pub trait DependencyChecker: Send + Sync {
    async fn check(&self) -> DependencyStatus;
}

pub struct PostgresChecker {
    pool: sqlx::PgPool,
}

impl PostgresChecker {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl DependencyChecker for PostgresChecker {
    async fn check(&self) -> DependencyStatus {
        let start = Instant::now();
        match sqlx::query("SELECT 1").execute(&self.pool).await {
            Ok(_) => DependencyStatus::Healthy {
                status: "healthy".to_string(),
                severity: DependencySeverity::Critical,
                latency_ms: start.elapsed().as_millis() as u64,
            },
            Err(e) => DependencyStatus::unhealthy(
                "postgres",
                DependencySeverity::Critical,
                e.to_string(),
            ),
        }
    }
}

pub struct RedisChecker {
    url: String,
    circuit_state: Option<String>,
}

impl RedisChecker {
    pub fn new(url: String) -> Self {
        Self {
            url,
            circuit_state: None,
        }
    }

    pub fn with_circuit_state(url: String, circuit_state: String) -> Self {
        Self {
            url,
            circuit_state: Some(circuit_state),
        }
    }
}

#[async_trait]
impl DependencyChecker for RedisChecker {
    async fn check(&self) -> DependencyStatus {
        let start = Instant::now();

        // If circuit is open, report immediately without connecting
        if let Some(ref state) = self.circuit_state {
            if state == "open" {
                return DependencyStatus::unhealthy(
                    "redis",
                    DependencySeverity::NonCritical,
                    "Redis circuit breaker is open",
                );
            }
        }

        match redis::Client::open(self.url.as_str()) {
            Ok(client) => match client.get_multiplexed_async_connection().await {
                Ok(mut conn) => {
                    match redis::cmd("PING").query_async::<_, String>(&mut conn).await {
                        Ok(_) => DependencyStatus::Healthy {
                            status: "healthy".to_string(),
                            severity: DependencySeverity::NonCritical,
                            latency_ms: start.elapsed().as_millis() as u64,
                        },
                        Err(e) => DependencyStatus::unhealthy(
                            "redis",
                            DependencySeverity::NonCritical,
                            e.to_string(),
                        ),
                    }
                }
                Err(e) => DependencyStatus::unhealthy(
                    "redis",
                    DependencySeverity::NonCritical,
                    e.to_string(),
                ),
            },
            Err(e) => DependencyStatus::unhealthy(
                "redis",
                DependencySeverity::NonCritical,
                e.to_string(),
            ),
        }
    }
}

pub struct HorizonChecker {
    client: crate::stellar::HorizonClient,
}

impl HorizonChecker {
    pub fn new(client: crate::stellar::HorizonClient) -> Self {
        Self { client }
    }
}

#[async_trait]
impl DependencyChecker for HorizonChecker {
    async fn check(&self) -> DependencyStatus {
        let start = Instant::now();
        let test_account = "GAAZI4TCR3TY5OJHCTJC2A4QM7S4WXZ3XQFTKJBBHKS3HZXBCXQXQXQX";
        match self.client.get_account(test_account).await {
            Ok(_) | Err(crate::stellar::HorizonError::AccountNotFound(_)) => {
                DependencyStatus::Healthy {
                    status: "healthy".to_string(),
                    severity: DependencySeverity::NonCritical,
                    latency_ms: start.elapsed().as_millis() as u64,
                }
            }
            Err(e) => DependencyStatus::unhealthy(
                "horizon",
                DependencySeverity::NonCritical,
                e.to_string(),
            ),
        }
    }
}

/// TTL cache for dependency check results.
///
/// Health probes can be frequent; caching the snapshot for a short window
/// avoids re-running the underlying checks (including the pool statistics
/// query) on every request while keeping the returned fields unchanged.
pub struct HealthCache {
    ttl: Duration,
    snapshot: Mutex<Option<(Instant, HashMap<String, DependencyStatus>)>>,
}

impl HealthCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            snapshot: Mutex::new(None),
        }
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Return the cached dependency snapshot if it is still within the TTL,
    /// otherwise run the checks and store the fresh snapshot.
    pub async fn get_or_refresh<F, Fut>(&self, refresh: F) -> HashMap<String, DependencyStatus>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = HashMap<String, DependencyStatus>>,
    {
        let mut guard = self.snapshot.lock().await;

        if let Some((cached_at, ref cached)) = *guard {
            if cached_at.elapsed() < self.ttl {
                return cached.clone();
            }
        }

        let fresh = refresh().await;
        *guard = Some((Instant::now(), fresh.clone()));
        fresh
    }
}

pub async fn check_health(
    postgres: PostgresChecker,
    redis: RedisChecker,
    horizon: HorizonChecker,
    start_time: Instant,
) -> HealthResponse {
    let timeout_duration = Duration::from_secs(5);

    let (postgres_result, redis_result, horizon_result) = tokio::join!(
        timeout(timeout_duration, postgres.check()),
        timeout(timeout_duration, redis.check()),
        timeout(timeout_duration, horizon.check())
    );

    let mut dependencies = HashMap::new();

    dependencies.insert(
        "postgres".to_string(),
        postgres_result.unwrap_or_else(|_| {
            DependencyStatus::unhealthy("postgres", DependencySeverity::Critical, "timeout")
        }),
    );

    dependencies.insert(
        "redis".to_string(),
        redis_result.unwrap_or_else(|_| {
            DependencyStatus::unhealthy("redis", DependencySeverity::NonCritical, "timeout")
        }),
    );

    dependencies.insert(
        "horizon".to_string(),
        horizon_result.unwrap_or_else(|_| {
            DependencyStatus::unhealthy("horizon", DependencySeverity::NonCritical, "timeout")
        }),
    );

    let db_latency_ms = match dependencies.get("postgres") {
        Some(DependencyStatus::Healthy { latency_ms, .. }) => Some(*latency_ms),
        _ => None,
    };

    let overall_status = determine_overall_status(&dependencies);

    HealthResponse {
        status: overall_status,
        version: "0.1.0".to_string(),
        uptime_seconds: start_time.elapsed().as_secs(),
        db_latency_ms,
        dependencies,
    }
}

fn determine_overall_status(dependencies: &HashMap<String, DependencyStatus>) -> String {
    let mut has_critical_failure = false;
    let mut has_non_critical_failure = false;

    for status in dependencies.values() {
        match status {
            DependencyStatus::Unhealthy { severity, .. } => match severity {
                DependencySeverity::Critical => has_critical_failure = true,
                DependencySeverity::NonCritical => has_non_critical_failure = true,
            },
            DependencyStatus::Healthy { .. } => {}
        }
    }

    if has_critical_failure {
        "unhealthy".to_string()
    } else if has_non_critical_failure {
        "degraded".to_string()
    } else {
        "healthy".to_string()
    }
}

#[cfg(test)]
mod component_health_tests {
    use super::*;

    #[test]
    fn ok_with_latency_serialises_both_fields() {
        let json = serde_json::to_value(ComponentHealth::ok(Some(3))).unwrap();
        assert_eq!(json, serde_json::json!({ "status": "ok", "latency_ms": 3 }));
    }

    #[test]
    fn ok_without_latency_omits_the_field() {
        let json = serde_json::to_value(ComponentHealth::ok(None)).unwrap();
        assert_eq!(json, serde_json::json!({ "status": "ok" }));
    }

    #[test]
    fn down_is_not_ok() {
        let health = ComponentHealth::down();
        assert!(!health.is_ok());
        assert_eq!(health.latency_ms, None);
    }

    #[test]
    fn health_response_includes_db_latency_ms() {
        let mut dependencies = HashMap::new();
        dependencies.insert(
            "postgres".to_string(),
            DependencyStatus::Healthy {
                status: "healthy".to_string(),
                severity: DependencySeverity::Critical,
                latency_ms: 5,
            },
        );
        let resp = HealthResponse {
            status: "healthy".to_string(),
            version: "0.1.0".to_string(),
            uptime_seconds: 1,
            db_latency_ms: Some(5),
            dependencies,
        };
        let json = serde_json::to_value(&resp).unwrap();
        let latency = json.get("db_latency_ms").and_then(|v| v.as_u64());
        assert!(latency.is_some(), "db_latency_ms field should be present");
        assert!(latency.unwrap() <= u64::MAX);
    }
}
