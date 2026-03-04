use rust_gateway::middleware::rate_limiter::TokenBucket;

#[tokio::test]
async fn token_bucket_refills_after_sleep() {
    let mut bucket = TokenBucket::new(1, 1);

    assert!(bucket.try_acquire().is_ok());
    assert!(bucket.try_acquire().is_err());

    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    assert!(bucket.try_acquire().is_ok());
}
