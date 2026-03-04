use bytes::Bytes;
use http::{Response, StatusCode, header::CONTENT_TYPE};
use http_body_util::Full;
use hyper::{Request, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use portpicker::pick_unused_port;
use rust_gateway::{
    config::{
        Config, GlobalConfig, HeadersConfig, HealthCheckConfig, RateLimitConfig, RouteConfig,
    },
    serve_with_listener,
};
use serde_json::Value;
use std::{convert::Infallible, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{oneshot, watch},
    task::JoinHandle,
};

async fn start_mock_upstream() -> (String, watch::Sender<bool>, JoinHandle<()>) {
    let port = pick_unused_port().expect("free port for upstream");
    let addr = format!("127.0.0.1:{port}");
    let listener = TcpListener::bind(&addr)
        .await
        .expect("bind upstream listener");

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                result = listener.accept() => {
                    let (stream, _addr) = match result {
                        Ok(conn) => conn,
                        Err(_) => continue,
                    };

                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let service = service_fn(|req: Request<Incoming>| async move {
                            Ok::<_, Infallible>(mock_upstream_response(req))
                        });

                        let conn = http1::Builder::new().serve_connection(io, service);
                        let _ = conn.await;
                    });
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_ok() && *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });

    (format!("http://{addr}"), shutdown_tx, handle)
}

fn mock_upstream_response(req: Request<Incoming>) -> Response<Full<Bytes>> {
    let payload = serde_json::json!({
        "method": req.method().as_str(),
        "path": req.uri().path(),
        "query": req.uri().query(),
        "host": req.headers().get("host").and_then(|v| v.to_str().ok()).unwrap_or_default(),
        "x_forwarded_for": req.headers().get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or_default(),
        "x_forwarded_host": req.headers().get("x-forwarded-host").and_then(|v| v.to_str().ok()).unwrap_or_default(),
        "x_request_id": req.headers().get("x-request-id").and_then(|v| v.to_str().ok()).unwrap_or_default(),
    });

    let mut response = Response::new(Full::new(Bytes::from(payload.to_string())));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}

async fn start_gateway(config: Config) -> (String, oneshot::Sender<()>, JoinHandle<()>) {
    let addr = format!("127.0.0.1:{}", config.global.port);
    let listener = TcpListener::bind(&addr)
        .await
        .expect("bind gateway listener");

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _ = serve_with_listener(config, listener, async {
            let _ = shutdown_rx.await;
        })
        .await;
    });

    tokio::time::sleep(Duration::from_millis(150)).await;
    (format!("http://{addr}"), shutdown_tx, handle)
}

fn build_config(port: u16, upstream: String, rate_limit: Option<RateLimitConfig>) -> Config {
    Config {
        global: GlobalConfig {
            bind_address: "127.0.0.1".to_string(),
            port,
            worker_threads: 2,
            global_timeout_ms: 2_000,
            shutdown_timeout_secs: 2,
        },
        routes: vec![RouteConfig {
            path_prefix: "/api".to_string(),
            upstream,
            rate_limit,
            timeout_ms: Some(2_000),
            headers: HeadersConfig::default(),
        }],
        health_check: HealthCheckConfig {
            enabled: true,
            path: "/healthz".to_string(),
            check_upstreams: false,
            upstream_timeout_ms: 500,
        },
    }
}

