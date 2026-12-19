//! Secure health check logic with input validation, response redaction, and call-frequency caching.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use utoipa::ToSchema;

/// Configuration for health check caching and rate limiting.
#[derive(Debug, Clone)]
pub struct HealthCheckConfig {
    /// Cache duration for health check results (in seconds).
    pub cache_duration_secs: u64,
    /// Maximum number of health checks per interval before caching is applied.
    pub max_uncached_checks_per_interval: u32,
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            cache_duration_secs: 5,
            max_uncached_checks_per_interval: 2,
        }
    }
}

/// Cached health check result.
#[derive(Debug, Clone)]
struct CachedHealth {
    result: HealthCheckResult,
    cached_at: Instant,
}

impl CachedHealth {
    fn is_expired(&self, config: &HealthCheckConfig) -> bool {
        self.cached_at.elapsed() > Duration::from_secs(config.cache_duration_secs)
    }
}

/// Result of a health check, with sensitive values redacted.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthCheckResult {
    pub status: String,
    pub timestamp: u64,
    pub components: HealthComponents,
}

/// Individual health components (sensitive values redacted).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthComponents {
    pub database: ComponentStatus,
    pub telemetry_export: ComponentStatus,
    pub message_queue: ComponentStatus,
}

/// Status of a single component.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ComponentStatus {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ComponentStatus {
    pub fn healthy() -> Self {
        Self {
            status: "healthy".to_string(),
            message: None,
            detail: None,
        }
    }

    pub fn unhealthy(msg: impl Into<String>) -> Self {
        Self {
            status: "unhealthy".to_string(),
            message: Some(msg.into()),
            detail: None,
        }
    }

    /// Build an unhealthy status that records the dependency name and a
    /// sanitized short error message describing why the probe failed.
    pub fn unhealthy_with_detail(
        dependency: &str,
        err: impl std::fmt::Display,
    ) -> Self {
        let detail = format!("{}: {}", dependency, sanitize_error(&err.to_string()));
        Self {
            status: "unhealthy".to_string(),
            message: Some(format!("{} probe failed", dependency)),
            detail: Some(detail),
        }
    }
}

/// Sanitize an error message so it can be safely returned to clients.
///
/// Removes connection strings, credentials, and other sensitive values while
/// keeping a short, human-readable description of the failure.
fn sanitize_error(raw: &str) -> String {
    // Strip anything that looks like a URL/connection string (scheme://...)
    let mut cleaned = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ':' && chars.peek() == Some(&'/') {
            // Skip the rest of the URL-like token (until whitespace or end)
            while let Some(&next) = chars.peek() {
                if next.is_whitespace() {
                    break;
                }
                chars.next();
            }
            cleaned.push_str("[redacted]");
        } else {
            cleaned.push(c);
        }
    }

    // Redact common credential markers (key=value style)
    let sensitive_keys = [
        "password",
        "passwd",
        "secret",
        "token",
        "credential",
        "credentials",
        "apikey",
        "api_key",
        "user",
        "username",
    ];
    let lower = cleaned.to_lowercase();
    let mut redacted = cleaned.clone();
    for key in sensitive_keys {
        if let Some(idx) = lower.find(key) {
            // Find the end of the token containing this key
            let end = cleaned[idx..]
                .find(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .map(|off| idx + off)
                .unwrap_or(cleaned.len());
            redacted.replace_range(idx..end, "[redacted]");
        }
    }

    // Collapse whitespace and truncate to a short message
    let collapsed: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    const MAX_LEN: usize = 200;
    if collapsed.chars().count() > MAX_LEN {
        let truncated: String = collapsed.chars().take(MAX_LEN).collect();
        format!("{}...", truncated)
    } else {
        collapsed
    }
}

/// Manager for secure health checks with caching and rate limiting.
pub struct HealthCheckManager {
    config: HealthCheckConfig,
    cached_result: Arc<RwLock<Option<CachedHealth>>>,
    check_count: Arc<RwLock<u32>>,
    check_interval_start: Arc<RwLock<Instant>>,
}

impl HealthCheckManager {
    /// Create a new health check manager with default configuration.
    pub fn new() -> Self {
        Self::with_config(HealthCheckConfig::default())
    }

    /// Create a new health check manager with custom configuration.
    pub fn with_config(config: HealthCheckConfig) -> Self {
        Self {
            config,
            cached_result: Arc::new(RwLock::new(None)),
            check_count: Arc::new(RwLock::new(0)),
            check_interval_start: Arc::new(RwLock::new(Instant::now())),
        }
    }

    /// Validate health check request (ensure parameters are non-empty and well-formed).
    fn validate_request(&self, check_type: &str) -> Result<(), String> {
        if check_type.is_empty() {
            return Err("Health check type cannot be empty".to_string());
        }

        if check_type.len() > 256 {
            return Err("Health check type exceeds maximum length".to_string());
        }

        // Ensure check_type contains only alphanumeric characters and underscores
        if !check_type.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Err("Health check type contains invalid characters".to_string());
        }

