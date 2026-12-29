// Desktop core configuration (Task 8): everything the in-app auth and
// chat services need, read from the project folder's env files. The
// Mongo URI comes from `backend/services/auth/.env`, the JWT secret
// from `backend/gateway/.env`, and the service key from the root
// `.env`. The session store comes from the caller: core and gateway
// share one. The Firebase
// project id follows Decision 6 (auth env first, then the key file's
// `project_id` only), via the standalone resolver with no flag or
// process-environment override. Errors name the file and variable
// only; `Debug` redacts every secret, as the gateway's does.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use super::cookbook::paths::CookbookPaths;
use super::cookbook::tls::{self, TlsMaterial};
use super::session_store::SessionStore;
use super::standalone::resolve_project_id;
use crate::gateway::config::{Secret, read_env_file, required};

/// Everything the desktop core needs once loaded. Distinct from the
/// standalone binary's `standalone::CoreConfig` (no Mongo URI there:
/// that binary takes the URI from the environment only).
#[derive(Clone)]
pub struct CoreConfig {
    pub mongo_uri: Secret,
    pub jwt_secret: Secret,
    pub sessions: Arc<SessionStore>,
    pub service_key: Secret,
    pub project_id: String,
    /// Per-selected-folder Cookbook paths and certificate.
    pub cookbook: Option<CookbookRuntimeConfig>,
    /// Optional Hugging Face token for the selected Cookbook folder.
    pub hf_token: Option<Secret>,
}

/// The filesystem and secret inputs the lifecycle needs to construct the
/// selected folder's Cookbook runtime. `TlsMaterial` redacts its private key
/// in Debug, and `Secret` redacts the token.
#[derive(Clone, Debug)]
pub struct CookbookRuntimeConfig {
    pub paths: CookbookPaths,
    pub tls: TlsMaterial,
}

impl fmt::Debug for CoreConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreConfig")
            .field("mongo_uri", &self.mongo_uri)
            .field("jwt_secret", &self.jwt_secret)
            .field("sessions", &self.sessions)
            .field("service_key", &self.service_key)
            .field("project_id", &self.project_id)
            .field("cookbook", &self.cookbook)
            .field("hf_token", &self.hf_token)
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

/// Checks that `project_folder` holds everything Start needs, without
/// writing anything: a folder that fails here never gets a service key.
/// Errors name the setting and the path inside the folder only.
pub fn validate_selection(project_folder: &Path) -> Result<(), ConfigError> {
    let read = |file: &str| {
        read_env_file(&project_folder.join(file))
            .map_err(|_| ConfigError::new(format!("could not read {file}")))
    };
    let gateway_file = "backend/gateway/.env";
    let auth_file = "backend/services/auth/.env";
    let gateway = read(gateway_file)?;
    required(&gateway, "JWT_SECRET", Path::new(gateway_file)).map_err(map)?;
    let auth = read(auth_file)?;
    required(&auth, "MONGO_URI", Path::new(auth_file)).map_err(map)?;
    read("backend/services/agent/.env")?;
    for optional in [".env", "backend/services/cookbook/.env"] {
        if project_folder.join(optional).exists() {
            read(optional)?;
        }
    }
    resolve_project_id(None, None, &project_folder.join(".env")).map_err(|_| {
        ConfigError::new(
            "FIREBASE_PROJECT_ID is missing. Set it in backend/services/auth/.env or provide \
             backend/services/auth/serviceAccountKey.json with a project_id.",
        )
    })?;
    Ok(())
}

/// Loads the core configuration from `project_folder`. A missing or
/// empty required variable is an error naming its file and variable.
pub fn load(project_folder: &Path, sessions: Arc<SessionStore>) -> Result<CoreConfig, ConfigError> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| ConfigError::new("LOCALAPPDATA is not available for Cookbook state."))?;
    load_with_local_app_data(project_folder, &local_app_data, sessions)
}

/// Loads core configuration and prepares the selected folder's isolated
/// Cookbook state and TLS material. The app calls `load`, which reads
/// `LOCALAPPDATA` once; this explicit form keeps tests out of the real profile.
pub fn load_with_local_app_data(
    project_folder: &Path,
    local_app_data: &Path,
    sessions: Arc<SessionStore>,
) -> Result<CoreConfig, ConfigError> {
    let root_env = project_folder.join(".env");
    let gateway_env = project_folder.join("backend").join("gateway").join(".env");
    let auth_env = project_folder
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env");
    let cookbook_env = project_folder
        .join("backend")
        .join("services")
        .join("cookbook")
        .join(".env");

    let gateway_values = read_env_file(&gateway_env).map_err(map)?;
    let auth_values = read_env_file(&auth_env).map_err(map)?;
    let root_values = read_env_file(&root_env).map_err(map)?;

    let jwt_secret = required(&gateway_values, "JWT_SECRET", &gateway_env).map_err(map)?;
    let mongo_uri = required(&auth_values, "MONGO_URI", &auth_env).map_err(map)?;
    let service_key = required(&root_values, "NEXUS_SERVICE_KEY", &root_env).map_err(map)?;

    // Validate the optional Cookbook env before creating per-folder state.
    // A missing file is supported; a present but unreadable file fails closed.
    let cookbook_values = match read_env_file(&cookbook_env) {
        Ok(values) => values,
        Err(_error) if !cookbook_env.exists() => Default::default(),
        Err(error) => return Err(map(error)),
    };
    // No flag and no process environment in the desktop app: the auth
    // env file, then the service-account file's `project_id` only.
    let project_id = resolve_project_id(None, None, &root_env)
        .map_err(|error| ConfigError::new(error.to_string()))?;
    let paths = CookbookPaths::for_project(local_app_data, project_folder)
        .map_err(|_| ConfigError::new("Could not prepare the selected folder's Cookbook state."))?;
    let tls = tls::ensure_material(&paths.tls_dir()).map_err(|_| {
        ConfigError::new("Could not prepare the selected folder's Cookbook TLS material.")
    })?;
    let hf_token = cookbook_values
        .get("HF_TOKEN")
        .filter(|value| !value.is_empty())
        .map(|value| Secret::new(value.clone()));

    Ok(CoreConfig {
        mongo_uri: Secret::new(mongo_uri),
        jwt_secret: Secret::new(jwt_secret),
        sessions,
        service_key: Secret::new(service_key),
        project_id,
        cookbook: Some(CookbookRuntimeConfig { paths, tls }),
        hf_token,
    })
}
