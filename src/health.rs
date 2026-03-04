use crate::proxy::{GatewayClient, empty_body, full_body};
use http::{Method, Request, Response, StatusCode, Uri, header::CONTENT_TYPE};
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct HealthHandler {
    enabled: bool,
    path: String,
    check_upstreams: bool,
    upstream_timeout: Duration,
    started_at: Instant,
    upstreams: Vec<Uri>,
    client: GatewayClient,
}

impl HealthHandler {
    pub fn new(
        enabled: bool,
        path: String,
        check_upstreams: bool,
        upstream_timeout: Duration,
        started_at: Instant,
        upstreams: Vec<Uri>,
        client: GatewayClient,
    ) -> Self {
        Self {
            enabled,
            path,
            check_upstreams,
            upstream_timeout,
            started_at,
            upstreams,
            client,
        }
    }

    pub fn matches(&self, method: &Method, path: &str) -> bool {
        self.enabled && method == Method::GET && path == self.path
    }

    pub async fn handle(&self) -> Response<crate::proxy::GatewayBody> {
        let uptime_secs = self.started_at.elapsed().as_secs();
        if !self.check_upstreams {
            return json_response(
                StatusCode::OK,
                json!({
                    "status": "ok",
                    "uptime_secs": uptime_secs,
                }),
            );
        }

        let mut upstream_results = Vec::with_capacity(self.upstreams.len());
        for upstream in &self.upstreams {
            let healthy =
                check_upstream(self.client.clone(), upstream.clone(), self.upstream_timeout).await;
            upstream_results.push((upstream.to_string(), healthy));
        }

        let all_healthy = upstream_results.iter().all(|(_, healthy)| *healthy);
        let status = if all_healthy { "ok" } else { "degraded" };
        let response_status = if all_healthy {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };

        let upstreams = upstream_results
            .into_iter()
            .map(|(upstream, healthy)| (upstream, json!({ "healthy": healthy })))
            .collect::<serde_json::Map<String, serde_json::Value>>();

        json_response(
            response_status,
            json!({
                "status": status,
                "uptime_secs": uptime_secs,
                "upstreams": upstreams,
            }),
        )
    }
}

async fn check_upstream(client: GatewayClient, upstream: Uri, timeout: Duration) -> bool {
    let request = match Request::builder()
        .method(Method::GET)
        .uri(upstream)
        .body(empty_body())
    {
        Ok(request) => request,
        Err(_) => return false,
    };

    match tokio::time::timeout(timeout, client.request(request)).await {
        Ok(Ok(response)) => response.status().as_u16() < 500,
        _ => false,
    }
}

fn json_response(
    status: StatusCode,
    value: serde_json::Value,
) -> Response<crate::proxy::GatewayBody> {
    let body = full_body(value.to_string());
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}
