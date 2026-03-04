pub mod config;
pub mod error;
pub mod health;
pub mod middleware;
pub mod proxy;
pub mod router;
pub mod shutdown;

use crate::{
    config::Config,
    error::{GatewayError, GatewayResult},
    health::HealthHandler,
    middleware::{
        headers::HeadersLayer, logging::LoggingLayer, rate_limiter::RateLimiterLayer,
        timeout::TimeoutLayer,
    },
    proxy::{ClientAddr, GatewayBody, ProxyService, RouteContext, build_http_client, full_body},
    router::{RouteEntry, Router},
};
use http::{
    Request, Response,
    header::{CONTENT_TYPE, HeaderName, HeaderValue},
};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use std::{
    collections::HashSet,
    convert::Infallible,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::watch, task::JoinSet};
use tower::{ServiceBuilder, ServiceExt, util::BoxCloneService};
use tracing::{error, info, warn};
use uuid::Uuid;

type BoxedRouteService = BoxCloneService<Request<Incoming>, Response<GatewayBody>, GatewayError>;

#[derive(Clone)]
struct CompiledRoute {
    upstream: String,
    service: Arc<Mutex<BoxedRouteService>>,
}

#[derive(Clone)]
struct Gateway {
    router: Arc<Router<Arc<CompiledRoute>>>,
    health: HealthHandler,
    in_flight: Arc<AtomicUsize>,
}

struct InFlightGuard {
    in_flight: Arc<AtomicUsize>,
}

impl InFlightGuard {
    fn new(in_flight: Arc<AtomicUsize>) -> Self {
        in_flight.fetch_add(1, Ordering::SeqCst);
        Self { in_flight }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Gateway {
    async fn handle(
        &self,
        mut req: Request<Incoming>,
    ) -> Result<Response<GatewayBody>, Infallible> {
        let _in_flight = InFlightGuard::new(self.in_flight.clone());

        if self.health.matches(req.method(), req.uri().path()) {
            return Ok(self.health.handle().await);
        }

        let request_id = ensure_request_id(req.headers_mut());

        let matched = match self.router.find(req.uri().path()) {
            Some(route) => route,
            None => {
                let mut response = error_response(GatewayError::NotFound);
                attach_request_id(&mut response, &request_id);
                return Ok(response);
            }
        };

        req.extensions_mut().insert(RouteContext {
            path_prefix: matched.path_prefix.to_string(),
            upstream: matched.value.upstream.clone(),
        });

        let route_service = match matched.value.service.lock() {
            Ok(service) => service.clone(),
            Err(_) => {
                let mut response = error_response(GatewayError::Internal(
                    "route service lock poisoned".to_string(),
                ));
                attach_request_id(&mut response, &request_id);
                return Ok(response);
            }
        };

        let mut response = match route_service.oneshot(req).await {
            Ok(response) => response,
            Err(err) => error_response(err),
        };

        attach_request_id(&mut response, &request_id);
        Ok(response)
    }
}

pub async fn serve(config: Config) -> GatewayResult<()> {
    let listener = TcpListener::bind(config.bind_addr())
        .await
        .map_err(|err| GatewayError::ConfigError(format!("failed to bind listener: {err}")))?;

    serve_with_listener(config, listener, shutdown::wait_for_signal()).await
}

pub async fn serve_with_listener<F>(
    config: Config,
    listener: TcpListener,
    shutdown_signal: F,
) -> GatewayResult<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    config.validate()?;

    let client = build_http_client();
    let (router, upstreams) = compile_routes(&config, client.clone())?;

    info!(
        routes = router.len(),
        bind_addr = %listener.local_addr().map(|addr| addr.to_string()).unwrap_or_else(|_| "unknown".to_string()),
        "gateway started"
    );

    let started_at = Instant::now();
    let health = HealthHandler::new(
        config.health_check.enabled,
        config.health_check.path.clone(),
        config.health_check.check_upstreams,
        Duration::from_millis(config.health_check.upstream_timeout_ms),
        started_at,
        upstreams,
        client,
    );

    let in_flight = Arc::new(AtomicUsize::new(0));
    let gateway = Arc::new(Gateway {
        router: Arc::new(router),
        health,
        in_flight: in_flight.clone(),
    });

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal.await;
        let _ = shutdown_tx.send(true);
    });

    let mut connections = JoinSet::new();

    loop {
        tokio::select! {
            result = listener.accept() => {
                match result {
                    Ok((stream, remote_addr)) => {
                        let gateway = gateway.clone();
                        let mut connection_shutdown_rx = shutdown_rx.clone();

                        connections.spawn(async move {
                            let io = TokioIo::new(stream);
                            let service = service_fn(move |mut req: Request<Incoming>| {
                                let gateway = gateway.clone();
                                async move {
                                    req.extensions_mut().insert(ClientAddr(remote_addr));
                                    gateway.handle(req).await
                                }
                            });

                            let conn = http1::Builder::new().keep_alive(true).serve_connection(io, service);
                            tokio::pin!(conn);

                            tokio::select! {
                                result = &mut conn => {
                                    if let Err(err) = result {
                                        warn!(error = %err, "connection terminated with error");
                                    }
                                }
                                changed = connection_shutdown_rx.changed() => {
                                    if changed.is_ok() && *connection_shutdown_rx.borrow() {
                                        conn.as_mut().graceful_shutdown();
                                        if let Err(err) = conn.await {
                                            warn!(error = %err, "connection failed during graceful shutdown");
                                        }
                                    }
                                }
                            }
                        });
                    }
                    Err(err) => {
                        error!(error = %err, "failed to accept incoming connection");
                    }
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_ok() && *shutdown_rx.borrow() {
                    info!("shutdown signal received; stopping accept loop");
                    break;
                }
            }
        }
    }

    let drain_timeout = Duration::from_secs(config.global.shutdown_timeout_secs);
    shutdown::drain_in_flight(in_flight, drain_timeout).await;

    let joined = tokio::time::timeout(drain_timeout, async {
        while let Some(result) = connections.join_next().await {
            if let Err(err) = result {
                warn!(error = %err, "connection task join error");
            }
        }
    })
    .await;

    if joined.is_err() {
        warn!("connection drain timeout reached; aborting remaining tasks");
        connections.abort_all();
    }

    info!("gateway shutdown complete");
    Ok(())
}

