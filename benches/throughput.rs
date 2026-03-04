use bytes::Bytes;
use criterion::{Criterion, criterion_group, criterion_main};
use http::StatusCode;
use http_body_util::Full;
use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use portpicker::pick_unused_port;
use rust_gateway::{
    config::{Config, GlobalConfig, HeadersConfig, HealthCheckConfig, RouteConfig},
    serve_with_listener,
};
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
                    let (stream, _) = match result {
                        Ok(ok) => ok,
                        Err(_) => continue,
                    };

                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let service = service_fn(|_req: Request<Incoming>| async {
                            let mut response = Response::new(Full::new(Bytes::from_static(b"ok")));
                            *response.status_mut() = StatusCode::OK;
                            Ok::<_, Infallible>(response)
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

async fn start_gateway(upstream: String) -> (String, oneshot::Sender<()>, JoinHandle<()>) {
    let port = pick_unused_port().expect("free port for gateway");
    let addr = format!("127.0.0.1:{port}");

    let config = Config {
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
            rate_limit: None,
            timeout_ms: Some(2_000),
            headers: HeadersConfig::default(),
        }],
        health_check: HealthCheckConfig {
            enabled: true,
            path: "/healthz".to_string(),
            check_upstreams: false,
            upstream_timeout_ms: 200,
        },
    };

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

    tokio::time::sleep(Duration::from_millis(100)).await;
    (format!("http://{addr}"), shutdown_tx, handle)
}

fn benchmark_proxy_throughput(c: &mut Criterion) {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");

    let (upstream_url, upstream_shutdown, upstream_handle) =
        runtime.block_on(start_mock_upstream());
    let (gateway_url, gateway_shutdown, gateway_handle) =
        runtime.block_on(start_gateway(upstream_url));
    let client = reqwest::Client::new();

    c.bench_function("gateway_get_roundtrip", |b| {
        b.to_async(&runtime).iter(|| async {
            let response = client
                .get(format!("{gateway_url}/api/bench"))
                .send()
                .await
                .expect("request should succeed");
            assert_eq!(response.status(), StatusCode::OK);
            let _ = response.bytes().await.expect("response body");
        });
    });

    runtime.block_on(async {
        let _ = gateway_shutdown.send(());
        let _ = upstream_shutdown.send(true);
        let _ = gateway_handle.await;
        let _ = upstream_handle.await;
    });
}

criterion_group!(benches, benchmark_proxy_throughput);
criterion_main!(benches);
