//! Integration tests proving `GET /admin/audit/search` and the
//! `/admin/compliance/reports` endpoints are actually reachable over real
//! HTTP through the live router — not just that their handler functions
//! compile and behave correctly in isolation.
//!
//! Before this fix, `src/handlers/admin/audit.rs` and `compliance.rs` were
//! never `mod`-declared in `src/handlers/admin/mod.rs`, so they didn't even
//! compile into the crate; the only tests that existed for this area
//! asserted compilation, not routability, which is exactly the gap these
//! tests close. They go through `TestApp` (a real HTTP server bound to a
//! real Postgres testcontainer via `create_app`), not a direct call into
//! the handler function.
//!
//! All ignored (require Docker for the Postgres testcontainer); run with
//! `cargo test --test admin_audit_compliance_routes_test -- --ignored`.

mod common;

use common::TestApp;

const ADMIN_KEY: &str = "admin-audit-compliance-test-key";

fn admin_env() {
    std::env::set_var("ADMIN_API_KEY", ADMIN_KEY);
}

#[tokio::test]
#[ignore = "Requires Docker for Postgres testcontainer"]
async fn audit_search_requires_admin_auth() {
    admin_env();
    let app = TestApp::new().await;
    let client = reqwest::Client::new();

    let res = client
        .get(format!("{}/admin/audit/search", app.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(
        res.status(),
        401,
        "admin/audit/search must reject requests with no admin bearer token"
    );
}

#[tokio::test]
#[ignore = "Requires Docker for Postgres testcontainer"]
async fn audit_search_is_reachable_and_returns_valid_shape() {
    admin_env();
    let app = TestApp::new().await;
    let client = reqwest::Client::new();

    let res = client
        .get(format!("{}/admin/audit/search", app.base_url))
        .bearer_auth(ADMIN_KEY)
        .send()
        .await
        .unwrap();

    assert_eq!(
        res.status(),
        200,
        "admin/audit/search must be routable with a valid admin token — \
         a 404 here means the route regressed back to being unmounted"
    );

    let body: serde_json::Value = res.json().await.unwrap();
    assert!(body.get("total").is_some());
    assert!(body.get("data").is_some());
    assert!(body.get("next_cursor").is_some());
}

#[tokio::test]
#[ignore = "Requires Docker for Postgres testcontainer"]
async fn compliance_reports_requires_admin_auth() {
    admin_env();
    let app = TestApp::new().await;
    let client = reqwest::Client::new();

    let res = client
        .get(format!("{}/admin/compliance/reports", app.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(
        res.status(),
        401,
        "compliance/reports must reject requests with no admin bearer token"
    );
}

#[tokio::test]
#[ignore = "Requires Docker for Postgres testcontainer"]
async fn compliance_report_generate_then_list_round_trips_over_http() {
    admin_env();
    let app = TestApp::new().await;
    let client = reqwest::Client::new();

    let generate_res = client
        .post(format!(
            "{}/admin/compliance/reports?period=daily",
            app.base_url
        ))
        .bearer_auth(ADMIN_KEY)
        .send()
        .await
        .unwrap();

    assert_eq!(
        generate_res.status(),
        201,
        "compliance report generation must be routable with a valid admin token"
    );

    let list_res = client
        .get(format!("{}/admin/compliance/reports", app.base_url))
        .bearer_auth(ADMIN_KEY)
        .send()
        .await
        .unwrap();

    assert_eq!(list_res.status(), 200);
    let reports: serde_json::Value = list_res.json().await.unwrap();
    let reports = reports.as_array().expect("list_reports returns an array");
    assert!(
        !reports.is_empty(),
        "the report generated above must show up in the list endpoint over the same live path"
    );
}

#[tokio::test]
#[ignore = "Requires Docker for Postgres testcontainer"]
async fn audit_search_paginates_with_cursor_and_caps_page_size() {
    admin_env();
    let app = TestApp::new().await;
    let client = reqwest::Client::new();

    // Request an absurdly large page size; the endpoint must cap it.
    let first_res = client
        .get(format!(
            "{}/admin/audit/search?limit=100000",
            app.base_url
        ))
        .bearer_auth(ADMIN_KEY)
        .send()
        .await
        .unwrap();

    assert_eq!(first_res.status(), 200);
    let first: serde_json::Value = first_res.json().await.unwrap();

    let first_data = first
        .get("data")
        .and_then(|v| v.as_array())
        .expect("audit search response must contain a data array");
    assert!(
        first_data.len() <= 100,
        "page size must be capped at the documented maximum (100), got {}",
        first_data.len()
    );

    let next_cursor = first
        .get("next_cursor")
        .and_then(|v| v.as_str())
        .expect("first page must return a next_cursor when more records exist");

    let second_res = client
        .get(format!(
            "{}/admin/audit/search?limit=100000&cursor={}",
            app.base_url, next_cursor
        ))
        .bearer_auth(ADMIN_KEY)
        .send()
        .await
        .unwrap();

    assert_eq!(second_res.status(), 200);
    let second: serde_json::Value = second_res.json().await.unwrap();

    let second_data = second
        .get("data")
        .and_then(|v| v.as_array())
        .expect("second audit search response must contain a data array");
    assert!(
        second_data.len() <= 100,
        "second page size must also be capped at the documented maximum (100), got {}",
        second_data.len()
    );

    // The cursor must advance: the second page must not repeat the first page's
    // records, and if it returns a cursor it must differ from the first one.
    if let Some(second_cursor) = second.get("next_cursor").and_then(|v| v.as_str()) {
        assert_ne!(
            second_cursor, next_cursor,
            "next_cursor must advance between pages"
        );
    }

    let first_ids: Vec<&str> = first_data
        .iter()
        .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
        .collect();
    let second_ids: Vec<&str> = second_data
        .iter()
        .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
        .collect();
    for id in &second_ids {
        assert!(
            !first_ids.contains(id),
            "second page must not repeat record {id} from the first page"
        );
    }
}