fn compile_routes(
    config: &Config,
    client: proxy::GatewayClient,
) -> GatewayResult<(Router<Arc<CompiledRoute>>, Vec<http::Uri>)> {
    let mut entries = Vec::with_capacity(config.routes.len());
    let mut upstreams = HashSet::new();

    for route in &config.routes {
        let upstream_uri = route.upstream_uri()?;
        upstreams.insert(upstream_uri.clone());

        let headers_layer = HeadersLayer::from_config(&route.headers)?;
        let rate_limit_layer = RateLimiterLayer::new(route.rate_limit.clone());
        let timeout_ms = route.timeout_ms.unwrap_or(config.global.global_timeout_ms);

        let proxy = ProxyService::new(client.clone(), upstream_uri);

        let service = ServiceBuilder::new()
            .layer(LoggingLayer::new())
            .layer(rate_limit_layer)
            .layer(TimeoutLayer::new(Duration::from_millis(timeout_ms)))
            .layer(headers_layer)
            .service(proxy);

        let route_service = BoxCloneService::new(service);
        let compiled = Arc::new(CompiledRoute {
            upstream: route.upstream.clone(),
            service: Arc::new(Mutex::new(route_service)),
        });

        entries.push(RouteEntry {
            path_prefix: route.path_prefix.clone(),
            value: compiled,
        });
    }

    let upstreams = upstreams.into_iter().collect::<Vec<_>>();
    Ok((Router::new(entries), upstreams))
}

fn ensure_request_id(headers: &mut http::HeaderMap) -> String {
    let header_name = HeaderName::from_static("x-request-id");

    if let Some(existing) = headers
        .get(&header_name)
        .and_then(|value| value.to_str().ok())
    {
        return existing.to_string();
    }

    let request_id = Uuid::new_v4().to_string();
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        headers.insert(header_name, value);
    }

    request_id
}

fn attach_request_id(response: &mut Response<GatewayBody>, request_id: &str) {
    if let Ok(value) = HeaderValue::from_str(request_id) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-request-id"), value);
    }
}

pub fn error_response(error: GatewayError) -> Response<GatewayBody> {
    let status = error.status_code();
    let body = serde_json::json!({ "error": error.to_string() }).to_string();
    let mut response = Response::new(full_body(body));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    if let GatewayError::RateLimitExceeded { retry_after_secs } = error
        && let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string())
    {
        response
            .headers_mut()
            .insert(HeaderName::from_static("retry-after"), value);
    }

    response
}
