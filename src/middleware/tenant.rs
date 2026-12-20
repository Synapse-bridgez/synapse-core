use axum::{body::Body, http::Request, middleware::Next, response::Response};
use uuid::Uuid;

/// Maximum number of characters of the raw tenant header value that will be
/// recorded in request extensions for logging purposes.
const MAX_TENANT_HEADER_LOG_LEN: usize = 64;

/// Placeholder used when no tenant header is present on a rejected request.
const UNKNOWN_TENANT_PLACEHOLDER: &str = "unknown";

/// Request extension carrying the (sanitized) raw tenant header value for
/// requests that were rejected before tenant resolution.
///
/// The request logger reads this extension so that failures occurring before a
/// tenant is resolved can still be correlated to a tenant.
#[derive(Debug, Clone)]
pub struct RejectedTenantHeader(pub String);

/// Returns true when the value looks like a secret (e.g. a bearer token, an API
/// key, or a JWT) and therefore must not be logged in full.
fn looks_like_secret(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("bearer ")
        || lower.starts_with("basic ")
        || lower.starts_with("token ")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("apikey")
        || lower.contains("api_key")
    {
        return true;
    }

    // JWTs have three dot-separated segments and are typically long.
    let segments: Vec<&str> = value.split('.').collect();
    if segments.len() == 3 && value.len() >= 32 {
        return true;
    }

    // Long opaque values are likely tokens/keys.
    value.len() > MAX_TENANT_HEADER_LOG_LEN
}

/// Sanitize a raw tenant header value so it is safe to record in logs.
///
/// - Absent/empty values become the `unknown` placeholder.
/// - Secret-like values are redacted entirely.
/// - All other values are truncated to a safe length.
fn sanitize_tenant_header(value: Option<&str>) -> String {
    let raw = match value {
        Some(v) if !v.trim().is_empty() => v.trim(),
        _ => return UNKNOWN_TENANT_PLACEHOLDER.to_string(),
    };

    if looks_like_secret(raw) {
        return "[redacted]".to_string();
    }

    if raw.chars().count() > MAX_TENANT_HEADER_LOG_LEN {
        let truncated: String = raw.chars().take(MAX_TENANT_HEADER_LOG_LEN).collect();
        format!("{truncated}...")
    } else {
        raw.to_string()
    }
}

/// Middleware that extracts tenant context from the request and stores it in extensions.
/// The context is then available to handlers and can be used to establish database sessions.
///
/// This middleware runs after auth and expects TenantContext to already be extracted
/// by the router layer (via FromRequestParts).
pub async fn tenant_context_middleware(req: Request<Body>, next: Next<Body>) -> Response {
    // TenantContext is extracted by handlers via FromRequestParts, not here.
    // This middleware is a placeholder for future cross-cutting concerns like:
    // - Logging tenant_id with all requests
    // - Enforcing tenant-specific rate limits
    // - Auditing tenant operations
    next.run(req).await
}

/// Attach the sanitized raw tenant header value to the request extensions so
/// that the request logger can include it when the request is rejected before
/// tenant resolution.
pub fn attach_rejected_tenant_header(req: &mut Request<Body>) {
    let raw = req
        .headers()
        .get("x-tenant-id")
        .and_then(|v| v.to_str().ok());
    let sanitized = sanitize_tenant_header(raw);
    req.extensions_mut().insert(RejectedTenantHeader(sanitized));
}

/// Extract tenant_id from request for use in database queries.
/// Returns None if tenant context is not available (fail-closed).
pub fn get_tenant_id_from_request(req: &Request<Body>) -> Option<Uuid> {
    // Tenant context is set by upstream middleware and stored in request extensions.
    // Fail-closed: return None when no tenant context is present.
    req.extensions().get::<Uuid>().copied()
}

/// Resolve the tenant id for a request.
///
/// Resolution order (see `docs/tenant-rls-request-path.md`):
/// 1. The tenant claim carried by the authenticated token.
/// 2. If the token carries no tenant claim, the request is rejected with the
///    existing unauthorized error (401). The client-supplied tenant header is
///    never used as a source of truth.
/// 3. If the token carries a tenant claim and a tenant header is also present,
///    the two must match; a mismatch is rejected with the unauthorized error.
pub fn resolve_tenant_id(
    token_tenant_claim: Option<Uuid>,
    header_tenant_id: Option<Uuid>,
) -> Result<Uuid, TenantResolutionError> {
    let claim = match token_tenant_claim {
        Some(claim) => claim,
        None => return Err(TenantResolutionError::MissingTenantClaim),
    };

    if let Some(header_id) = header_tenant_id {
        if header_id != claim {
            return Err(TenantResolutionError::TenantMismatch);
        }
    }

    Ok(claim)
}

/// Errors returned while resolving the tenant id for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TenantResolutionError {
    /// The authenticated token carried no tenant claim.
    MissingTenantClaim,
    /// The tenant claim and the tenant header disagreed.
    TenantMismatch,
}

impl TenantResolutionError {
    /// HTTP status code associated with this error.
    pub fn status_code(&self) -> u16 {
        match self {
            TenantResolutionError::MissingTenantClaim | TenantResolutionError::TenantMismatch => {
                401
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_request_with_header_but_no_claim() {
        let header_tenant = Uuid::new_v4();

        let result = resolve_tenant_id(None, Some(header_tenant));

        assert_eq!(result, Err(TenantResolutionError::MissingTenantClaim));
        assert_eq!(result.unwrap_err().status_code(), 401);
    }

    #[test]
    fn rejects_request_with_no_claim_and_no_header() {
        let result = resolve_tenant_id(None, None);

        assert_eq!(result, Err(TenantResolutionError::MissingTenantClaim));
        assert_eq!(result.unwrap_err().status_code(), 401);
    }

    #[test]
    fn accepts_claim_without_header() {
        let claim = Uuid::new_v4();

        let result = resolve_tenant_id(Some(claim), None);

        assert_eq!(result, Ok(claim));
    }

    #[test]
    fn accepts_claim_matching_header() {
        let claim = Uuid::new_v4();

        let result = resolve_tenant_id(Some(claim), Some(claim));

        assert_eq!(result, Ok(claim));
    }

    #[test]
    fn rejects_claim_mismatching_header() {
        let claim = Uuid::new_v4();
        let header_tenant = Uuid::new_v4();

        let result = resolve_tenant_id(Some(claim), Some(header_tenant));

        assert_eq!(result, Err(TenantResolutionError::TenantMismatch));
        assert_eq!(result.unwrap_err().status_code(), 401);
    }
}