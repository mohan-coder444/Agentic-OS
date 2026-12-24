// The standalone `nexus-core` binary's shared surface (Stage 3,
// Task 7): flag parsing, the configuration loader, Firebase
// project-id resolution, the replay database guard, and serving the
// auth and chat routers side by side. `bin/nexus-core.rs` is a thin
// shell over this module; everything here is testable without Docker or
// Atlas.
//
// Secret hygiene mirrors the gateway's: errors name the flag, file
// and variable, never a value; the MongoDB URI arrives only through
// the environment (`MONGO_URI`), never a flag; and of the Firebase
// service-account key file only `project_id` is kept — the rest is
// parsed, dropped, and never printed (Decision 6).

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;

use super::cookbook::hardware::{HardwareProbe, WindowsProbe, fixed_probe_from_file};
use super::cookbook::paths::CookbookPaths;
use super::cookbook::tls::{TlsMaterial, ensure_material};
use super::db::{REPLAY_DATABASE, database_name};
use crate::gateway::config::{Secret, Upstreams, read_env_file, required};
use crate::gateway::upstream_uri;
use crate::server::Server;

/// The Cookbook quartet: the two ports it listens on, the state root the
/// routes keep their files in, and where the host's Ollama answers. All
/// four flags travel together or not at all.
#[derive(Debug, Clone, PartialEq)]
pub struct CookbookArgs {
    pub port: u16,
    pub port_tls: u16,
    pub state_dir: PathBuf,
    pub ollama_port: u16,
}

/// The `nexus-core` command line. Secrets are never flags: the JWT
/// secret and service key come from the env files and the Atlas URI from
/// `MONGO_URI`.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreArgs {
    pub port_auth: u16,
    pub port_chat: u16,
    pub root_env: PathBuf,
    pub gateway_env: PathBuf,
    /// The in-process gateway's port (`--gateway-port`); `None` serves no
    /// gateway.
    pub gateway_port: Option<u16>,
    /// Where the session store keeps its file (`--sessions-file`); `None`
    /// means `default_sessions_file`.
    pub sessions_file: Option<PathBuf>,
    pub replay: bool,
    pub project_id: Option<String>,
    /// The Cookbook quartet, or `None` when the binary serves only auth
    /// and chat.
    pub cookbook: Option<CookbookArgs>,
    /// The recorded hardware profile `--replay` scores against. Refused
    /// outside replay, because the real probe must read this machine.
    pub hardware_profile: Option<PathBuf>,
    /// The vector listener's port (`--vectors-port`, default 8007).
    pub vectors_port: u16,
    /// Where the vector store keeps its file (`--vectors-dir`); `None`
    /// means `default_vectors_dir`.
    pub vectors_dir: Option<PathBuf>,
}

/// The vector listener's default port.
pub const DEFAULT_VECTORS_PORT: u16 = 8007;

/// `%LOCALAPPDATA%\Nexus AI\Vectors`, derived from the given value of
/// `LOCALAPPDATA` (never hard-coded); `None` when it is unset or empty.
pub fn default_vectors_dir(local_app_data: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let base = local_app_data.filter(|value| !value.is_empty())?;
    Some(PathBuf::from(base).join("Nexus AI").join("Vectors"))
}

/// The agent's loopback port the in-process gateway forwards to: the
/// app-launched Node agent sidecar.
pub const GATEWAY_AGENT_PORT: u16 = 8003;
/// The agent port under `--replay`: the replay starter's native Node agent
/// (`rust/stage5/start-rust-core.mjs`), clear of the app's 8003.
pub const REPLAY_AGENT_PORT: u16 = 18103;
/// The Cookbook port the gateway forwards to when `--port-cookbook` is absent.
pub const GATEWAY_COOKBOOK_PORT: u16 = 8004;

