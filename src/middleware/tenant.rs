use axum::{body::Body, http::Request, middleware::Next, response::Response};
use uuid::Uuid;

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