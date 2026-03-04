# rust-gateway

`rust-gateway` is a production-oriented async reverse proxy and API gateway written in Rust, built on `tokio`, `hyper`, and `tower`.

It accepts incoming HTTP/1.1 requests, matches routes by longest path prefix, applies middleware, forwards traffic to upstreams, and returns streamed responses.

## What this project demonstrates

- Systems-level async Rust with `tokio`
- HTTP server/client implementation with `hyper`
- Reusable middleware design via `tower::Layer`/`Service`
- Structured, JSON logging with `tracing`
- Config-driven infrastructure behavior using `serde` + `toml`
- Graceful shutdown and in-flight request draining

## Architecture

```text
+------------------------+          +---------------------------+
| Client                 |  HTTP    | rust-gateway             |
| curl/wrk/browser/app   +--------->|                           |
+------------------------+          |  +---------------------+  |
                                    |  | Route Match (LPM)   |  |
                                    |  +----------+----------+  |
                                    |             |             |
                                    |  Middleware Pipeline      |
                                    |  logging -> rate limit -> |
                                    |  timeout -> headers ->    |
                                    |  proxy                    |
                                    |             |             |
                                    |             v             |
                                    |      +-------------+      |
                                    |      | Hyper Client|      |
                                    |      +------+------+      |
                                    +-------------|--------------+
                                                  |
                                                  v
                                      +------------------------+
                                      | Upstream Services      |
                                      | api-a, api-b, assets   |
                                      +------------------------+
```

## Configuration (`config.toml`)

```toml
[global]
bind_address = "0.0.0.0"
port = 3000
worker_threads = 4
global_timeout_ms = 30000
shutdown_timeout_secs = 30

[health_check]
enabled = true
path = "/healthz"
check_upstreams = false
upstream_timeout_ms = 1000

[[routes]]
path_prefix = "/api/v1"
upstream = "http://127.0.0.1:8081"
timeout_ms = 5000

[routes.rate_limit]
requests_per_second = 50
burst_size = 100

[routes.headers]
add_request = { x-gateway = "rust-gateway" }
remove_request = ["x-internal-token"]
add_response = { x-served-by = "rust-gateway" }
remove_response = ["server"]
```

### Config reference

- `global.bind_address`: bind host/interface
- `global.port`: listen port
- `global.worker_threads`: tokio worker thread count
- `global.global_timeout_ms`: default per-request timeout
- `global.shutdown_timeout_secs`: drain timeout on shutdown
- `health_check.enabled`: enable/disable health endpoint
- `health_check.path`: health endpoint path (default `/healthz`)
- `health_check.check_upstreams`: optionally probe upstreams during health checks
- `health_check.upstream_timeout_ms`: timeout for each upstream health probe
- `routes[].path_prefix`: route prefix for longest-prefix matching
- `routes[].upstream`: upstream origin URL (HTTP)
- `routes[].timeout_ms`: per-route timeout override
- `routes[].rate_limit.requests_per_second`: token refill rate
- `routes[].rate_limit.burst_size`: bucket capacity
- `routes[].headers.add_request/remove_request`: request header mutation rules
- `routes[].headers.add_response/remove_response`: response header mutation rules

## Build and run

```bash
cargo build --release
cargo run -- --config config.toml
```

Validate configuration only:

```bash
cargo run -- --config config.toml --validate-config
```

## Logging

Logs are structured JSON. Set level with `RUST_LOG`:

```bash
RUST_LOG=info cargo run -- --config config.toml
RUST_LOG=debug cargo run -- --config config.toml
```

Each request log includes method, path, upstream, status code, latency, and request ID.

## Health endpoint

- `GET /healthz` (or configured path)
- Default response:

```json
{"status":"ok","uptime_secs":123}
```

Health checks bypass the middleware pipeline.

## Tests

```bash
cargo test
```

Includes:
- Unit tests for route matching, token bucket behavior, URI rewriting, config parsing
- Integration tests that launch mock upstream + gateway and validate proxy, 404, 429, 502, and health behavior

## Benchmarks

Criterion benchmark:

```bash
cargo bench --bench throughput
```

Gateway vs NGINX comparison script:

```bash
./scripts/bench_vs_nginx.sh
```

Script prerequisites: `nginx`, `wrk` (or `hey`), `node`, `curl`.

### Benchmark results

| Scenario | rust-gateway req/s | nginx req/s | Notes |
|---|---:|---:|---|
| localhost reverse proxy (`wrk`, 2 threads, 8 connections, 8s) | 74358.69 | 81411.42 | Measured on March 4, 2026 via `THREADS=2 CONNECTIONS=8 DURATION=8s ./scripts/bench_vs_nginx.sh` |

Results will vary by hardware/OS/network stack; use the same profile (`THREADS`, `CONNECTIONS`, `DURATION`) for fair comparisons.