/// Where the in-process gateway forwards: auth and chat are this process's
/// own listeners, Cookbook is `--port-cookbook` (or 8004 without it), and
/// the agent is the Node sidecar on 8003, or the replay starter's agent on
/// 18103 under `--replay`.
pub fn gateway_upstreams(args: &CoreArgs) -> Upstreams {
    let host = "127.0.0.1";
    let agent_port = if args.replay {
        REPLAY_AGENT_PORT
    } else {
        GATEWAY_AGENT_PORT
    };
    Upstreams {
        auth: upstream_uri(host, args.port_auth),
        chat: upstream_uri(host, args.port_chat),
        agent: upstream_uri(host, agent_port),
        cookbook: upstream_uri(
            host,
            args.cookbook
                .as_ref()
                .map_or(GATEWAY_COOKBOOK_PORT, |cookbook| cookbook.port),
        ),
    }
}

/// What `nexus-core` was asked to do. `--init-tls` is an early mode: it
/// creates the Cookbook's certificate material and exits without reading
/// any env file, touching Mongo or binding a port, so the replay starter
/// can run it before Compose mounts `cert.pem`.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // built once per process, never stored in bulk
pub enum CoreCommand {
    Serve(CoreArgs),
    InitTls { state_dir: PathBuf },
}

fn flag_error(flag: &str) -> String {
    format!("missing or invalid value for {flag}")
}

/// Whether `--init-tls` sits where a flag belongs. A token in a value
/// position (`--cookbook-state-dir --init-tls`) is a value, never a mode
/// switch, so it must not start the early mode. `--replay` is the only
/// value-less serving flag; every other token consumes the one after it, and
/// an unknown token is left for the serving parser to refuse without echo.
fn init_tls_in_flag_position(raw: &[String]) -> bool {
    let mut i = 0;
    while i < raw.len() {
        let flag = raw[i].as_str();
        if flag == "--init-tls" {
            return true;
        }
        i += if flag == "--replay" { 1 } else { 2 };
    }
    false
}

/// Parses the whole `nexus-core` command line: `--init-tls` in flag position
/// selects the early mode, anything else is the serving mode.
pub fn parse_core_command(raw: &[String]) -> Result<CoreCommand, String> {
    if init_tls_in_flag_position(raw) {
        let state_dir = parse_init_tls_args(raw)?;
        return Ok(CoreCommand::InitTls { state_dir });
    }
    parse_core_args(raw).map(CoreCommand::Serve)
}

/// Parses `--init-tls`: it accepts `--cookbook-state-dir` and nothing else,
/// because the mode must not need ports, env files or a database. Errors
/// name the flag and never the value.
fn parse_init_tls_args(raw: &[String]) -> Result<PathBuf, String> {
    let mut state_dir: Option<PathBuf> = None;
    let mut init_tls = false;
    let mut i = 0;
    while i < raw.len() {
        let flag = raw[i].as_str();
        match flag {
            "--init-tls" => {
                if init_tls {
                    return Err(format!("duplicate value for {flag}"));
                }
                init_tls = true;
                i += 1;
            }
            "--cookbook-state-dir" => {
                if state_dir.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                let Some(value) = raw.get(i + 1) else {
                    return Err(flag_error(flag));
                };
                // A value that looks like a flag is refused: it must never
                // become a directory named after one.
                if value.is_empty() || value.starts_with("--") {
                    return Err(flag_error(flag));
                }
                state_dir = Some(PathBuf::from(value));
                i += 2;
            }
            // The offending token itself is never echoed: it could be a
            // secret passed by mistake.
            _ if flag.starts_with("--") => {
                return Err(format!(
                    "--init-tls accepts only --cookbook-state-dir, not {flag}"
                ));
            }
            _ => return Err("unknown argument".to_string()),
        }
    }
    debug_assert!(init_tls, "the early mode was entered without --init-tls");
    state_dir.ok_or_else(|| flag_error("--cookbook-state-dir"))
}

