use crate::error::{GatewayError, GatewayResult};
use http::Uri;
use serde::Deserialize;
use std::{collections::HashMap, fs, path::PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub global: GlobalConfig,
    #[serde(default)]
    pub routes: Vec<RouteConfig>,
    #[serde(default)]
    pub health_check: HealthCheckConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GlobalConfig {
    #[serde(default = "default_bind_address")]
    pub bind_address: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_worker_threads")]
    pub worker_threads: usize,
    #[serde(default = "default_global_timeout_ms")]
    pub global_timeout_ms: u64,
    #[serde(default = "default_shutdown_timeout_secs")]
    pub shutdown_timeout_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouteConfig {
    pub path_prefix: String,
    pub upstream: String,
    #[serde(default)]
    pub rate_limit: Option<RateLimitConfig>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub headers: HeadersConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RateLimitConfig {
    pub requests_per_second: u64,
    pub burst_size: u64,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct HeadersConfig {
    #[serde(default)]
    pub add_request: HashMap<String, String>,
    #[serde(default)]
    pub remove_request: Vec<String>,
    #[serde(default)]
    pub add_response: HashMap<String, String>,
    #[serde(default)]
    pub remove_response: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HealthCheckConfig {
    #[serde(default = "default_health_enabled")]
    pub enabled: bool,
    #[serde(default = "default_health_path")]
    pub path: String,
    #[serde(default)]
    pub check_upstreams: bool,
    #[serde(default = "default_health_upstream_timeout_ms")]
    pub upstream_timeout_ms: u64,
}

fn default_bind_address() -> String {
    "0.0.0.0".to_string()
}

fn default_port() -> u16 {
    3000
}

fn default_worker_threads() -> usize {
    4
}

fn default_global_timeout_ms() -> u64 {
    30_000
}

fn default_shutdown_timeout_secs() -> u64 {
    30
}

fn default_health_enabled() -> bool {
    true
}

fn default_health_path() -> String {
    "/healthz".to_string()
}

fn default_health_upstream_timeout_ms() -> u64 {
    1_000
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            bind_address: default_bind_address(),
            port: default_port(),
            worker_threads: default_worker_threads(),
            global_timeout_ms: default_global_timeout_ms(),
            shutdown_timeout_secs: default_shutdown_timeout_secs(),
        }
    }
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            enabled: default_health_enabled(),
            path: default_health_path(),
            check_upstreams: false,
            upstream_timeout_ms: default_health_upstream_timeout_ms(),
        }
    }
}

impl Config {
    pub fn from_file(path: impl Into<PathBuf>) -> GatewayResult<Self> {
        let path = path.into();
        let raw = fs::read_to_string(&path).map_err(|err| {
            GatewayError::ConfigError(format!("failed to read {}: {err}", path.display()))
        })?;
        Self::from_toml_str(&raw)
    }

    pub fn from_toml_str(raw: &str) -> GatewayResult<Self> {
        let config: Config = toml::from_str(raw)
            .map_err(|err| GatewayError::ConfigError(format!("failed to parse TOML: {err}")))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> GatewayResult<()> {
        if self.global.worker_threads == 0 {
            return Err(GatewayError::ConfigError(
                "global.worker_threads must be > 0".to_string(),
            ));
        }

        if self.global.global_timeout_ms == 0 {
            return Err(GatewayError::ConfigError(
                "global.global_timeout_ms must be > 0".to_string(),
            ));
        }

        if self.global.shutdown_timeout_secs == 0 {
            return Err(GatewayError::ConfigError(
                "global.shutdown_timeout_secs must be > 0".to_string(),
            ));
        }

        if !self.health_check.path.starts_with('/') {
            return Err(GatewayError::ConfigError(
                "health_check.path must start with '/'".to_string(),
            ));
        }

        for route in &self.routes {
            route.validate()?;
        }

        Ok(())
    }

    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.global.bind_address, self.global.port)
    }
}

impl RouteConfig {
    pub fn upstream_uri(&self) -> GatewayResult<Uri> {
        self.upstream.parse::<Uri>().map_err(|err| {
            GatewayError::ConfigError(format!("invalid upstream URI '{}' : {err}", self.upstream))
        })
    }

    fn validate(&self) -> GatewayResult<()> {
        if !self.path_prefix.starts_with('/') {
            return Err(GatewayError::ConfigError(format!(
                "route.path_prefix '{}' must start with '/'",
                self.path_prefix
            )));
        }

        let uri = self.upstream_uri()?;
        match uri.scheme_str() {
            Some("http") => {}
            Some(other) => {
                return Err(GatewayError::ConfigError(format!(
                    "unsupported upstream scheme '{other}' for route '{}' (http only)",
                    self.path_prefix
                )));
            }
            None => {
                return Err(GatewayError::ConfigError(format!(
                    "upstream URI '{}' must include scheme",
                    self.upstream
                )));
            }
        }

        if uri.authority().is_none() {
            return Err(GatewayError::ConfigError(format!(
                "upstream URI '{}' must include host",
                self.upstream
            )));
        }

        if let Some(limit) = &self.rate_limit {
            if limit.requests_per_second == 0 {
                return Err(GatewayError::ConfigError(format!(
                    "requests_per_second must be > 0 for route '{}'",
                    self.path_prefix
                )));
            }
            if limit.burst_size == 0 {
                return Err(GatewayError::ConfigError(format!(
                    "burst_size must be > 0 for route '{}'",
                    self.path_prefix
                )));
            }
        }

        if let Some(timeout_ms) = self.timeout_ms
            && timeout_ms == 0
        {
            return Err(GatewayError::ConfigError(format!(
                "timeout_ms must be > 0 for route '{}'",
                self.path_prefix
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_config() {
        let raw = r#"
            [global]
            bind_address = "127.0.0.1"
            port = 8080
            worker_threads = 2
            global_timeout_ms = 5000
            shutdown_timeout_secs = 5

            [health_check]
            enabled = true
            path = "/healthz"
            check_upstreams = false

            [[routes]]
            path_prefix = "/api"
            upstream = "http://127.0.0.1:8081"
            timeout_ms = 2000

            [routes.rate_limit]
            requests_per_second = 5
            burst_size = 10

            [routes.headers]
            add_request = { x-added = "1" }
            remove_request = ["x-secret"]
        "#;

        let config = Config::from_toml_str(raw).expect("config should parse");
        assert_eq!(config.global.port, 8080);
        assert_eq!(config.routes.len(), 1);
        assert_eq!(config.routes[0].path_prefix, "/api");
    }

    #[test]
    fn rejects_invalid_upstream_scheme() {
        let raw = r#"
            [[routes]]
            path_prefix = "/api"
            upstream = "https://example.com"
        "#;

        let err = Config::from_toml_str(raw).expect_err("should fail");
        assert!(err.to_string().contains("http only"));
    }

    #[test]
    fn rejects_invalid_health_path() {
        let raw = r#"
            [health_check]
            path = "healthz"

            [[routes]]
            path_prefix = "/api"
            upstream = "http://127.0.0.1:8081"
        "#;

        let err = Config::from_toml_str(raw).expect_err("should fail");
        assert!(err.to_string().contains("health_check.path"));
    }

    #[test]
    fn reads_from_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");

        std::fs::write(
            &path,
            r#"
            [[routes]]
            path_prefix = "/api"
            upstream = "http://127.0.0.1:8081"
            "#,
        )
        .expect("write config");

        let config = Config::from_file(std::path::Path::new(&path)).expect("config should load");
        assert_eq!(config.routes.len(), 1);
    }
}
