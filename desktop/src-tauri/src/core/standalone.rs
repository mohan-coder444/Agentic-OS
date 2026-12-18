// The standalone `nexus-core` binary's shared surface (Stage 3,
// Task 7): flag parsing, the configuration loader, Firebase
// project-id resolution, the replay database guard, and serving the
// auth and chat routers side by side. `bin/nexus-core.rs` is a thin
// shell over this module, exactly as `bin/nexus-gateway.rs` sits on
// the gateway module; everything here is testable without Docker or
// Atlas.
//
// Secret hygiene mirrors the gateway's: errors name the flag, file
// and variable, never a value; the MongoDB URI arrives only through
// the environment (`MONGO_URI`), never a flag; and of the Firebase
// service-account key file only `project_id` is kept — the rest is
// parsed, dropped, and never printed (Decision 6).

use std::fmt;
use std::path::{Path, PathBuf};

use axum::Router;

use super::db::{REPLAY_DATABASE, database_name};
use crate::gateway::config::{RedisTarget, Secret, read_env_file, required};
use crate::server::Server;

/// The `nexus-core` command line. Secrets are never flags: the JWT
/// secret and service key come from the env files, the Redis password
/// from the root env file, and the Atlas URI from `MONGO_URI`.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreArgs {
    pub port_auth: u16,
    pub port_chat: u16,
    pub root_env: PathBuf,
    pub gateway_env: PathBuf,
    pub redis_host: String,
    pub redis_port: u16,
    pub replay: bool,
    pub project_id: Option<String>,
}

fn flag_error(flag: &str) -> String {
    format!("missing or invalid value for {flag}")
}

/// Parses `nexus-core` flags. Every error names the flag only: an
/// unknown argument's value is never echoed, because it might be a
/// secret passed by mistake. Both ports must be present and
/// different; each flag may appear once.
pub fn parse_core_args(raw: &[String]) -> Result<CoreArgs, String> {
    let mut port_auth: Option<u16> = None;
    let mut port_chat: Option<u16> = None;
    let mut root_env: Option<PathBuf> = None;
    let mut gateway_env: Option<PathBuf> = None;
    let mut redis: Option<(String, u16)> = None;
    let mut replay = false;
    let mut project_id: Option<String> = None;

    let mut i = 0;
    while i < raw.len() {
        let flag = raw[i].as_str();
        // `--replay` is the only flag without a value; it never
        // consumes the next argument.
        if flag == "--replay" {
            if replay {
                return Err(format!("duplicate value for {flag}"));
            }
            replay = true;
            i += 1;
            continue;
        }
        let known = matches!(
            flag,
            "--port-auth"
                | "--port-chat"
                | "--root-env"
                | "--gateway-env"
                | "--redis"
                | "--project-id"
        );
        if !known {
            // Deliberately no echo of the offending token.
            return Err("unknown argument".to_string());
        }
        let Some(value) = raw.get(i + 1) else {
            return Err(flag_error(flag));
        };
        match flag {
            "--port-auth" => {
                if port_auth.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                port_auth = Some(value.parse().map_err(|_| flag_error(flag))?);
            }
            "--port-chat" => {
                if port_chat.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                port_chat = Some(value.parse().map_err(|_| flag_error(flag))?);
            }
            "--root-env" => {
                if root_env.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                root_env = Some(PathBuf::from(value));
            }
            "--gateway-env" => {
                if gateway_env.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                gateway_env = Some(PathBuf::from(value));
            }
            "--redis" => {
                if redis.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                let Some((host, port_str)) = value.rsplit_once(':') else {
                    return Err(flag_error(flag));
                };
                match port_str.parse::<u16>() {
                    Ok(p) if !host.is_empty() => redis = Some((host.to_string(), p)),
                    _ => return Err(flag_error(flag)),
                }
            }
            "--project-id" => {
                if project_id.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                project_id = Some(value.clone());
            }
            _ => unreachable!("checked against the known list above"),
        }
        i += 2;
    }

    let port_auth = port_auth.ok_or_else(|| flag_error("--port-auth"))?;
    let port_chat = port_chat.ok_or_else(|| flag_error("--port-chat"))?;
    if port_auth == port_chat {
        return Err("--port-auth and --port-chat must be different ports".to_string());
    }
    let (redis_host, redis_port) = redis.ok_or_else(|| flag_error("--redis"))?;
    Ok(CoreArgs {
        port_auth,
        port_chat,
        root_env: root_env.ok_or_else(|| flag_error("--root-env"))?,
        gateway_env: gateway_env.ok_or_else(|| flag_error("--gateway-env"))?,
        redis_host,
        redis_port,
        replay,
        project_id,
    })
}

