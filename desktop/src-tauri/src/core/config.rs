// Desktop core configuration (Task 8): everything the in-app auth and
// chat services need, read from the project folder's env files. The
// Mongo URI comes from `backend/services/auth/.env`, the JWT secret
// from `backend/gateway/.env`, and the service key plus the Redis
// password from the root `.env` — the same root password Compose turns
// into the containers' `REDIS_URL`, on loopback here. The Firebase
// project id follows Decision 6 (auth env first, then the key file's
// `project_id` only), via the standalone resolver with no flag or
// process-environment override. Errors name the file and variable
// only; `Debug` redacts every secret, as the gateway's does.

use std::fmt;
use std::path::Path;

use super::standalone::resolve_project_id;
use crate::gateway::config::{RedisTarget, Secret, read_env_file, required};

/// The Redis port on loopback, as Compose publishes it.
pub const REDIS_PORT: u16 = 6379;

/// Everything the desktop core needs once loaded. Distinct from the
/// standalone binary's `standalone::CoreConfig` (no Mongo URI there:
/// that binary takes the URI from the environment only).
#[derive(Clone)]
pub struct CoreConfig {
    pub mongo_uri: Secret,
    pub jwt_secret: Secret,
    pub redis: RedisTarget,
    pub service_key: Secret,
    pub project_id: String,
}

impl fmt::Debug for CoreConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreConfig")
            .field("mongo_uri", &self.mongo_uri)
            .field("jwt_secret", &self.jwt_secret)
            .field("redis", &self.redis)
            .field("service_key", &self.service_key)
            .field("project_id", &self.project_id)
            .finish()
    }
}

/// A configuration failure. The message names a file and a variable —
/// never a value — so it is safe to show.
#[derive(Debug)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

fn map(error: crate::gateway::ConfigError) -> ConfigError {
    ConfigError::new(error.to_string())
}

/// Loads the core configuration from `project_folder`. A missing or
/// empty required variable is an error naming its file and variable.
pub fn load(project_folder: &Path) -> Result<CoreConfig, ConfigError> {
    let root_env = project_folder.join(".env");
    let gateway_env = project_folder.join("backend").join("gateway").join(".env");
    let auth_env = project_folder
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env");

    let gateway_values = read_env_file(&gateway_env).map_err(map)?;
    let auth_values = read_env_file(&auth_env).map_err(map)?;
    let root_values = read_env_file(&root_env).map_err(map)?;

    let jwt_secret = required(&gateway_values, "JWT_SECRET", &gateway_env).map_err(map)?;
    let mongo_uri = required(&auth_values, "MONGO_URI", &auth_env).map_err(map)?;
    let service_key = required(&root_values, "NEXUS_SERVICE_KEY", &root_env).map_err(map)?;
    // An absent or empty `REDIS_PASSWORD` means Redis needs no AUTH,
    // exactly as the gateway loader treats it.
    let password = root_values
        .get("REDIS_PASSWORD")
        .filter(|value| !value.is_empty())
        .map(|value| Secret::new(value.clone()));

    // No flag and no process environment in the desktop app: the auth
    // env file, then the service-account file's `project_id` only.
    let project_id = resolve_project_id(None, None, &root_env)
        .map_err(|error| ConfigError::new(error.to_string()))?;

    Ok(CoreConfig {
        mongo_uri: Secret::new(mongo_uri),
        jwt_secret: Secret::new(jwt_secret),
        redis: RedisTarget {
            host: "127.0.0.1".to_string(),
            port: REDIS_PORT,
            password,
        },
        service_key: Secret::new(service_key),
        project_id,
    })
}