#[tokio::test]
async fn proxies_requests_and_sets_forwarding_headers() {
    let (upstream_url, upstream_shutdown, upstream_handle) = start_mock_upstream().await;
    let gateway_port = pick_unused_port().expect("free port for gateway");
    let config = build_config(gateway_port, upstream_url, None);

    let (gateway_url, gateway_shutdown, gateway_handle) = start_gateway(config).await;

    let client = reqwest::Client::new();
    let response = client
        .get(format!("{gateway_url}/api/users?active=1"))
        .header("host", "example.local")
        .send()
        .await
        .expect("request should succeed");

    assert_eq!(response.status(), StatusCode::OK);

    let response_request_id = response
        .headers()
        .get("x-request-id")
        .expect("response request id")
        .to_str()
        .expect("request id header string")
        .to_string();

    let body: Value = response.json().await.expect("valid JSON from upstream");
    assert_eq!(body["method"], "GET");
    assert_eq!(body["path"], "/api/users");
    assert_eq!(body["query"], "active=1");
    assert_eq!(body["x_forwarded_host"], "example.local");
    assert!(
        !body["x_forwarded_for"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    );
    assert_eq!(body["x_request_id"], response_request_id);

    let _ = gateway_shutdown.send(());
    let _ = upstream_shutdown.send(true);
    let _ = gateway_handle.await;
    let _ = upstream_handle.await;
}

#[tokio::test]
async fn returns_404_for_unmatched_route() {
    let (upstream_url, upstream_shutdown, upstream_handle) = start_mock_upstream().await;
    let gateway_port = pick_unused_port().expect("free port for gateway");
    let config = build_config(gateway_port, upstream_url, None);

    let (gateway_url, gateway_shutdown, gateway_handle) = start_gateway(config).await;

    let response = reqwest::get(format!("{gateway_url}/unknown"))
        .await
        .expect("request should complete");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let _ = gateway_shutdown.send(());
    let _ = upstream_shutdown.send(true);
    let _ = gateway_handle.await;
    let _ = upstream_handle.await;
}

#[tokio::test]
async fn returns_429_when_rate_limited() {
    let (upstream_url, upstream_shutdown, upstream_handle) = start_mock_upstream().await;
    let gateway_port = pick_unused_port().expect("free port for gateway");

    let config = build_config(
        gateway_port,
        upstream_url,
        Some(RateLimitConfig {
            requests_per_second: 1,
            burst_size: 1,
        }),
    );

    let (gateway_url, gateway_shutdown, gateway_handle) = start_gateway(config).await;

    let client = reqwest::Client::new();
    let first = client
        .get(format!("{gateway_url}/api/test"))
        .send()
        .await
        .expect("first request succeeds");
    assert_eq!(first.status(), StatusCode::OK);

    let second = client
        .get(format!("{gateway_url}/api/test"))
        .send()
        .await
        .expect("second request completes");

    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(second.headers().get("retry-after").is_some());

    let _ = gateway_shutdown.send(());
    let _ = upstream_shutdown.send(true);
    let _ = gateway_handle.await;
    let _ = upstream_handle.await;
}

#[tokio::test]
async fn returns_502_when_upstream_unreachable() {
    let gateway_port = pick_unused_port().expect("free port for gateway");
    let dead_upstream = format!(
        "http://127.0.0.1:{}",
        pick_unused_port().expect("free upstream")
    );
    let config = build_config(gateway_port, dead_upstream, None);

    let (gateway_url, gateway_shutdown, gateway_handle) = start_gateway(config).await;

    let response = reqwest::get(format!("{gateway_url}/api/test"))
        .await
        .expect("request should complete");

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

    let _ = gateway_shutdown.send(());
    let _ = gateway_handle.await;
}

#[tokio::test]
async fn health_endpoint_bypasses_proxy_pipeline() {
    let gateway_port = pick_unused_port().expect("free port for gateway");
    let dead_upstream = format!(
        "http://127.0.0.1:{}",
        pick_unused_port().expect("free upstream")
    );
    let config = build_config(gateway_port, dead_upstream, None);

    let (gateway_url, gateway_shutdown, gateway_handle) = start_gateway(config).await;

    let response = reqwest::get(format!("{gateway_url}/healthz"))
        .await
        .expect("request should complete");

    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value = response.json().await.expect("health should be valid json");
    assert_eq!(payload["status"], "ok");
    assert!(payload["uptime_secs"].as_u64().is_some());

    let _ = gateway_shutdown.send(());
    let _ = gateway_handle.await;
}