/// Parses `nexus-core` flags. Every error names the flag only: an
/// unknown argument's value is never echoed, because it might be a
/// secret passed by mistake. Both base ports must be present and
/// different; each flag may appear once. The Cookbook quartet is all or
/// nothing, and all four ports must differ.
pub fn parse_core_args(raw: &[String]) -> Result<CoreArgs, String> {
    let mut port_auth: Option<u16> = None;
    let mut port_chat: Option<u16> = None;
    let mut root_env: Option<PathBuf> = None;
    let mut gateway_env: Option<PathBuf> = None;
    let mut gateway_port: Option<u16> = None;
    let mut sessions_file: Option<PathBuf> = None;
    let mut replay = false;
    let mut project_id: Option<String> = None;
    let mut port_cookbook: Option<u16> = None;
    let mut port_cookbook_tls: Option<u16> = None;
    let mut cookbook_state_dir: Option<PathBuf> = None;
    let mut ollama_port: Option<u16> = None;
    let mut hardware_profile: Option<PathBuf> = None;
    let mut vectors_port: Option<u16> = None;
    let mut vectors_dir: Option<PathBuf> = None;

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
                | "--gateway-port"
                | "--sessions-file"
                | "--project-id"
                | "--port-cookbook"
                | "--port-cookbook-tls"
                | "--cookbook-state-dir"
                | "--ollama-port"
                | "--hardware-profile"
                | "--vectors-port"
                | "--vectors-dir"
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
            "--gateway-port" => {
                if gateway_port.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                gateway_port = Some(value.parse().map_err(|_| flag_error(flag))?);
            }
            "--sessions-file" => {
                if sessions_file.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                if value.is_empty() || value.starts_with("--") {
                    return Err(flag_error(flag));
                }
                sessions_file = Some(PathBuf::from(value));
            }
            "--project-id" => {
                if project_id.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                project_id = Some(value.clone());
            }
            "--port-cookbook" => {
                if port_cookbook.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                port_cookbook = Some(value.parse().map_err(|_| flag_error(flag))?);
            }
            "--port-cookbook-tls" => {
                if port_cookbook_tls.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                port_cookbook_tls = Some(value.parse().map_err(|_| flag_error(flag))?);
            }
            "--cookbook-state-dir" => {
                if cookbook_state_dir.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                cookbook_state_dir = Some(PathBuf::from(value));
            }
            "--ollama-port" => {
                if ollama_port.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                ollama_port = Some(value.parse().map_err(|_| flag_error(flag))?);
            }
            "--hardware-profile" => {
                if hardware_profile.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                hardware_profile = Some(PathBuf::from(value));
            }
            "--vectors-port" => {
                if vectors_port.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                vectors_port = Some(value.parse().map_err(|_| flag_error(flag))?);
            }
            "--vectors-dir" => {
                if vectors_dir.is_some() {
                    return Err(format!("duplicate value for {flag}"));
                }
                if value.is_empty() || value.starts_with("--") {
                    return Err(flag_error(flag));
                }
                vectors_dir = Some(PathBuf::from(value));
            }
            _ => unreachable!("checked against the known list above"),
        }
        i += 2;
    }

    let port_auth = port_auth.ok_or_else(|| flag_error("--port-auth"))?;
    let port_chat = port_chat.ok_or_else(|| flag_error("--port-chat"))?;

    let cookbook = match (
        port_cookbook,
        port_cookbook_tls,
        cookbook_state_dir,
        ollama_port,
    ) {
        (None, None, None, None) => None,
        (Some(port), Some(port_tls), Some(state_dir), Some(ollama_port)) => Some(CookbookArgs {
            port,
            port_tls,
            state_dir,
            ollama_port,
        }),
        (port, port_tls, state_dir, ollama_port) => {
            // A partial set is refused: name the first flag that is missing
            // in canonical order, never a value.
            let missing = [
                ("--port-cookbook", port.is_some()),
                ("--port-cookbook-tls", port_tls.is_some()),
                ("--cookbook-state-dir", state_dir.is_some()),
                ("--ollama-port", ollama_port.is_some()),
            ]
            .into_iter()
            .find(|(_, present)| !present)
            .map(|(flag, _)| flag)
            .expect("a partial quartet has a missing flag");
            return Err(flag_error(missing));
        }
    };

    // Replay scores against a recorded profile; the real probe reads this
    // machine and has no business in a replay.
    if hardware_profile.is_some() && !replay {
        return Err("--hardware-profile needs --replay".to_string());
    }

    let vectors_port = vectors_port.unwrap_or(DEFAULT_VECTORS_PORT);
    let mut ports = vec![
        ("--port-auth", port_auth),
        ("--port-chat", port_chat),
        ("--vectors-port", vectors_port),
    ];
    if let Some(port) = gateway_port {
        ports.push(("--gateway-port", port));
    }
    if let Some(cookbook) = &cookbook {
        ports.push(("--port-cookbook", cookbook.port));
        ports.push(("--port-cookbook-tls", cookbook.port_tls));
    }
    for (index, (flag, port)) in ports.iter().enumerate() {
        if let Some((other_flag, _)) = ports[index + 1..]
            .iter()
            .find(|(_, other_port)| other_port == port)
        {
            return Err(format!("{flag} and {other_flag} must be different ports"));
        }
    }

    Ok(CoreArgs {
        port_auth,
        port_chat,
        root_env: root_env.ok_or_else(|| flag_error("--root-env"))?,
        gateway_env: gateway_env.ok_or_else(|| flag_error("--gateway-env"))?,
        gateway_port,
        sessions_file,
        replay,
        project_id,
        cookbook,
        hardware_profile,
        vectors_port,
        vectors_dir,
    })
}

