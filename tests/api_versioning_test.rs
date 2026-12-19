use reqwest::StatusCode;
use sqlx::{migrate::Migrator, PgPool};
use std::path::Path;
use synapse_core::{create_app, AppState};
use testcontainers::{runners::AsyncRunner, ImageExt};
use testcontainers_modules::postgres::Postgres;

#[tokio::test]
#[ignore = "API versioning not yet implemented"]
async fn test_api_versioning_headers() {
    let container = Postgres::default()
        .with_tag("14-alpine")
        .start()
        .await
        .unwrap();
    let host_port = container.get_host_port_ipv4(5432).await.unwrap();
    let database_url = format!(
        "postgres://postgres:postgres@127.0.0.1:{}/postgres",
        host_port
    );

    // Run migrations
    let pool = PgPool::connect(&database_url).await.unwrap();
    let migrator = Migrator::new(Path::join(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        "migrations",
    ))
    .await
    .unwrap();
    migrator.run(&pool).await.unwrap();

    let (tx, _rx) = tokio::sync::broadcast::channel(100);
    let _query_cache = synapse_core::services::QueryCache::new("redis://localhost:6379")
        .await
        .unwrap();

    // Start App
    let app_state = AppState {
        db: pool.clone(),
        pool_manager: synapse_core::db::pool_manager::PoolManager::new(&database_url, None, 5)
            .await
            .unwrap(),
        horizon_client: synapse_core::stellar::HorizonClient::new(
            "https://horizon-testnet.stellar.org".to_string(),
        ),
        feature_flags: synapse_core::services::feature_flags::FeatureFlagService::new(pool.clone()),
        redis_url: "redis://localhost:6379".to_string(),
        start_time: std::time::Instant::now(),
        readiness: synapse_core::ReadinessState::new(),
        tx_broadcast: tx,
        query_cache: synapse_core::services::QueryCache::new("redis://localhost:6379")
            .await
            .unwrap(),
        allowed_ips: synapse_core::config::AllowedIps::Any,
        trusted_proxy_depth: 1,
        profiling_manager: synapse_core::handlers::profiling::ProfilingManager::new(),
        tenant_configs: std::sync::Arc::new(tokio::sync::RwLock::new(
            std::collections::HashMap::new(),
        )),
        pending_queue_depth: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        current_batch_size: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(10)),
        secrets_store: None,
        metrics_handle: synapse_core::metrics::init_metrics().unwrap(),
        ws_connection_pool: std::sync::Arc::new(
            synapse_core::ws::connection_pool::ConnectionPool::new(
                synapse_core::ws::connection_pool::PoolConfig::default(),
            ),
        ),
    };
    let app = create_app(app_state);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let server = axum::Server::bind(&addr).serve(app.into_make_service());
    let actual_addr = server.local_addr();

    tokio::spawn(async move {
        server.await.unwrap();
    });

    let client = reqwest::Client::new();
    let base_url = format!("http://{}", actual_addr);

    // 1. Test V1 health (expect deprecation headers)
    let res = client
        .get(format!("{}/v1/health", base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers().contains_key("Deprecation"));
    assert!(res.headers().contains_key("Sunset"));
    assert_eq!(res.headers().get("Deprecation").unwrap(), "true");

    // 2. Test V2 health (no deprecation headers)
    let res = client
        .get(format!("{}/v2/health", base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    assert!(!res.headers().contains_key("Deprecation"));
    assert!(!res.headers().contains_key("Sunset"));

    // 3. Test backward compatibility route
    let res = client
        .post(format!("{}/callback/transaction", base_url))
        .send()
        .await
        .unwrap();

    // In current implementation, callback returns 501 Not Implemented
    assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);

    // Test V1 backward compatibility route
    let res = client
        .post(format!("{}/v1/callback/transaction", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(res.headers().contains_key("Deprecation"));

    // 4. Test unsupported version is rejected with a 4xx listing supported versions
    let res = client
        .get(format!("{}/v3/health", base_url))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_client_error());
    let body = res.text().await.unwrap();
    assert!(
        body.contains("v1") && body.contains("v2"),
        "expected supported versions in error body, got: {}",
        body
    );

    // 5. Test requests without a version segment keep current behaviour
    let res = client
        .get(format!("{}/health", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}
