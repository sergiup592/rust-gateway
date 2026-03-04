use crate::{config::HeadersConfig, error::GatewayError, proxy::GatewayBody};
use http::{
    Request, Response,
    header::{HeaderName, HeaderValue},
};
use hyper::body::Incoming;
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tower::{Layer, Service};

type BoxFuture = Pin<Box<dyn Future<Output = Result<Response<GatewayBody>, GatewayError>> + Send>>;

type HeaderAdds = Arc<Vec<(HeaderName, HeaderValue)>>;
type HeaderRemovals = Arc<Vec<HeaderName>>;

#[derive(Clone)]
pub struct HeadersLayer {
    add_request: HeaderAdds,
    remove_request: HeaderRemovals,
    add_response: HeaderAdds,
    remove_response: HeaderRemovals,
}

impl HeadersLayer {
    pub fn from_config(config: &HeadersConfig) -> Result<Self, GatewayError> {
        let add_request = Arc::new(parse_header_adds(&config.add_request)?);
        let remove_request = Arc::new(parse_header_removals(&config.remove_request)?);
        let add_response = Arc::new(parse_header_adds(&config.add_response)?);
        let remove_response = Arc::new(parse_header_removals(&config.remove_response)?);

        Ok(Self {
            add_request,
            remove_request,
            add_response,
            remove_response,
        })
    }
}

impl<S> Layer<S> for HeadersLayer {
    type Service = HeadersService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        HeadersService {
            inner,
            add_request: self.add_request.clone(),
            remove_request: self.remove_request.clone(),
            add_response: self.add_response.clone(),
            remove_response: self.remove_response.clone(),
        }
    }
}

#[derive(Clone)]
pub struct HeadersService<S> {
    inner: S,
    add_request: HeaderAdds,
    remove_request: HeaderRemovals,
    add_response: HeaderAdds,
    remove_response: HeaderRemovals,
}

impl<S> Service<Request<Incoming>> for HeadersService<S>
where
    S: Service<Request<Incoming>, Response = Response<GatewayBody>, Error = GatewayError>
        + Send
        + 'static,
    S::Future: Send + 'static,
{
    type Response = Response<GatewayBody>;
    type Error = GatewayError;
    type Future = BoxFuture;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<Incoming>) -> Self::Future {
        apply_request_headers(req.headers_mut(), &self.add_request, &self.remove_request);

        let add_response = self.add_response.clone();
        let remove_response = self.remove_response.clone();
        let fut = self.inner.call(req);

        Box::pin(async move {
            let mut response = fut.await?;
            apply_response_headers(response.headers_mut(), &add_response, &remove_response);
            Ok(response)
        })
    }
}

fn apply_request_headers(
    headers: &mut http::HeaderMap,
    adds: &[(HeaderName, HeaderValue)],
    removals: &[HeaderName],
) {
    for name in removals {
        headers.remove(name);
    }

    for (name, value) in adds {
        headers.insert(name, value.clone());
    }
}

fn apply_response_headers(
    headers: &mut http::HeaderMap,
    adds: &[(HeaderName, HeaderValue)],
    removals: &[HeaderName],
) {
    for name in removals {
        headers.remove(name);
    }

    for (name, value) in adds {
        headers.insert(name, value.clone());
    }
}

fn parse_header_adds(
    headers: &std::collections::HashMap<String, String>,
) -> Result<Vec<(HeaderName, HeaderValue)>, GatewayError> {
    headers
        .iter()
        .map(|(name, value)| {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                GatewayError::ConfigError(format!("invalid header name '{name}': {err}"))
            })?;

            let value = HeaderValue::from_str(value).map_err(|err| {
                GatewayError::ConfigError(format!(
                    "invalid header value for '{}': {err}",
                    name.as_str()
                ))
            })?;

            Ok((name, value))
        })
        .collect()
}

fn parse_header_removals(headers: &[String]) -> Result<Vec<HeaderName>, GatewayError> {
    headers
        .iter()
        .map(|name| {
            HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                GatewayError::ConfigError(format!("invalid header name '{name}': {err}"))
            })
        })
        .collect()
}
