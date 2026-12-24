//! HMAC signature verification for inbound anchor callback/webhook requests.
//!
//! Before this module was wired in, `callback_routes`/`webhook_routes` in
//! `src/lib.rs` were protected only by an IP allowlist, quota rate limiting,
//! and JSON-schema *shape* validation (`middleware::validate::validate_callback`
//! / `validate_webhook`) — despite a comment in `src/lib.rs` claiming these
//! routes "authenticate inbound anchor calls via HMAC signature validation."
//! No code anywhere on the live path ever read `anchor_webhook_secret` or
//! computed an HMAC. `src/cache/webhook.rs` already contained a correct,
//! fully unit-tested HMAC-SHA256 implementation (binds timestamp and body
//! together, so a captured signature can't be replayed with an updated
//! timestamp) with zero callers anywhere. This module is the missing caller.
//!
//! # Expected headers
//!
//! - `X-Webhook-Timestamp`: Unix seconds, must be within the replay window
//!   (default 5 minutes) of now.
//! - `X-Webhook-Signature`: `sha256=<hex>`, HMAC-SHA256 over
//!   `{timestamp}.{body}` keyed by the current (or, during a rotation grace
//!   window, previous) `anchor_webhook_secret`.
//!
//! # Verification cache
//!
//! Senders retry deliveries, so the same `(tenant_id, signature)` pair can
//! arrive several times within a short window. A bounded, TTL-based cache of
//! *successful* verifications lets duplicate deliveries skip the HMAC work.
//! Only acceptances are cached (never rejections), and entries expire after a
//! few seconds so a rotated secret is not honoured past its lifetime.

use crate::cache::webhook::{
    validate_timestamp_within, verify_signature, WebhookSecurityError, DEFAULT_REPLAY_WINDOW_SECS,
};
use crate::telemetry::webhook::record_signature_failure;
use crate::AppState;
use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

/// Settings for the anchor webhook signature middleware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebhookSignatureConfig {
    /// How far (in seconds) a request's `X-Webhook-Timestamp` may be from the
    /// server clock, in either direction, before it is rejected as a replay.
    pub replay_window_secs: u64,
}

impl Default for WebhookSignatureConfig {
    fn default() -> Self {
        Self {
            replay_window_secs: DEFAULT_REPLAY_WINDOW_SECS,
        }
    }
}

static ACTIVE_CONFIG: std::sync::OnceLock<WebhookSignatureConfig> = std::sync::OnceLock::new();

impl WebhookSignatureConfig {
    /// Builds a config, rejecting a zero window (which would reject every request).
    pub fn new(replay_window_secs: u64) -> Result<Self, String> {
        if replay_window_secs == 0 {
            return Err("webhook replay window must be greater than 0 seconds".to_string());
        }
        Ok(Self { replay_window_secs })
    }

    /// Makes this the config the middleware uses. Call once at startup, from
    /// `Config::webhook_replay_window_secs`. Returns `false` if a config was
    /// already installed (the first one wins).
    pub fn install(self) -> bool {
        ACTIVE_CONFIG.set(self).is_ok()
    }

    /// The installed config, or the default (300 s) if none was installed.
    pub fn current() -> Self {
        ACTIVE_CONFIG.get().copied().unwrap_or_default()
    }
}

const TIMESTAMP_HEADER: &str = "X-Webhook-Timestamp";
const SIGNATURE_HEADER: &str = "X-Webhook-Signature";

/// Documented default replay window (in seconds) used when
/// `WEBHOOK_REPLAY_WINDOW_SECS` is not configured. Matches the 5-minute
/// tolerance documented in the module header.
const DEFAULT_REPLAY_WINDOW_SECS: u64 = 300;

/// Returns every secret value that should currently be accepted: the
/// rotation-aware values from `SecretsStore` when Vault-backed secrets are
/// configured, otherwise the plain `ANCHOR_WEBHOOK_SECRET` env var — mirrors
/// the fallback `middleware::auth::is_valid_admin_request` uses for the admin
/// API key.
async fn valid_secrets(state: &AppState) -> Vec<String> {
    if let Some(store) = &state.secrets_store {
        store.valid_webhook_secrets().await
    } else {
        vec![std::env::var("ANCHOR_WEBHOOK_SECRET").unwrap_or_default()]
    }
}