        Ok(())
    }

    /// Check if we need to reset the check interval counter.
    async fn check_and_reset_interval(&self) {
        let mut interval_start = self.check_interval_start.write().await;
        if interval_start.elapsed() > Duration::from_secs(self.config.cache_duration_secs) {
            *interval_start = Instant::now();
            *self.check_count.write().await = 0;
        }
    }

    /// Perform a health check with caching and rate limiting.
    pub async fn check(&self, check_type: &str) -> Result<HealthCheckResult, String> {
        // Validate input
        self.validate_request(check_type)?;

        // Check if we have a cached result and haven't exceeded rate limit
        self.check_and_reset_interval().await;

        let cached = self.cached_result.read().await;
        if let Some(cached_health) = cached.as_ref() {
            if !cached_health.is_expired(&self.config) {
                return Ok(cached_health.result.clone());
            }
        }
        drop(cached);

        // Check if we should return cached result due to rate limiting
        let mut check_count = self.check_count.write().await;
        *check_count += 1;

        if *check_count > self.config.max_uncached_checks_per_interval {
            // Return cached result if available, even if expired
            let cached = self.cached_result.read().await;
            if let Some(cached_health) = cached.as_ref() {
                return Ok(cached_health.result.clone());
            }
        }
        drop(check_count);

        // Perform actual health check
        let result = self.perform_health_check().await?;

        // Cache the result
        let mut cache = self.cached_result.write().await;
        *cache = Some(CachedHealth {
            result: result.clone(),
            cached_at: Instant::now(),
        });

        Ok(result)
    }

    /// Internal implementation of health check logic (should be implemented by callers).
    async fn perform_health_check(&self) -> Result<HealthCheckResult, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "Failed to get current timestamp".to_string())?
            .as_millis() as u64;

        let database = self.probe_dependency("database", || async { Ok(()) }).await;
        let telemetry_export = self
            .probe_dependency("telemetry_export", || async { Ok(()) })
            .await;
        let message_queue = self
            .probe_dependency("message_queue", || async { Ok(()) })
            .await;

        let overall_healthy = database.status == "healthy"
            && telemetry_export.status == "healthy"
            && message_queue.status == "healthy";

        Ok(HealthCheckResult {
            status: if overall_healthy {
                "healthy".to_string()
            } else {
                "unhealthy".to_string()
            },
            timestamp: now,
            components: HealthComponents {
                database,
                telemetry_export,
                message_queue,
            },
        })
    }

    /// Run a dependency probe, capturing the underlying error on failure so it
    /// can be surfaced (sanitized) in the unhealthy component status.
    async fn probe_dependency<F, Fut, E>(
        &self,
        dependency: &str,
        probe: F,
    ) -> ComponentStatus
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), E>>,
        E: std::fmt::Display,
    {
        match probe().await {
            Ok(()) => ComponentStatus::healthy(),
            Err(err) => ComponentStatus::unhealthy_with_detail(dependency, err),
        }
    }
}

impl Default for HealthCheckManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_valid_health_check() {
        let manager = HealthCheckManager::new();
        let result = manager.check("database").await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap().status, "healthy");
    }

    #[tokio::test]
    async fn test_sensitive_values_not_in_response() {
        let manager = HealthCheckManager::new();
        let result = manager.check("database").await.unwrap();
        let json = serde_json::to_string(&result).unwrap();

        // Ensure sensitive values are not exposed
        assert!(!json.contains("endpoint"));
        assert!(!json.contains("credentials"));
        assert!(!json.contains("password"));
    }

    #[tokio::test]
    async fn test_rapid_calls_return_cached_result() {
        let manager = HealthCheckManager::new();

        let result1 = manager.check("database").await.unwrap();
        let timestamp1 = result1.timestamp;

        tokio::time::sleep(Duration::from_millis(10)).await;

        let result2 = manager.check("database").await.unwrap();
        let timestamp2 = result2.timestamp;

        // Timestamps should be identical due to caching
        assert_eq!(timestamp1, timestamp2);
    }

    #[tokio::test]
    async fn test_invalid_empty_check_type() {
        let manager = HealthCheckManager::new();
        let result = manager.check("").await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("cannot be empty"));
    }

    #[tokio::test]
    async fn test_invalid_check_type_too_long() {
        let manager = HealthCheckManager::new();
        let long_type = "a".repeat(300);
        let result = manager.check(&long_type).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("exceeds maximum length"));
    }

    #[tokio::test]
    async fn test_invalid_check_type_special_chars() {
        let manager = HealthCheckManager::new();
        let result = manager.check("database@!$%").await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("invalid characters"));
    }

    #[tokio::test]
    async fn test_failing_probe_includes_dependency_and_error_detail() {
        let manager = HealthCheckManager::new();
        let status = manager
            .probe_dependency("database", || async {
                Err::<(), &str>("connection refused")
            })
            .await;

        assert_eq!(status.status, "unhealthy");
        let detail = status.detail.expect("detail should be present");
        assert!(detail.contains("database"));
        assert!(detail.contains("connection refused"));
    }

    #[tokio::test]
    async fn test_failing_probe_redacts_credentials() {
        let manager = HealthCheckManager::new();
        let status = manager
            .probe_dependency("database", || async {
                Err::<(), &str>(
                    "failed to connect to postgres://user:password@db.internal:5432/app",
                )
            })
            .await;

        let detail = status.detail.expect("detail should be present");
        assert!(detail.contains("database"));
        assert!(!detail.contains("password"));
        assert!(!detail.contains("postgres://"));
    }
}
