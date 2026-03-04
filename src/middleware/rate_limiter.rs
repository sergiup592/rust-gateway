use crate::{config::RateLimitConfig, error::GatewayError, proxy::GatewayBody};
use http::{Request, Response};
use hyper::body::Incoming;
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Instant,
};
use tower::{Layer, Service};

type BoxFuture = Pin<Box<dyn Future<Output = Result<Response<GatewayBody>, GatewayError>> + Send>>;

#[derive(Debug)]
pub struct TokenBucket {
    capacity: f64,
    refill_rate_per_sec: f64,
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucket {
    pub fn new(requests_per_second: u64, burst_size: u64) -> Self {
        let capacity = burst_size as f64;
        Self {
            capacity,
            refill_rate_per_sec: requests_per_second as f64,
            tokens: capacity,
            last_refill: Instant::now(),
        }
    }

    pub fn try_acquire(&mut self) -> Result<(), u64> {
        self.try_acquire_at(Instant::now())
    }

    pub fn try_acquire_at(&mut self, now: Instant) -> Result<(), u64> {
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.refill_rate_per_sec).min(self.capacity);
        self.last_refill = now;

        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            let missing = 1.0 - self.tokens;
            let retry_after = (missing / self.refill_rate_per_sec).ceil() as u64;
            Err(retry_after.max(1))
        }
    }
}

#[derive(Clone)]
pub struct RateLimiterLayer {
    bucket: Option<Arc<Mutex<TokenBucket>>>,
}

impl RateLimiterLayer {
    pub fn new(config: Option<RateLimitConfig>) -> Self {
        let bucket = config.map(|cfg| {
            Arc::new(Mutex::new(TokenBucket::new(
                cfg.requests_per_second,
                cfg.burst_size,
            )))
        });

        Self { bucket }
    }
}

impl<S> Layer<S> for RateLimiterLayer {
    type Service = RateLimiterService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RateLimiterService {
            inner,
            bucket: self.bucket.clone(),
        }
    }
}

#[derive(Clone)]
pub struct RateLimiterService<S> {
    inner: S,
    bucket: Option<Arc<Mutex<TokenBucket>>>,
}

impl<S> Service<Request<Incoming>> for RateLimiterService<S>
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
        if let Some(bucket) = &self.bucket {
            let mut bucket = bucket.lock().expect("token bucket lock poisoned");
            if let Err(retry_after_secs) = bucket.try_acquire() {
                return Box::pin(async move {
                    Err(GatewayError::RateLimitExceeded { retry_after_secs })
                });
            }
        }

        let fut = self.inner.call(req);
        Box::pin(fut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn token_bucket_allows_burst_then_limits() {
        let mut bucket = TokenBucket::new(2, 2);
        let now = Instant::now();

        assert!(bucket.try_acquire_at(now).is_ok());
        assert!(bucket.try_acquire_at(now).is_ok());

        let retry_after = bucket.try_acquire_at(now).expect_err("must be throttled");
        assert_eq!(retry_after, 1);
    }

    #[test]
    fn token_bucket_refills_over_time() {
        let mut bucket = TokenBucket::new(5, 1);
        let now = Instant::now();

        assert!(bucket.try_acquire_at(now).is_ok());
        assert!(bucket.try_acquire_at(now).is_err());

        let later = now + Duration::from_millis(250);
        assert!(bucket.try_acquire_at(later).is_ok());
    }
}