/// The state root's paths, with `CookbookPaths`' link and shape rules
/// applied. Kept here so the binary and the tests share one definition.
pub fn cookbook_paths(state_dir: &Path) -> io::Result<CookbookPaths> {
    CookbookPaths::new(state_dir.to_path_buf())
}

/// `--init-tls`: ensures `<state-dir>\tls\{cert.pem,key.pem}` exist and
/// returns them. `state_dir` is the Cookbook state root, exactly as the
/// desktop passes it to `CookbookPaths::new`.
pub fn init_tls_material(state_dir: &Path) -> io::Result<TlsMaterial> {
    ensure_material(&cookbook_paths(state_dir)?.tls_dir())
}

/// Chooses the hardware probe: the pinned profile in replay (which must be
/// given), the real Windows probe otherwise. Errors name the flag only.
pub fn cookbook_probe(
    replay: bool,
    profile: Option<&Path>,
) -> Result<Arc<dyn HardwareProbe>, String> {
    if !replay {
        return Ok(Arc::new(WindowsProbe::discover()));
    }
    match profile {
        Some(path) => fixed_probe_from_file(path)
            .map(|probe| Arc::new(probe) as Arc<dyn HardwareProbe>)
            .map_err(|error| format!("--hardware-profile: {error}")),
        None => Err("--replay needs --hardware-profile for the Cookbook".to_string()),
    }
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
    pub project_id: String,
}

impl fmt::Debug for CoreConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreConfig")
            .field("jwt_secret", &self.jwt_secret)
            .field("service_key", &self.service_key)
            .field("project_id", &self.project_id)
            .finish()
    }
}