/// A configuration failure. The message names a file, a variable or a
/// flag — never a secret value — so it is safe to print on stderr.
#[derive(Clone, Debug)]
pub struct CoreConfigError {
    message: String,
}

impl CoreConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CoreConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CoreConfigError {}

/// Everything `nexus-core` needs once loaded. `Debug` redacts the
/// secrets (via `Secret`); the project id is not a secret.
#[derive(Clone)]
pub struct CoreConfig {
    pub jwt_secret: Secret,
    pub service_key: Secret,
    pub redis: RedisTarget,
    pub project_id: String,
}

impl fmt::Debug for CoreConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreConfig")
            .field("jwt_secret", &self.jwt_secret)
            .field("service_key", &self.service_key)
            .field("redis", &self.redis)
            .field("project_id", &self.project_id)
            .finish()
    }
}

/// Loads the shared configuration the same way the gateway does:
/// `JWT_SECRET` from the gateway env file, `NEXUS_SERVICE_KEY` and
/// `REDIS_PASSWORD` from the root env file. An empty `REDIS_PASSWORD`
/// means Redis needs no AUTH. `project_id_flag` and
/// `project_id_env` feed [`resolve_project_id`].
pub fn load_core_config(
    gateway_env: &Path,
    root_env: &Path,
    redis: (&str, u16),
    project_id_flag: Option<&str>,
    project_id_env: Option<&str>,
) -> Result<CoreConfig, CoreConfigError> {
    let gateway_values =
        read_env_file(gateway_env).map_err(|e| CoreConfigError::new(e.to_string()))?;
    let root_values = read_env_file(root_env).map_err(|e| CoreConfigError::new(e.to_string()))?;
    let jwt_secret = required(&gateway_values, "JWT_SECRET", gateway_env)
        .map_err(|e| CoreConfigError::new(e.to_string()))?;
    let service_key = required(&root_values, "NEXUS_SERVICE_KEY", root_env)
        .map_err(|e| CoreConfigError::new(e.to_string()))?;
    let password = root_values
        .get("REDIS_PASSWORD")
        .filter(|value| !value.is_empty())
        .map(|value| Secret::new(value.clone()));
    let project_id = resolve_project_id(project_id_flag, project_id_env, root_env)?;
    Ok(CoreConfig {
        jwt_secret: Secret::new(jwt_secret),
        service_key: Secret::new(service_key),
        redis: RedisTarget {
            host: redis.0.to_string(),
            port: redis.1,
            password,
        },
        project_id,
    })
}

