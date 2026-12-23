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

    /// Build a degraded status for a dependency whose probe timed out. A
    /// timeout means the dependency is unreachable, so it must not be reported
    /// as healthy; it is surfaced as degraded so the overall health response
    /// reflects the failure.
    pub fn degraded(
        dependency: &str,
        severity: DependencySeverity,
        error: impl Into<String>,
    ) -> Self {
        let error = error.into();
        let detail = format!("{}: {}", dependency, sanitize_error(&error));
        DependencyStatus::Unhealthy {
            status: "degraded".to_string(),
            severity,
            error,
            detail: Some(detail),
        }
    }

    /// Whether this dependency is reported as healthy.
    pub fn is_healthy(&self) -> bool {
        matches!(self, DependencyStatus::Healthy { .. })
    }

    /// Whether this dependency is reported as degraded (for example, a probe
    /// that timed out).
    pub fn is_degraded(&self) -> bool {
        matches!(self, DependencyStatus::Unhealthy { status, .. } if status == "degraded")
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

/// Run a dependency probe with a timeout. A probe that does not answer within
/// the timeout is classified as degraded rather than healthy so the health
/// endpoint does not report a false green while a dependency is unreachable.
pub async fn run_probe_with_timeout(
    dependency: &str,
    severity: DependencySeverity,
    probe: impl std::future::Future<Output = DependencyStatus>,
    probe_timeout: Duration,
) -> DependencyStatus {
    match timeout(probe_timeout, probe).await {
        Ok(status) => status,
        Err(_) => DependencyStatus::degraded(
            dependency,
            severity,
            format!("probe timed out after {}ms", probe_timeout.as_millis()),
        ),
    }
}

/// Map an overall health status string to the HTTP status code the health
/// endpoint should return. Degraded and unhealthy responses must not be 200.
pub fn health_status_code(status: &str) -> u16 {
    match status {
        "healthy" | "ok" => 200,
        "degraded" => 503,
        _ => 503,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NeverRespondingProbe;

    #[async_trait]
    impl DependencyChecker for NeverRespondingProbe {
        async fn check(&self) -> DependencyStatus {
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    #[tokio::test]
    async fn timed_out_probe_is_degraded() {
        let probe = NeverRespondingProbe;
        let status = run_probe_with_timeout(
            "postgres",
            DependencySeverity::Critical,
            probe.check(),
            Duration::from_millis(10),
        )
        .await;

        assert!(status.is_degraded(), "timed-out probe must be degraded");
        assert!(!status.is_healthy(), "timed-out probe must not be healthy");
        assert_ne!(health_status_code("degraded"), 200);
    }
}