/// Loads the shared configuration the same way the gateway does:
/// `JWT_SECRET` from the gateway env file and `NEXUS_SERVICE_KEY` from the
/// root env file. `project_id_flag` and `project_id_env` feed
/// [`resolve_project_id`].
pub fn load_core_config(
    gateway_env: &Path,
    root_env: &Path,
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
    let project_id = resolve_project_id(project_id_flag, project_id_env, root_env)?;
    Ok(CoreConfig {
        jwt_secret: Secret::new(jwt_secret),
        service_key: Secret::new(service_key),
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
    cookbook: Option<Server>,
    cookbook_tls: Option<Server>,
}

impl fmt::Debug for CoreServers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreServers")
            .field("auth_port", &self.auth.port())
            .field("chat_port", &self.chat.port())
            .field("cookbook_port", &self.cookbook_port())
            .field("cookbook_tls_port", &self.cookbook_tls_port())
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

    /// The Cookbook HTTP port, when the quartet was given.
    pub fn cookbook_port(&self) -> Option<u16> {
        self.cookbook.as_ref().map(Server::port)
    }

    /// The Cookbook read-only TLS port, when the quartet was given.
    pub fn cookbook_tls_port(&self) -> Option<u16> {
        self.cookbook_tls.as_ref().map(Server::port)
    }

    pub async fn shutdown(self) {
        self.auth.shutdown().await;
        self.chat.shutdown().await;
        if let Some(cookbook) = self.cookbook {
            cookbook.shutdown().await;
        }
        if let Some(cookbook_tls) = self.cookbook_tls {
            cookbook_tls.shutdown().await;
        }
    }
}

/// Serves the gateway on `port` inside this process, forwarding to this
/// process's own auth and chat listeners and reading sessions from the same
/// `sessions` store the auth router writes. `nexus-core --gateway-port`
/// calls this after the core listeners are up.
pub async fn serve_core_gateway(
    args: &CoreArgs,
    port: u16,
    jwt_secret: Secret,
    service_key: Secret,
    sessions: Arc<super::session_store::SessionStore>,
) -> Result<Server, crate::server::Error> {
    let gateway = crate::gateway::Gateway::new();
    gateway.configure(crate::gateway::GatewayConfig {
        jwt_secret,
        sessions,
        service_key,
        upstreams: gateway_upstreams(args),
        allowed_origins: crate::gateway::DEFAULT_ORIGINS
            .iter()
            .map(|origin| origin.to_string())
            .collect(),
    });
    crate::gateway::serve_gateway(gateway, port).await
}
/// Serves the keyed vector routes on both loopbacks of `port`. The caller
/// shuts the returned server down with the others.
pub async fn serve_vectors(router: Router, port: u16) -> Result<Server, crate::server::Error> {
    crate::server::serve_router(router, port).await
}

/// The Cookbook pair: the full keyed router on HTTP for the gateway, the
/// read-only gate around that same router on TLS for the agent, and
/// where each listens. The certificate `material` is the one `--init-tls`
/// wrote, so both the listener and the agent's trust anchor agree.
pub struct CookbookServe {
    pub http: Router,
    pub tls: Router,
    pub port: u16,
    pub tls_port: u16,
    pub material: TlsMaterial,
}

/// Serves auth and chat, each on both loopback addresses or neither (the
/// Stage 1/2 bind). All or nothing across the pair: if the chat bind fails,
/// the auth listeners are shut down before the error returns, so a failed
/// start leaves no port held.
pub async fn serve_core(
    auth: Router,
    chat: Router,
    auth_port: u16,
    chat_port: u16,
) -> Result<CoreServers, crate::server::Error> {
    serve_core_with_cookbook(auth, chat, auth_port, chat_port, None).await
}

/// [`serve_core`] plus the optional Cookbook pair. The Cookbook pair is all
/// or nothing within itself — if either bind fails, the one that did bind is
/// shut down — and the whole set is all or nothing: a failed Cookbook bind
/// releases the HTTP port and the auth and chat servers too.
pub async fn serve_core_with_cookbook(
    auth: Router,
    chat: Router,
    auth_port: u16,
    chat_port: u16,
    cookbook: Option<CookbookServe>,
) -> Result<CoreServers, crate::server::Error> {
    let auth_server = crate::server::serve_router(auth, auth_port).await?;
    let chat_server = match crate::server::serve_router(chat, chat_port).await {
        Ok(chat_server) => chat_server,
        Err(error) => {
            auth_server.shutdown().await;
            return Err(error);
        }
    };
    let Some(cookbook) = cookbook else {
        return Ok(CoreServers {
            auth: auth_server,
            chat: chat_server,
            cookbook: None,
            cookbook_tls: None,
        });
    };
    let cookbook_server = match crate::server::serve_router(cookbook.http, cookbook.port).await {
        Ok(server) => server,
        Err(error) => {
            chat_server.shutdown().await;
            auth_server.shutdown().await;
            return Err(error);
        }
    };
    match crate::server::serve_tls_router(cookbook.tls, cookbook.tls_port, &cookbook.material).await
    {
        Ok(cookbook_tls) => Ok(CoreServers {
            auth: auth_server,
            chat: chat_server,
            cookbook: Some(cookbook_server),
            cookbook_tls: Some(cookbook_tls),
        }),
        Err(error) => {
            cookbook_server.shutdown().await;
            chat_server.shutdown().await;
            auth_server.shutdown().await;
            Err(error)
        }
    }
}
