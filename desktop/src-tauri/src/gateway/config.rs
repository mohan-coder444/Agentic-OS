// Gateway configuration: the JWT secret, the Redis target, the local
// service key, the four upstream URIs and the CORS allowlist. Secrets are
// read from the project's `.env` files and never logged: `Debug` redacts
// them, and errors name the file and the variable, never a value.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use axum::http::Uri;

/// A secret value. `Debug` prints `[redacted]`; there is deliberately no
/// `Display`, so a secret cannot land in a log line by formatting.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Backwards-compatible name from the plan brief.
pub type SecretString = Secret;

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// The four services the gateway fronts, by their loopback URIs.
#[derive(Clone, Debug)]
pub struct Upstreams {
    pub auth: Uri,
    pub chat: Uri,
    pub agent: Uri,
    pub cookbook: Uri,
}

/// Where the session store lives. An absent password means no AUTH.
#[derive(Clone)]
pub struct RedisTarget {
    pub host: String,
    pub port: u16,
    pub password: Option<Secret>,
}

impl fmt::Debug for RedisTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &self.password)
            .finish()
    }
}

/// Everything the gateway needs once running. Replacing a whole
/// `GatewayConfig` (via `Gateway::configure`) swaps the running gateway
/// atomically; there is no partial reconfiguration.
#[derive(Clone)]
pub struct GatewayConfig {
    pub jwt_secret: Secret,
    pub redis: RedisTarget,
    pub service_key: Secret,
    pub upstreams: Upstreams,
    pub allowed_origins: Vec<String>,
}

impl fmt::Debug for GatewayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayConfig")
            .field("jwt_secret", &self.jwt_secret)
            .field("redis", &self.redis)
            .field("service_key", &self.service_key)
            .field("upstreams", &self.upstreams)
            .field("allowed_origins", &self.allowed_origins)
            .finish()
    }
}

/// RC3's default CORS allowlist (`FRONTEND_URLS` unset in index.js falls
/// back to the Vite dev origin; the desktop UI origin is the other one).
pub const DEFAULT_ORIGINS: [&str; 2] = ["http://localhost:5173", "http://localhost:4321"];

#[derive(Debug)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    fn new(message: String) -> Self {
        Self { message }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl GatewayConfig {
    /// Reads `JWT_SECRET` from `gateway_env`, and `REDIS_PASSWORD` and
    /// `NEXUS_SERVICE_KEY` from `root_env`. A missing or empty required
    /// variable is an error naming the file and the variable — never the
    /// value. An empty `REDIS_PASSWORD` means Redis needs no AUTH.
    pub fn from_env_files(
        gateway_env: &Path,
        root_env: &Path,
        redis: (&str, u16),
        upstreams: Upstreams,
        allowed_origins: Vec<String>,
    ) -> Result<Self, ConfigError> {
        let gateway_values = read_env_file(gateway_env)?;
        let root_values = read_env_file(root_env)?;
        let jwt_secret = required(&gateway_values, "JWT_SECRET", gateway_env)?;
        let service_key = required(&root_values, "NEXUS_SERVICE_KEY", root_env)?;
        let password = root_values
            .get("REDIS_PASSWORD")
            .filter(|value| !value.is_empty())
            .map(|value| Secret::new(value.clone()));
        Ok(Self {
            jwt_secret: Secret::new(jwt_secret),
            redis: RedisTarget {
                host: redis.0.to_string(),
                port: redis.1,
                password,
            },
            service_key: Secret::new(service_key),
            upstreams,
            allowed_origins,
        })
    }
}

pub(crate) fn required(
    values: &HashMap<String, String>,
    name: &str,
    file: &Path,
) -> Result<String, ConfigError> {
    values
        .get(name)
        .filter(|value| !value.is_empty())
        .cloned()
        .ok_or_else(|| {
            ConfigError::new(format!("{name} is missing or empty in {}", file.display()))
        })
}

pub(crate) fn read_env_file(path: &Path) -> Result<HashMap<String, String>, ConfigError> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| ConfigError::new(format!("could not read {}: {error}", path.display())))?;
    Ok(parse_env(&content))
}

// dotenv-shaped parsing: `KEY=value` lines, an optional `export ` prefix,
// `#` comments, surrounding single or double quotes stripped, CRLF
// tolerated, and an unquoted trailing ` #` comment cut off.
fn parse_env(content: &str) -> HashMap<String, String> {
    let mut values: HashMap<String, String> = HashMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let mut value = value.trim();
        let quoted = value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')));
        if quoted {
            value = &value[1..value.len() - 1];
        } else if let Some(comment) = value.find(" #") {
            value = value[..comment].trim_end();
        }
        values.insert(key.to_string(), value.to_string());
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dotenv_shapes() {
        let parsed = parse_env(
            "# comment\r\nexport A=1\r\nB=\"two\"\nC='three'\nD=four # trailing\n\nE=\nNOEQUALS\n",
        );
        assert_eq!(parsed.get("A").map(String::as_str), Some("1"));
        assert_eq!(parsed.get("B").map(String::as_str), Some("two"));
        assert_eq!(parsed.get("C").map(String::as_str), Some("three"));
        assert_eq!(parsed.get("D").map(String::as_str), Some("four"));
        assert_eq!(parsed.get("E").map(String::as_str), Some(""));
        assert!(!parsed.contains_key("NOEQUALS"));
    }

    #[test]
    fn debug_redacts_every_secret() {
        let cfg = GatewayConfig {
            jwt_secret: Secret::new("jwt-value"),
            redis: RedisTarget {
                host: "127.0.0.1".into(),
                port: 6379,
                password: Some(Secret::new("redis-value")),
            },
            service_key: Secret::new("key-value"),
            upstreams: Upstreams {
                auth: "http://127.0.0.1:8001".parse().expect("uri"),
                chat: "http://127.0.0.1:8002".parse().expect("uri"),
                agent: "http://127.0.0.1:8003".parse().expect("uri"),
                cookbook: "http://127.0.0.1:8004".parse().expect("uri"),
            },
            allowed_origins: vec![],
        };
        let debug = format!("{cfg:?}");
        for secret in ["jwt-value", "redis-value", "key-value"] {
            assert!(!debug.contains(secret), "Debug leaked a secret");
        }
    }
}