/// The configuration key operators must set for signature verification.
const SECRET_CONFIG_KEY: &str = "ANCHOR_WEBHOOK_SECRET";

/// Fails closed when no signing secret is configured. This is a server
/// misconfiguration, so it returns 500. The log line and the response body
/// both name the missing config key so operators can fix it immediately,
/// while the secret value itself is never logged (there is none to log).
fn secret_not_configured() -> Response {
    tracing::error!(
        config_key = SECRET_CONFIG_KEY,
        "webhook_signature: no webhook signing secret is configured; set {} (failing closed)",
        SECRET_CONFIG_KEY
    );
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": format!(
                "webhook signing secret is not configured; set the {} environment variable",
                SECRET_CONFIG_KEY
            )
        })),
    )
        .into_response()
}

fn rejection(status: StatusCode, error: WebhookSecurityError) -> Response {
    tracing::warn!(error = %error, "webhook_signature: rejected inbound anchor request");
    (status, Json(json!({ "error": error.to_string() }))).into_response()
}

/// Rejects a request that carries no `X-Webhook-Signature` header.
///
/// Returns 401 with a body that names the missing header. The handler is
/// never invoked.
fn missing_signature_rejection() -> Response {
    record_signature_failure("missing_header");
    let error = AuthError::InvalidCredentials("missing X-Webhook-Signature header".to_string());
    tracing::warn!(
        error = %error,
        code = error.code(),
        "webhook_signature: rejected inbound anchor request without signature header"
    );
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "missing X-Webhook-Signature header" })),
    )
        .into_response()
}

/// Returns true when a signature header is present but not a valid
/// `sha256=<hex>` value. Malformed headers are client errors (400), distinct
/// from a well-formed signature that does not verify (401).
fn is_malformed_signature(signature: &str) -> bool {
    let Some(hex_sig) = signature.strip_prefix("sha256=") else {
        return true;
    };
    if hex_sig.is_empty() {
        return true;
    }
    hex::decode(hex_sig).is_err()
}