/// Resolves the Firebase project id (Decision 6): the `--project-id`
/// flag, else the `FIREBASE_PROJECT_ID` process environment variable
/// (the explicit standalone overrides), else the selected project's
/// `backend/services/auth/.env` `FIREBASE_PROJECT_ID`, else the
/// `project_id` field of
/// `<root>/backend/services/auth/serviceAccountKey.json`, where the
/// root is the folder holding the root env file. A missing auth env
/// file, or an absent/blank value in it, falls through; an existing
/// but unreadable auth env fails safely instead of silently falling
/// through to a disagreeing key file. Empty strings count as absent
/// at every step. Of the key file only `project_id` survives; errors
/// name the file and the variable/field and carry no values.
pub fn resolve_project_id(
    flag: Option<&str>,
    env: Option<&str>,
    root_env: &Path,
) -> Result<String, CoreConfigError> {
    if let Some(value) = flag.filter(|value| !value.is_empty()) {
        return Ok(value.to_string());
    }
    if let Some(value) = env.filter(|value| !value.is_empty()) {
        return Ok(value.to_string());
    }
    let unavailable = |file: &Path| {
        CoreConfigError::new(format!(
            "project_id is unavailable from {}; set FIREBASE_PROJECT_ID or pass --project-id",
            file.display()
        ))
    };
    let Some(root) = root_env.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(CoreConfigError::new(format!(
            "project_id is unavailable: {} has no project folder",
            root_env.display()
        )));
    };
    let auth_env = root
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env");
    match read_env_file(&auth_env) {
        Ok(values) => {
            if let Some(value) = values
                .get("FIREBASE_PROJECT_ID")
                .filter(|value| !value.is_empty())
            {
                return Ok(value.clone());
            }
        }
        Err(_) if auth_env.exists() => {
            return Err(CoreConfigError::new(format!(
                "FIREBASE_PROJECT_ID could not be read from {}; \
                 set FIREBASE_PROJECT_ID or pass --project-id",
                auth_env.display()
            )));
        }
        Err(_) => {}
    }
    let key_file = root
        .join("backend")
        .join("services")
        .join("auth")
        .join("serviceAccountKey.json");
    let content = std::fs::read_to_string(&key_file).map_err(|_| unavailable(&key_file))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&content).map_err(|_| unavailable(&key_file))?;
    parsed
        .get("project_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| unavailable(&key_file))
}

/// The Atlas URI, from the environment only. The caller passes
/// `std::env::var("MONGO_URI")`; a missing or empty value is an error
/// naming the variable.
pub fn mongo_uri_from_env(value: Option<&str>) -> Result<Secret, CoreConfigError> {
    match value.filter(|value| !value.is_empty()) {
        Some(uri) => Ok(Secret::new(uri)),
        None => Err(CoreConfigError::new(
            "MONGO_URI is missing or empty in the environment",
        )),
    }
}

/// The replay guard (Decision 13), decided purely from the URI's
/// database name before any network use: in replay mode only
/// `nexus_rust_record` is accepted. The message names the expected
/// database and nothing from the URI.
pub fn check_replay_database(uri: &str, replay: bool) -> Result<(), CoreConfigError> {
    if replay && database_name(uri) != REPLAY_DATABASE {
        return Err(CoreConfigError::new(format!(
            "--replay refuses any database but {REPLAY_DATABASE}"
        )));
    }
    Ok(())
}

/// Both services, bound. Dropping or shutting down stops them.
pub struct CoreServers {
    auth: Server,
    chat: Server,
}

impl fmt::Debug for CoreServers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreServers")
            .field("auth_port", &self.auth.port())
            .field("chat_port", &self.chat.port())
            .finish_non_exhaustive()
    }
}

impl CoreServers {
    pub fn auth_port(&self) -> u16 {
        self.auth.port()
    }

    pub fn chat_port(&self) -> u16 {
        self.chat.port()
    }

    pub async fn shutdown(self) {
        self.auth.shutdown().await;
        self.chat.shutdown().await;
    }
}

/// Serves the auth and chat routers, each on both loopback addresses
/// or neither (the Stage 1/2 bind). All or nothing across the pair:
/// if the chat bind fails, the auth listeners are shut down before
/// the error returns, so a failed start leaves no port held.
pub async fn serve_core(
    auth: Router,
    chat: Router,
    auth_port: u16,
    chat_port: u16,
) -> Result<CoreServers, crate::server::Error> {
    let auth_server = crate::server::serve_router(auth, auth_port).await?;
    match crate::server::serve_router(chat, chat_port).await {
        Ok(chat_server) => Ok(CoreServers {
            auth: auth_server,
            chat: chat_server,
        }),
        Err(error) => {
            auth_server.shutdown().await;
            Err(error)
        }
    }
}
