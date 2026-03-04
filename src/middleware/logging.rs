use crate::{
    error::GatewayError,
    proxy::{GatewayBody, RouteContext},
};
use http::{Request, Response, header::HeaderName};
use hyper::body::Incoming;
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    time::Instant,
};
use tower::{Layer, Service};
use tracing::info;

type BoxFuture = Pin<Box<dyn Future<Output = Result<Response<GatewayBody>, GatewayError>> + Send>>;

#[derive(Clone, Default)]
pub struct LoggingLayer;

impl LoggingLayer {
    pub fn new() -> Self {
        Self
    }
}

impl<S> Layer<S> for LoggingLayer {
    type Service = LoggingService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        LoggingService { inner }
    }
}

#[derive(Clone)]
pub struct LoggingService<S> {
    inner: S,
}

impl<S> Service<Request<Incoming>> for LoggingService<S>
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

    fn call(&mut self, req: Request<Incoming>) -> Self::Future {
        let method = req.method().clone();
        let path = req.uri().path().to_string();
        let request_id = req
            .headers()
            .get(HeaderName::from_static("x-request-id"))
            .and_then(|value| value.to_str().ok())
            .unwrap_or("-")
            .to_string();
        let upstream = req
            .extensions()
            .get::<RouteContext>()
            .map(|ctx| ctx.upstream.clone())
            .unwrap_or_else(|| "-".to_string());

        let started = Instant::now();
        let fut = self.inner.call(req);

        Box::pin(async move {
            let result = fut.await;
            let latency_ms = started.elapsed().as_millis() as u64;

            match &result {
                Ok(response) => {
                    info!(
                        method = %method,
                        path = %path,
                        upstream = %upstream,
                        status_code = response.status().as_u16(),
                        latency_ms,
                        request_id = %request_id,
                        "request completed"
                    );
                }
                Err(err) => {
                    info!(
                        method = %method,
                        path = %path,
                        upstream = %upstream,
                        status_code = err.status_code().as_u16(),
                        latency_ms,
                        request_id = %request_id,
                        error = %err,
                        "request failed"
                    );
                }
            }

            result
        })
    }
}
