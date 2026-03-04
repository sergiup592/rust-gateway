use crate::error::GatewayError;
use bytes::Bytes;
use http::{
    HeaderMap, Request, Response, Uri,
    header::{HOST, HeaderName, HeaderValue},
};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::Incoming;
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
};
use tower::Service;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type GatewayBody = BoxBody<Bytes, BoxError>;
pub type GatewayClient = Client<HttpConnector, GatewayBody>;

type ProxyFuture =
    Pin<Box<dyn Future<Output = Result<Response<GatewayBody>, GatewayError>> + Send>>;

#[derive(Debug, Clone, Copy)]
pub struct ClientAddr(pub SocketAddr);

#[derive(Debug, Clone)]
pub struct RouteContext {
    pub path_prefix: String,
    pub upstream: String,
}

#[derive(Clone)]
pub struct ProxyService {
    client: GatewayClient,
    upstream: Uri,
}

impl ProxyService {
    pub fn new(client: GatewayClient, upstream: Uri) -> Self {
        Self { client, upstream }
    }
}

impl Service<Request<Incoming>> for ProxyService {
    type Response = Response<GatewayBody>;
    type Error = GatewayError;
    type Future = ProxyFuture;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<Incoming>) -> Self::Future {
        let client = self.client.clone();
        let upstream = self.upstream.clone();

        Box::pin(async move {
            let (mut parts, body) = req.into_parts();

            let original_host = parts.headers.get(HOST).cloned();
            let request_id = parts
                .headers
                .get(HeaderName::from_static("x-request-id"))
                .cloned();
            let client_addr = parts.extensions.get::<ClientAddr>().copied();

            let forward_uri = rewrite_uri(&upstream, &parts.uri)?;
            parts.uri = forward_uri;

            if let Some(host) = original_host {
                parts
                    .headers
                    .insert(HeaderName::from_static("x-forwarded-host"), host);
            }

            if let Some(addr) = client_addr {
                append_forwarded_for(&mut parts.headers, addr.0.ip().to_string())?;
            }

            if let Some(request_id) = request_id {
                parts
                    .headers
                    .insert(HeaderName::from_static("x-request-id"), request_id);
            }

            let outbound = Request::from_parts(parts, incoming_to_gateway_body(body));
            let upstream_response = client
                .request(outbound)
                .await
                .map_err(|err| GatewayError::UpstreamError(err.to_string()))?;

            Ok(upstream_response.map(incoming_to_gateway_body))
        })
    }
}

pub fn build_http_client() -> GatewayClient {
    let connector = HttpConnector::new();
    Client::builder(TokioExecutor::new()).build(connector)
}

pub fn full_body(data: impl Into<Bytes>) -> GatewayBody {
    Full::new(data.into())
        .map_err(|never| -> BoxError { match never {} })
        .boxed()
}

pub fn empty_body() -> GatewayBody {
    full_body(Bytes::new())
}

pub fn incoming_to_gateway_body(body: Incoming) -> GatewayBody {
    body.map_err(|err| -> BoxError { Box::new(err) }).boxed()
}

fn append_forwarded_for(
    headers: &mut HeaderMap<HeaderValue>,
    client_ip: String,
) -> Result<(), GatewayError> {
    let header_name = HeaderName::from_static("x-forwarded-for");

    let value = match headers.get(&header_name) {
        Some(existing) => {
            let existing = existing.to_str().unwrap_or_default();
            if existing.is_empty() {
                client_ip
            } else {
                format!("{existing}, {client_ip}")
            }
        }
        None => client_ip,
    };

    let value = HeaderValue::from_str(&value).map_err(|err| {
        GatewayError::InvalidRequest(format!("invalid x-forwarded-for value: {err}"))
    })?;
    headers.insert(header_name, value);

    Ok(())
}

fn rewrite_uri(upstream: &Uri, incoming: &Uri) -> Result<Uri, GatewayError> {
    let scheme = upstream
        .scheme_str()
        .ok_or_else(|| GatewayError::ConfigError("upstream missing scheme".to_string()))?;
    let authority = upstream
        .authority()
        .ok_or_else(|| GatewayError::ConfigError("upstream missing authority".to_string()))?;

    let upstream_base_path = upstream.path().trim_end_matches('/');
    let incoming_path_and_query = incoming
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");

    let (incoming_path, query) = match incoming_path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (incoming_path_and_query, None),
    };

    let mut path = String::new();
    if upstream_base_path.is_empty() || upstream_base_path == "/" {
        path.push_str(if incoming_path.is_empty() {
            "/"
        } else {
            incoming_path
        });
    } else {
        path.push_str(upstream_base_path);
        if incoming_path.starts_with('/') {
            path.push_str(incoming_path);
        } else {
            path.push('/');
            path.push_str(incoming_path);
        }
    }

    if let Some(query) = query {
        path.push('?');
        path.push_str(query);
    }

    let uri = format!("{scheme}://{authority}{path}");
    uri.parse::<Uri>().map_err(|err| {
        GatewayError::InvalidRequest(format!("failed to construct upstream URI '{uri}': {err}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_uri_preserving_path_and_query() {
        let upstream: Uri = "http://127.0.0.1:8081".parse().unwrap();
        let incoming: Uri = "/api/v1/users?active=1".parse().unwrap();

        let rewritten = rewrite_uri(&upstream, &incoming).unwrap();
        assert_eq!(rewritten, "http://127.0.0.1:8081/api/v1/users?active=1");
    }

    #[test]
    fn rewrites_uri_with_upstream_base_path() {
        let upstream: Uri = "http://127.0.0.1:8081/base".parse().unwrap();
        let incoming: Uri = "/users".parse().unwrap();

        let rewritten = rewrite_uri(&upstream, &incoming).unwrap();
        assert_eq!(rewritten, "http://127.0.0.1:8081/base/users");
    }
}