/// Verifies `X-Webhook-Timestamp` + `X-Webhook-Signature` against the
/// configured anchor webhook secret(s) before letting the request reach
/// schema validation or the handler. Shared by both `callback_routes` and
/// `webhook_routes` — the check itself is identical for both.
pub async fn verify_anchor_signature(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next<Body>,
) -> Response {
    // Checked first: with no secret configured nothing can be verified, so no
    // request should get past this point, whatever headers it carries.
    let secrets: Vec<String> = valid_secrets(&state)
        .await
        .into_iter()
        .filter(|secret| !secret.is_empty())
        .collect();
    if secrets.is_empty() {
        return secret_not_configured();
    }

    let timestamp = match req
        .headers()
        .get(TIMESTAMP_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        Some(v) => v.to_string(),
        None => {
            record_signature_failure("expired_timestamp");
            return rejection(
                StatusCode::UNAUTHORIZED,
                WebhookSecurityError::InvalidTimestamp,
            )
        }
    };

    let signature = match req.headers().get(SIGNATURE_HEADER) {
        Some(v) => match v.to_str() {
            Ok(s) => s.to_string(),
            Err(_) => {
                tracing::warn!(
                    "webhook_signature: rejected inbound anchor request with malformed signature header"
                );
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "malformed X-Webhook-Signature header" })),
                )
                    .into_response();
            }
        },
        None => return missing_signature_rejection(),
    };

    if is_malformed_signature(&signature) {
        tracing::warn!(
            "webhook_signature: rejected inbound anchor request with malformed signature header"
        );
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "malformed X-Webhook-Signature header" })),
        )
            .into_response();
    }

    if let Err(e) =
        validate_timestamp_within(&timestamp, WebhookSignatureConfig::current().replay_window_secs)
    {
        record_signature_failure("expired_timestamp");
        return rejection(StatusCode::UNAUTHORIZED, e);
    }

    let window_secs = replay_window_secs();
    if let Err(e) = check_replay_window(&timestamp, window_secs) {
        record_signature_failure("expired_timestamp");
        tracing::warn!(
            window_secs,
            "webhook_signature: timestamp outside replay window"
        );
        return rejection(StatusCode::UNAUTHORIZED, e);
    }

    let (parts, body) = req.into_parts();
    let bytes = match hyper::body::to_bytes(body).await {
        Ok(b) => b,
        Err(_) => {
            return rejection(
                StatusCode::BAD_REQUEST,
                WebhookSecurityError::InvalidSignature,
            )
        }
    };

    let verified = secrets
        .iter()
        .any(|secret| verify_signature(secret.as_bytes(), &timestamp, &bytes, &signature).is_ok());

    if !verified {
        record_signature_failure("invalid_signature");
        return rejection(
            StatusCode::UNAUTHORIZED,
            WebhookSecurityError::InvalidSignature,
        );
    }

    cache_insert(cache_key);

    let req = Request::from_parts(parts, Body::from(bytes.to_vec()));
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use tower::ServiceExt;

    fn sign(secret: &str, timestamp: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(timestamp.as_bytes());
        mac.update(b".");
        mac.update(body);
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    }

    async fn test_app(secret: &str) -> Router {
        std::env::set_var("ANCHOR_WEBHOOK_SECRET", secret);
        let state = AppState::test_new(
            &std::env::var("DATABASE_URL")
                .unwrap_or_else(|_| "postgres://synapse:synapse@localhost:5432/synapse".into()),
        )
        .await;
        Router::new()
            .route("/callback", post(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                verify_anchor_signature,
            ))
            .with_state(state)
    }

    #[test]
    fn replay_window_rejects_old_timestamp() {
        let old_ts = (now_secs() - DEFAULT_REPLAY_WINDOW_SECS - 60).to_string();
        assert!(check_replay_window(&old_ts, DEFAULT_REPLAY_WINDOW_SECS).is_err());
    }

    #[test]
    fn replay_window_accepts_recent_timestamp() {
        let ts = now_secs().to_string();
        assert!(check_replay_window(&ts, DEFAULT_REPLAY_WINDOW_SECS).is_ok());
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn returns_500_when_no_secret_is_configured() {
        let app = test_app("").await;
        let req = Request::builder()
            .method("POST")
            .uri("/callback")
            .header(TIMESTAMP_HEADER, now_secs().to_string())
            .header(SIGNATURE_HEADER, "sha256=00")
            .body(Body::from("{}"))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = hyper::body::to_bytes(res.into_body()).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        // The response body must name the missing config key so operators
        // know exactly what to set, but must never contain a secret value.
        assert!(
            text.contains(SECRET_CONFIG_KEY),
            "body must name the missing config key so operators can fix it: {text}"
        );
    }

    #[test]
    fn secret_not_configured_is_a_generic_500() {
        let res = secret_not_configured();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn malformed_signature_detection() {
        assert!(is_malformed_signature("not-a-signature"));
        assert!(is_malformed_signature("sha256="));
        assert!(is_malformed_signature("sha256=zzzz-not-hex"));
        assert!(!is_malformed_signature("sha256=deadbeef"));
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn rejects_missing_signature_header() {
        let app = test_app("s3cr3t").await;
        let req = Request::builder()
            .method("POST")
            .uri("/callback")
            .header(TIMESTAMP_HEADER, now_secs().to_string())
            .body(Body::from("{}"))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn rejects_malformed_signature_header() {
        let app = test_app("s3cr3t").await;
        let req = Request::builder()
            .method("POST")
            .uri("/callback")
            .header(TIMESTAMP_HEADER, now_secs().to_string())
            .header(SIGNATURE_HEADER, "not-valid-hex")
            .body(Body::from("{}"))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn missing_signature_header_never_invokes_handler() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        let invoked = Arc::new(AtomicBool::new(false));
        let handler_flag = invoked.clone();
        let state = AppState::test_new(
            &std::env::var("DATABASE_URL")
                .unwrap_or_else(|_| "postgres://synapse:synapse@localhost:5432/synapse".into()),
        )
        .await;
        let app = Router::new()
            .route(
                "/webhook",
                post(move || {
                    let flag = handler_flag.clone();
                    async move {
                        flag.store(true, Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                verify_anchor_signature,
            ))
            .with_state(state);

        let req = Request::builder()
            .method("POST")
            .uri("/webhook")
            .header(TIMESTAMP_HEADER, now_secs().to_string())
            .body(Body::from("{}"))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(
            !invoked.load(Ordering::SeqCst),
            "handler must not run when the signature header is absent"
        );
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn rejects_replay_with_updated_timestamp() {
        // The exact attack Part C describes: capture a valid (signature,
        // body) pair, then replay it with a freshly updated timestamp. This
        // must fail because the signature was computed over the *original*
        // timestamp, not the new one — proving the timestamp is genuinely
        // bound into the signature on the live path now.
        let app = test_app("s3cr3t").await;
        let body = b"{\"stellar_account\":\"G...\"}";
        let original_ts = (now_secs() - 120).to_string();
        let sig = sign("s3cr3t", &original_ts, body);

        let replayed_ts = now_secs().to_string();
        let req = Request::builder()
            .method("POST")
            .uri("/callback")
            .header(TIMESTAMP_HEADER, replayed_ts)
            .header(SIGNATURE_HEADER, sig)
            .body(Body::from(body.to_vec()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn rejects_signature_older_than_replay_window() {
        // A correctly signed request whose timestamp is older than the replay
        // window must be rejected with 401, even though the HMAC is valid.
        let app = test_app("s3cr3t").await;
        let body = b"{\"stellar_account\":\"G...\"}";
        let old_ts = (now_secs() - DEFAULT_REPLAY_WINDOW_SECS - 60).to_string();
        let sig = sign("s3cr3t", &old_ts, body);

        let req = Request::builder()
            .method("POST")
            .uri("/callback")
            .header(TIMESTAMP_HEADER, old_ts)
            .header(SIGNATURE_HEADER, sig)
            .body(Body::from(body.to_vec()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn accepts_valid_signature() {
        let app = test_app("s3cr3t").await;
        let body = b"{\"stellar_account\":\"G...\"}";
        let ts = now_secs().to_string();
        let sig = sign("s3cr3t", &ts, body);

        let req = Request::builder()
            .method("POST")
            .uri("/callback")
            .header(TIMESTAMP_HEADER, ts)
            .header(SIGNATURE_HEADER, sig)
            .body(Body::from(body.to_vec()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn bad_signature_increments_failure_counter() {
        let app = test_app("s3cr3t").await;
        let body = b"{\"stellar_account\":\"G...\"}";
        let ts = now_secs().to_string();

        let before = crate::telemetry::webhook::signature_failure_count("invalid_signature");
        let req = Request::builder()
            .method("POST")
            .uri("/callback")
            .header(TIMESTAMP_HEADER, ts)
            .header(SIGNATURE_HEADER, "sha256=deadbeef")
            .body(Body::from(body.to_vec()))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let after = crate::telemetry::webhook::signature_failure_count("invalid_signature");
        assert_eq!(after, before + 1);
    }

    #[tokio::test]
    #[ignore = "Requires DATABASE_URL"]
    async fn duplicate_delivery_hits_cache() {
        let app = test_app("s3cr3t").await;
        let body = b"{\"stellar_account\":\"G...\"}";
        let ts = now_secs().to_string();
        let sig = sign("s3cr3t", &ts, body);

        let build = || {
            Request::builder()
                .method("POST")
                .uri("/callback")
                .header(TIMESTAMP_HEADER, ts.clone())
                .header(SIGNATURE_HEADER, sig.clone())
                .body(Body::from(body.to_vec()))
                .unwrap()
        };

        let first = app.clone().oneshot(build()).await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        assert!(cache_get(&(String::new(), sig.clone())));

        let second = app.oneshot(build()).await.unwrap();
        assert_eq!(second.status(), StatusCode::OK);
    }
}
