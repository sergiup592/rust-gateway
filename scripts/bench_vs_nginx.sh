#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

require_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "error: required command not found: $1" >&2
    exit 1
  fi
}

require_cmd cargo
require_cmd nginx
require_cmd node
require_cmd curl

if command -v wrk >/dev/null 2>&1; then
  BENCH_TOOL="wrk"
elif command -v hey >/dev/null 2>&1; then
  BENCH_TOOL="hey"
else
  echo "error: install 'wrk' or 'hey' to run this benchmark" >&2
  exit 1
fi

UPSTREAM_PORT_RUST="${UPSTREAM_PORT_RUST:-18081}"
UPSTREAM_PORT_NGINX="${UPSTREAM_PORT_NGINX:-18083}"
RUST_GATEWAY_PORT="${RUST_GATEWAY_PORT:-18080}"
NGINX_PORT="${NGINX_PORT:-18082}"
THREADS="${THREADS:-4}"
CONNECTIONS="${CONNECTIONS:-100}"
DURATION="${DURATION:-15s}"
REQUESTS="${REQUESTS:-30000}"

TMP_DIR="$(mktemp -d)"

gateway_pid=""
upstream_rust_pid=""
upstream_nginx_pid=""

cleanup() {
  if [[ -n "$gateway_pid" ]]; then
    kill "$gateway_pid" 2>/dev/null || true
  fi

  if [[ -n "$upstream_rust_pid" ]]; then
    kill "$upstream_rust_pid" 2>/dev/null || true
  fi

  if [[ -n "$upstream_nginx_pid" ]]; then
    kill "$upstream_nginx_pid" 2>/dev/null || true
  fi

  nginx -p "$TMP_DIR" -c "$TMP_DIR/nginx.conf" -s stop >/dev/null 2>&1 || true
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

wait_for_http() {
  local name="$1"
  local url="$2"
  local attempts="${3:-50}"
  local delay_secs="${4:-0.1}"

  for _ in $(seq 1 "$attempts"); do
    if curl -fsS "$url" >/dev/null 2>&1; then
      return 0
    fi
    sleep "$delay_secs"
  done

  echo "error: $name failed readiness check at $url" >&2
  return 1
}

start_upstream() {
  local port="$1"
  local log_file="$2"

  UPSTREAM_PORT="$port" node -e '
const http = require("http");
const body = JSON.stringify({ status: "ok" });
const port = Number(process.env.UPSTREAM_PORT);

const server = http.createServer((_req, res) => {
  res.writeHead(200, {
    "Content-Type": "application/json",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(body);
});

server.listen(port, "127.0.0.1");
' >"$log_file" 2>&1 &

  echo "$!"
}

upstream_rust_pid="$(start_upstream "$UPSTREAM_PORT_RUST" "/tmp/rust_gateway_upstream_rust.log")"
upstream_nginx_pid="$(start_upstream "$UPSTREAM_PORT_NGINX" "/tmp/rust_gateway_upstream_nginx.log")"

cat >"$TMP_DIR/gateway.toml" <<CFG
[global]
bind_address = "127.0.0.1"
port = $RUST_GATEWAY_PORT
worker_threads = 4
global_timeout_ms = 30000
shutdown_timeout_secs = 10

[health_check]
enabled = true
path = "/healthz"
check_upstreams = false
upstream_timeout_ms = 500

[[routes]]
path_prefix = "/"
upstream = "http://127.0.0.1:$UPSTREAM_PORT_RUST"
CFG

cargo build --release >/tmp/rust_gateway_build.log 2>&1
./target/release/rust-gateway --config "$TMP_DIR/gateway.toml" >/tmp/rust_gateway_proxy.log 2>&1 &
gateway_pid="$!"

cat >"$TMP_DIR/nginx.conf" <<NGINX
worker_processes 1;
error_log stderr warn;
pid $TMP_DIR/nginx.pid;

events {
  worker_connections 1024;
}

http {
  access_log off;
  upstream bench_upstream {
    server 127.0.0.1:$UPSTREAM_PORT_NGINX;
    keepalive 256;
  }

  server {
    listen $NGINX_PORT;
    location / {
      proxy_http_version 1.1;
      proxy_set_header Connection "";
      proxy_set_header Host \$host;
      proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
      proxy_pass http://bench_upstream;
    }
  }
}
NGINX

nginx -p "$TMP_DIR" -c "$TMP_DIR/nginx.conf"
wait_for_http "upstream-rust" "http://127.0.0.1:$UPSTREAM_PORT_RUST/"
wait_for_http "upstream-nginx" "http://127.0.0.1:$UPSTREAM_PORT_NGINX/"
wait_for_http "rust-gateway" "http://127.0.0.1:$RUST_GATEWAY_PORT/"
wait_for_http "nginx" "http://127.0.0.1:$NGINX_PORT/"

run_bench() {
  local target_url="$1"
  local out_file="$2"
  local rps=""
  local non_2xx=""
  local socket_connect_errors=""
  local socket_read_errors=""
  local socket_write_errors=""
  local socket_timeout_errors=""

  if [[ "$BENCH_TOOL" == "wrk" ]]; then
    wrk -t"$THREADS" -c"$CONNECTIONS" -d"$DURATION" "$target_url" | tee "$out_file" >&2
    rps="$(awk '/Requests\/sec:/ {print $2; exit}' "$out_file")"
  else
    hey -n "$REQUESTS" -c "$CONNECTIONS" "$target_url" | tee "$out_file" >&2
    rps="$(awk '/Requests\/sec:/ {print $2; exit}' "$out_file")"
  fi

  if [[ -z "$rps" ]]; then
    echo "error: failed to parse requests/sec from $out_file" >&2
    return 1
  fi

  non_2xx="$(awk '/Non-2xx or 3xx responses:/ {print $NF; exit}' "$out_file")"
  socket_connect_errors="$(awk '/Socket errors:/ {print $4; exit}' "$out_file" | tr -d ',')"
  socket_read_errors="$(awk '/Socket errors:/ {print $6; exit}' "$out_file" | tr -d ',')"
  socket_write_errors="$(awk '/Socket errors:/ {print $8; exit}' "$out_file" | tr -d ',')"
  socket_timeout_errors="$(awk '/Socket errors:/ {print $10; exit}' "$out_file" | tr -d ',')"

  non_2xx="${non_2xx:-0}"
  socket_connect_errors="${socket_connect_errors:-0}"
  socket_read_errors="${socket_read_errors:-0}"
  socket_write_errors="${socket_write_errors:-0}"
  socket_timeout_errors="${socket_timeout_errors:-0}"

  if [[ "$non_2xx" != "0" || "$socket_connect_errors" != "0" || "$socket_read_errors" != "0" || "$socket_write_errors" != "0" || "$socket_timeout_errors" != "0" ]]; then
    echo "error: benchmark at $target_url had invalid responses/errors (non2xx=$non_2xx, connect=$socket_connect_errors, read=$socket_read_errors, write=$socket_write_errors, timeout=$socket_timeout_errors)" >&2
    return 1
  fi

  printf "%s\n" "$rps"
}

echo "Running benchmark with $BENCH_TOOL"
rust_rps="$(run_bench "http://127.0.0.1:$RUST_GATEWAY_PORT/" "$TMP_DIR/rust.out")"
nginx_rps="$(run_bench "http://127.0.0.1:$NGINX_PORT/" "$TMP_DIR/nginx.out")"

delta="$(awk -v r="$rust_rps" -v n="$nginx_rps" 'BEGIN { if (n == 0) { print "n/a" } else { printf "%.2f%%", ((r-n)/n)*100 } }')"

printf "\n%-14s | %s\n" "Implementation" "Requests/sec"
printf "%-14s-+-%s\n" "--------------" "-----------"
printf "%-14s | %s\n" "rust-gateway" "$rust_rps"
printf "%-14s | %s\n" "nginx" "$nginx_rps"
printf "%-14s | %s\n" "delta" "$delta"
