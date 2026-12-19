// Service controls: the project folder setting, the four-service health
// probe, the gateway config loader, the service key and docker compose.
// They reproduce RC3's desktop/settings.js, health.js and docker.js,
// including every code and message the services gate shows.

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::core::lifecycle::{CoreHandle, CoreState, PortHolderChecker};
use crate::gateway::{
    ConfigError, DEFAULT_ORIGINS, Gateway, GatewayConfig, Upstreams, upstream_uri,
};
use crate::policy::base64url;

const SETTINGS_FILE: &str = "settings.json";
const COMPOSE_TIMEOUT: Duration = Duration::from_secs(300);
/// The port the in-app gateway listens on.
pub const GATEWAY_PORT: u16 = 8005;
/// The ports the in-app auth and chat services listen on.
pub const AUTH_PORT: u16 = 8001;
/// The chat port (see `AUTH_PORT`).
pub const CHAT_PORT: u16 = 8002;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTH_TTL: Duration = Duration::from_secs(5);
/// Bound for the old-gateway `docker ps` check: long enough for a healthy
/// daemon to answer, short enough to never stall the bind-retry loop.
const GATEWAY_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// The four services the gate waits for, in the order it names a failure.
pub const SERVICE_NAMES: [&str; 4] = ["auth", "chat", "agent", "cookbook"];
const SERVICE_PORTS: [u16; 4] = [AUTH_PORT, CHAT_PORT, 8003, 8004];
const REDIS_PORT: u16 = 6379;

/// The result of a service action, as RC3 returned it to the renderer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub ok: bool,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_folder: Option<String>,
}

impl Outcome {
    pub fn succeeded(code: &str, message: &str) -> Self {
        Self {
            ok: true,
            code: code.into(),
            message: message.into(),
            project_folder: None,
        }
    }

    pub fn failed(code: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: code.into(),
            message: message.into(),
            project_folder: None,
        }
    }
}

// --- Settings ------------------------------------------------------------

/// settings.json in the app's data folder: `{ "projectFolder": ... }`.
#[derive(Debug, Clone)]
pub struct Settings {
    dir: PathBuf,
}

impl Settings {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn file(&self) -> PathBuf {
        self.dir.join(SETTINGS_FILE)
    }

    /// The configured folder, or None when unset, unreadable or not a
    /// non-empty string. (RC3 passed any truthy JSON value through; only a
    /// string can name a folder.)
    pub fn project_folder(&self) -> Option<PathBuf> {
        let text = std::fs::read_to_string(self.file()).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        match value.get("projectFolder")? {
            serde_json::Value::String(folder) if !folder.is_empty() => Some(PathBuf::from(folder)),
            _ => None,
        }
    }

    pub fn set_project_folder(&self, folder: &Path) -> io::Result<()> {
        let folder = folder.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "folder path is not Unicode")
        })?;
        std::fs::create_dir_all(&self.dir)?;
        let text = serde_json::to_string_pretty(&serde_json::json!({ "projectFolder": folder }))
            .map_err(io::Error::other)?;
        std::fs::write(self.file(), text)
    }
}

// --- Health --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub reachable: bool,
    pub detail: String,
}

/// How the in-app gateway's own listener stands. Until it is listening the
/// services gate cannot be reachable, whatever the four services say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayState {
    /// No bind attempt has finished yet. Transient by construction: the
    /// first attempt settles it within milliseconds, and it must never be
    /// reported as a failure merely because it has not run yet.
    Starting,
    Listening,
    PortBusy {
        by_docker_gateway: bool,
    },
    Failed,
}

impl GatewayState {
    /// The gate detail for a gateway that is not listening, or `None` when
    /// it is: the exact texts the start screen shows.
    pub fn unavailable_detail(&self) -> Option<String> {
        match self {
            GatewayState::Starting => Some("The gateway is starting.".into()),
            GatewayState::Listening => None,
            GatewayState::PortBusy {
                by_docker_gateway: true,
            } => Some(
                "The old Docker gateway is still running on port 8005. \
                 Click Start services to replace it."
                    .into(),
            ),
            GatewayState::PortBusy {
                by_docker_gateway: false,
            } => Some("Another program is using port 8005.".into()),
            GatewayState::Failed => Some("The gateway could not start.".into()),
        }
    }
}

/// `GET /api` on each of the four services, cached briefly so a renderer
/// that asks on every render does not hammer them. The gate is reachable
/// only when all four answer 200.
pub struct Health {
    addrs: [SocketAddr; 4],
    timeout: Duration,
    ttl: Duration,
    cache: Mutex<Option<(Instant, Status)>>,
}

impl Health {
    /// The real services: auth, chat, agent and cookbook on loopback.
    pub fn services() -> Self {
        Self::new_services(
            SERVICE_PORTS.map(|port| SocketAddr::from((Ipv4Addr::LOCALHOST, port))),
            HEALTH_TIMEOUT,
            HEALTH_TTL,
        )
    }

    pub fn new_services(addrs: [SocketAddr; 4], timeout: Duration, ttl: Duration) -> Self {
        Self {
            addrs,
            timeout,
            ttl,
            cache: Mutex::new(None),
        }
    }

    pub fn addrs(&self) -> [SocketAddr; 4] {
        self.addrs
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Forget the cached answer: the stack was just started or stopped.
    pub fn invalidate(&self) {
        *self.lock() = None;
    }

    /// The four-service answer, without the gateway-listener state.
    pub async fn status(&self) -> Status {
        if let Some((at, status)) = self.lock().as_ref()
            && at.elapsed() < self.ttl
        {
            return status.clone();
        }
        let answers = futures_util::future::join_all(self.addrs.iter().map(|addr| async move {
            matches!(
                tokio::time::timeout(self.timeout, probe(*addr)).await,
                Ok(Ok(200))
            )
        }))
        .await;
        let status = match SERVICE_NAMES
            .iter()
            .zip(answers.iter())
            .find(|(_, up)| !**up)
            .map(|(name, _)| *name)
        {
            None => Status {
                reachable: true,
                detail: "Gateway is running.".into(),
            },
            Some(name) => Status {
                reachable: false,
                detail: format!("The {name} service is not running."),
            },
        };
        *self.lock() = Some((Instant::now(), status.clone()));
        status
    }

    /// The gate answer when the gateway-only listener state is known
    /// (the core assumed listening). Kept for the Stage 2 callers.
    pub async fn status_with_gateway_state(&self, state: GatewayState) -> Status {
        self.status_with_states(state, CoreState::Listening, CoreState::Listening)
            .await
    }

    /// The gate answer with every in-app listener state known.
    /// Precedence: the gateway, then a busy auth or chat port (the old
    /// Docker containers answer their `/api`, but the gate must still
    /// say so and offer Start services — the renderer leaves on
    /// `reachable` alone), then a starting/failed core port, then the
    /// four real service probes. A listener that has not bound is
    /// never probed at all.
    pub async fn status_with_states(
        &self,
        gateway: GatewayState,
        auth: CoreState,
        chat: CoreState,
    ) -> Status {
        if let Some(detail) = gateway.unavailable_detail() {
            return Status {
                reachable: false,
                detail,
            };
        }
        if let Some(detail) = auth.busy_detail("auth", AUTH_PORT) {
            return Status {
                reachable: false,
                detail,
            };
        }
        if let Some(detail) = chat.busy_detail("chat", CHAT_PORT) {
            return Status {
                reachable: false,
                detail,
            };
        }
        if let Some(detail) = auth.unavailable_detail("auth", AUTH_PORT) {
            return Status {
                reachable: false,
                detail,
            };
        }
        if let Some(detail) = chat.unavailable_detail("chat", CHAT_PORT) {
            return Status {
                reachable: false,
                detail,
            };
        }
        self.status().await
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(Instant, Status)>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

async fn probe(addr: SocketAddr) -> io::Result<u16> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!("GET /api HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut head = Vec::with_capacity(256);
    let mut buf = [0u8; 256];
    while !head.windows(2).any(|w| w == b"\r\n") {
        let n = stream.read(&mut buf).await?;
        if n == 0 || head.len() > 8192 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid HTTP response",
            ));
        }
        head.extend_from_slice(&buf[..n]);
    }
    let line = String::from_utf8_lossy(&head);
    let mut parts = line.split(' ');
    match (
        parts.next(),
        parts.next().and_then(|c| c.parse::<u16>().ok()),
    ) {
        (Some(version), Some(code)) if version.starts_with("HTTP/1.") => Ok(code),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid HTTP response",
        )),
    }
}

// (The single-gateway probe's Node-style error codes are gone with it: the
// four-service gate names the first service that is not running instead.)

// --- Docker --------------------------------------------------------------

/// How `docker compose` is run: always the fixed binary, arguments and
/// bound. Nothing about it is chosen by the renderer.
#[derive(Debug, Clone)]
pub struct Compose {
    binary: PathBuf,
    timeout: Duration,
    env: Vec<(OsString, OsString)>,
}

impl Compose {
    pub fn docker() -> Self {
        Self::with_binary("docker", COMPOSE_TIMEOUT)
    }

    pub fn with_binary(binary: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            binary: binary.into(),
            timeout,
            env: Vec::new(),
        }
    }

    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    // The binary is spawned directly, never through a shell: a shell turns a
    // missing `docker` into an ordinary failure with a "not recognized"
    // message, and the gate must tell the two apart.
    async fn run(&self, folder: &Path, args: &[&str]) -> Run {
        let mut command = tokio::process::Command::new(&self.binary);
        command
            .args(args)
            .current_dir(folder)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Run::SpawnFailed(error),
        };
        // Dropping the unfinished wait drops the child, which kills it.
        match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Err(_) => Run::Finished {
                success: false,
                stdout: String::new(),
                stderr: "docker compose timed out after 5 minutes.".into(),
            },
            Ok(Err(error)) => Run::Finished {
                success: false,
                stdout: String::new(),
                stderr: error.to_string(),
            },
            Ok(Ok(output)) => Run::Finished {
                success: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
        }
    }

    /// Whether the old Docker gateway container currently holds port 8005.
    /// Asked once per gateway bind-retry cycle, never on the UI thread.
    pub async fn docker_gateway_holds_port(&self) -> bool {
        self.docker_gateway_holds_port_with_timeout(GATEWAY_CHECK_TIMEOUT)
            .await
    }

    /// `docker_gateway_holds_port` with an explicit bound, for tests. The
    /// check gets its own short timeout — never the 300 s compose timeout,
    /// so a hung docker cannot stall the bind-retry loop — and runs in the
    /// temp dir, a folder that always exists (`docker ps` with global
    /// filters does not depend on the working folder). A timeout or any
    /// error reports not-held.
    pub async fn docker_gateway_holds_port_with_timeout(&self, timeout: Duration) -> bool {
        self.docker_service_holds_port_with_timeout("gateway", GATEWAY_PORT, timeout)
            .await
    }

    /// Whether a container of `service` currently publishes `port`.
    /// Asked once per core bind-retry cycle, never on the UI thread.
    pub async fn docker_service_holds_port(&self, service: &str, port: u16) -> bool {
        self.docker_service_holds_port_with_timeout(service, port, GATEWAY_CHECK_TIMEOUT)
            .await
    }

    /// `docker_service_holds_port` with an explicit bound, for tests.
    pub async fn docker_service_holds_port_with_timeout(
        &self,
        service: &str,
        port: u16,
        timeout: Duration,
    ) -> bool {
        let bounded = Compose {
            timeout,
            ..self.clone()
        };
        let label = format!("label=com.docker.compose.service={service}");
        let publish = format!("publish={port}");
        matches!(
            bounded
                .run(
                    &std::env::temp_dir(),
                    &[
                        "ps",
                        "--filter",
                        label.as_str(),
                        "--filter",
                        publish.as_str(),
                        "--format",
                        "{{.Names}}",
                    ],
                )
                .await,
            Run::Finished {
                success: true,
                stdout,
                ..
            } if !stdout.trim().is_empty()
        )
    }
}

impl PortHolderChecker for Compose {
    fn docker_holds<'a>(
        &'a self,
        service: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move { self.docker_service_holds_port(service, port).await })
    }
}

enum Run {
    SpawnFailed(io::Error),
    Finished {
        success: bool,
        stdout: String,
        stderr: String,
    },
}

fn classify(run: Run) -> Option<Outcome> {
    let stderr = match run {
        Run::Finished { success: true, .. } => return None,
        Run::SpawnFailed(error) if error.kind() == io::ErrorKind::NotFound => {
            return Some(Outcome::failed(
                "docker-missing",
                "Docker Desktop is not installed on this machine.",
            ));
        }
        Run::SpawnFailed(error) => error.to_string(),
        Run::Finished { stderr, .. } => stderr,
    };
    let lower = stderr.to_lowercase();
    if lower.contains("cannot connect to the docker daemon")
        || lower.contains("docker daemon is not running")
    {
        return Some(Outcome::failed(
            "docker-not-running",
            "Docker Desktop is not running. Start it and try again.",
        ));
    }
    let message = stderr.trim();
    Some(Outcome::failed(
        "compose-failed",
        if message.is_empty() {
            "docker compose failed."
        } else {
            message
        },
    ))
}

pub fn start_without_folder() -> Outcome {
    Outcome::failed(
        "no-project-folder",
        "Choose the Nexus AI project folder first.",
    )
}

fn folder_missing() -> Outcome {
    Outcome::failed(
        "project-folder-missing",
        "The project folder no longer exists. Choose it again.",
    )
}

// Spawning in a folder that has gone fails with the same NotFound a missing
// binary gives, so the folder is checked first.
fn existing(folder: &Path) -> bool {
    std::fs::metadata(folder).is_ok_and(|m| m.is_dir())
}

/// Loads the gateway config from a project folder: `JWT_SECRET` from
/// `backend/gateway/.env`, the service key (and Redis password) from the
/// root `.env`, Redis on loopback and the four services at 8001–8004.
/// Errors name the file and the variable, never a value.
pub fn load_gateway_config(project_folder: &Path) -> Result<GatewayConfig, ConfigError> {
    GatewayConfig::from_env_files(
        &project_folder.join("backend").join("gateway").join(".env"),
        &project_folder.join(".env"),
        ("127.0.0.1", REDIS_PORT),
        Upstreams {
            auth: upstream_uri("127.0.0.1", 8001),
            chat: upstream_uri("127.0.0.1", 8002),
            agent: upstream_uri("127.0.0.1", 8003),
            cookbook: upstream_uri("127.0.0.1", 8004),
        },
        DEFAULT_ORIGINS.iter().map(|s| s.to_string()).collect(),
    )
}

/// Whether the gateway key/loader work should be (re)tried now: a failed
/// config load is cached for the health TTL (per folder) so the renderer
/// polling `status()` does not hammer the disk. The configurer also
/// remembers which folder's configuration is currently loaded, so picking
/// a different project folder reloads (or clears) instead of silently
/// keeping the previous folder's secrets.
pub struct GatewayConfigurer {
    ttl: Duration,
    last_attempt: Mutex<Option<(Instant, PathBuf)>>,
    loaded_folder: Mutex<Option<PathBuf>>,
}

impl GatewayConfigurer {
    pub fn new() -> Self {
        Self::with_ttl(HEALTH_TTL)
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            last_attempt: Mutex::new(None),
            loaded_folder: Mutex::new(None),
        }
    }

    /// Records that `folder`'s configuration is the one now loaded (the
    /// startServices path, which loads through `start_services` itself).
    pub fn note_loaded(&self, folder: &Path) {
        *self
            .loaded_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(folder.to_path_buf());
    }

    /// The folder whose configuration is currently loaded, if any.
    pub fn loaded_folder(&self) -> Option<PathBuf> {
        self.loaded_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Loads `folder`'s config when the gateway is unconfigured or a
    /// different folder's config is loaded — at most once per TTL per
    /// folder, successful or not. A failed load for a different folder
    /// clears the gateway rather than keeping the old folder's secrets.
    pub fn try_configure(&self, gateway: &Gateway, folder: Option<&Path>) {
        let Some(folder) = folder else { return };
        let loaded = self.loaded_folder();
        let needs_load = !gateway.is_configured() || loaded.as_deref() != Some(folder);
        if !needs_load {
            return;
        }
        {
            let mut last = self
                .last_attempt
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((at, path)) = last.as_ref()
                && path == folder
                && at.elapsed() < self.ttl
            {
                return;
            }
            *last = Some((Instant::now(), folder.to_path_buf()));
        }
        match load_gateway_config(folder) {
            Ok(config) => {
                gateway.configure(config);
                if gateway.is_configured() {
                    self.note_loaded(folder);
                } else if loaded.as_deref() != Some(folder) {
                    // configure() refused (empty secret — load_gateway_config
                    // already rejects those, so this is belt-and-braces): a
                    // different folder must not keep the old secrets.
                    gateway.clear();
                    self.forget_loaded();
                }
            }
            Err(_) => {
                if loaded.as_deref() != Some(folder) && gateway.is_configured() {
                    gateway.clear();
                    self.forget_loaded();
                }
            }
        }
    }

    fn forget_loaded(&self) {
        *self
            .loaded_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Forget the cached attempt and the loaded folder: the next `status()`
    /// reloads the settings folder's configuration at once (the
    /// pick-folder path).
    pub fn invalidate(&self) {
        *self
            .last_attempt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.forget_loaded();
    }
}

impl Default for GatewayConfigurer {
    fn default() -> Self {
        Self::new()
    }
}

/// The core twin of `GatewayConfigurer`: the same TTL, folder memory
/// and clear-on-failure behavior, applied to
/// `core::lifecycle::CoreHandle`. Folder configuration is a unit —
/// `window.rs` drives both configurers from the same folder, so a
/// failed change clears the gateway's credentials and the core's
/// database together.
pub struct CoreConfigurer {
    ttl: Duration,
    last_attempt: Mutex<Option<(Instant, PathBuf)>>,
    loaded_folder: Mutex<Option<PathBuf>>,
}

impl CoreConfigurer {
    pub fn new() -> Self {
        Self::with_ttl(HEALTH_TTL)
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            last_attempt: Mutex::new(None),
            loaded_folder: Mutex::new(None),
        }
    }

    /// Records that `folder`'s configuration is the one now loaded
    /// (the startServices path, which loads through `start_services`
    /// itself).
    pub fn note_loaded(&self, folder: &Path) {
        *self
            .loaded_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(folder.to_path_buf());
    }

    /// The folder whose configuration is currently loaded, if any.
    pub fn loaded_folder(&self) -> Option<PathBuf> {
        self.loaded_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Loads `folder`'s core config when the core is unconfigured or a
    /// different folder's config is loaded — at most once per TTL per
    /// folder, successful or not. A failed load for a different folder
    /// clears the core rather than keeping the old folder's database.
    pub async fn try_configure(&self, core: &CoreHandle, folder: Option<&Path>) {
        let Some(folder) = folder else { return };
        let loaded = self.loaded_folder();
        let needs_load = !core.is_configured() || loaded.as_deref() != Some(folder);
        if !needs_load {
            return;
        }
        {
            let mut last = self
                .last_attempt
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((at, path)) = last.as_ref()
                && path == folder
                && at.elapsed() < self.ttl
            {
                return;
            }
            *last = Some((Instant::now(), folder.to_path_buf()));
        }
        match crate::core::config::load(folder) {
            Ok(config) => {
                core.apply_config(config).await;
                if core.is_configured() {
                    self.note_loaded(folder);
                } else if loaded.as_deref() != Some(folder) {
                    core.clear();
                    self.forget_loaded();
                }
            }
            Err(_) => {
                if loaded.as_deref() != Some(folder) && core.is_configured() {
                    core.clear();
                    self.forget_loaded();
                }
            }
        }
    }

    fn forget_loaded(&self) {
        *self
            .loaded_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Forget the cached attempt and the loaded folder: the next
    /// `status()` reloads the settings folder's configuration at once
    /// (the pick-folder path).
    pub fn invalidate(&self) {
        *self
            .last_attempt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.forget_loaded();
    }
}

impl Default for CoreConfigurer {
    fn default() -> Self {
        Self::new()
    }
}

/// What `ensure_service_key` did. The key value itself is never returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    Created,
    Present,
}

fn new_service_key() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| io::Error::other("the random source is unavailable"))?;
    Ok(base64url(&bytes))
}

/// The path an atomic write should replace: the canonical target when
/// `path` is a symlink, `path` itself otherwise (including when it does
/// not exist yet and is about to be created).
fn write_target(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path),
        Ok(_) => Ok(path.to_path_buf()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(error),
    }
}

/// Writes `bytes` to `path` atomically: a temp file in the same folder,
/// renamed over the target, so a crash cannot leave a half-written `.env`.
fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;

    write_atomically_with(path, |file| {
        file.write_all(bytes)?;
        file.flush()
    })
}

/// `write_atomically` with the writer step injectable, so tests can fail
/// the write after the temp file exists. Any failure after the temp file
/// was created must remove it again: it holds a (partial) copy of the
/// target — secrets included — and must never be left in the folder.
fn write_atomically_with<F>(path: &Path, write: F) -> io::Result<()>
where
    F: FnOnce(&mut std::fs::File) -> io::Result<()>,
{
    // A symlinked target (the owner's runtime folder links its `.env` files
    // to the originals) must stay a link: resolving it and renaming over the
    // real file changes the original and keeps edits propagating, instead
    // of replacing the link with a regular file. A dangling link is an
    // error (canonicalize fails) — never create its missing target here.
    let target = write_target(path)?;
    let dir = target.parent().unwrap_or_else(|| Path::new(""));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".env".to_string());
    let mut last_error = None;
    for _ in 0..4 {
        let mut random = [0u8; 8];
        getrandom::fill(&mut random)
            .map_err(|_| io::Error::other("the random source is unavailable"))?;
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let tmp = dir.join(format!(".{name}.tmp-{}-{suffix}", std::process::id()));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // Name collision: we created nothing, so nothing to remove.
                last_error = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        let written = write(&mut file);
        drop(file);
        if let Err(error) = written {
            // The temp file holds a (partial) copy of the target, secrets
            // included: it must never outlive a failed write.
            let _ = std::fs::remove_file(&tmp);
            return Err(error);
        }
        match std::fs::rename(&tmp, &target) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("could not create a temporary file")))
}

const SERVICE_KEY_PREFIX: &[u8] = b"NEXUS_SERVICE_KEY=";

/// The first `NEXUS_SERVICE_KEY=` line as (start, end excluding the CR of a
/// CRLF terminator, value after `=`), mirroring `ensure-service-key.mjs`'s
/// first-line-startswith rule.
fn find_service_key_line(content: &[u8]) -> Option<(usize, usize, &[u8])> {
    let mut start = 0usize;
    loop {
        let newline = content[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|offset| start + offset);
        let mut end = newline.unwrap_or(content.len());
        if newline.is_some() && end > start && content[end - 1] == b'\r' {
            end -= 1; // the CR of a CRLF terminator stays with the terminator
        }
        if let Some(value) = content[start..end].strip_prefix(SERVICE_KEY_PREFIX) {
            return Some((start, end, value));
        }
        start = newline? + 1;
    }
}

/// Whether the root `.env` already carries a non-empty `NEXUS_SERVICE_KEY`
/// — the read-only twin of `ensure_service_key`'s Present detection. Never
/// writes; an unreadable or missing file simply has no key yet.
pub fn key_present(root_env: &Path) -> bool {
    let Ok(content) = std::fs::read(root_env) else {
        return false;
    };
    find_service_key_line(&content)
        .is_some_and(|(_, _, value)| value.iter().any(|b| !b.is_ascii_whitespace()))
}

/// Makes sure the root `.env` carries a non-empty `NEXUS_SERVICE_KEY`
/// (32 random bytes, base64url without padding), with the same rules as
/// `scripts/ensure-service-key.mjs`: a present line is left alone, an empty
/// one is filled in place, a missing one is appended on its own line with
/// the file's line ending, and a missing file is created. Every other byte
/// is unchanged. The value is never logged or returned.
pub fn ensure_service_key(root_env: &Path) -> io::Result<KeyOutcome> {
    let content = match std::fs::read(root_env) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let eol: &[u8] = if content.windows(2).any(|w| w == b"\r\n") {
        b"\r\n"
    } else {
        b"\n"
    };

    if let Some((start, end, value)) = find_service_key_line(&content) {
        if value.iter().any(|b| !b.is_ascii_whitespace()) {
            return Ok(KeyOutcome::Present);
        }
        let mut out = Vec::with_capacity(content.len() + 48);
        out.extend_from_slice(&content[..start]);
        out.extend_from_slice(SERVICE_KEY_PREFIX);
        out.extend_from_slice(new_service_key()?.as_bytes());
        out.extend_from_slice(&content[end..]);
        write_atomically(root_env, &out)?;
        return Ok(KeyOutcome::Created);
    }

    let mut out = content;
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.extend_from_slice(eol);
    }
    out.extend_from_slice(SERVICE_KEY_PREFIX);
    out.extend_from_slice(new_service_key()?.as_bytes());
    out.extend_from_slice(eol);
    write_atomically(root_env, &out)?;
    Ok(KeyOutcome::Created)
}

// `compose rm -sf gateway auth chat` may fail simply because no such
// service or container exists (nothing to retire); only that failure
// is ignored.
fn is_no_such_service(run: &Run) -> bool {
    let Run::Finished {
        success: false,
        stderr,
        ..
    } = run
    else {
        return false;
    };
    let lower = stderr.to_lowercase();
    lower.contains("no such service")
        || lower.contains("no such container")
        || (lower.contains("does not exist")
            && (lower.contains("service") || lower.contains("container")))
        || (lower.contains("doesn't exist")
            && (lower.contains("service") || lower.contains("container")))
}

pub async fn start_services(
    compose: &Compose,
    folder: Option<&Path>,
    gateway: &Gateway,
    core: &CoreHandle,
) -> Outcome {
    let Some(folder) = folder else {
        return start_without_folder();
    };
    if !existing(folder) {
        return folder_missing();
    }
    // The services refuse every keyed route without this key, so it must
    // exist before compose reads the folder's `.env`.
    if ensure_service_key(&folder.join(".env")).is_err() {
        return Outcome::failed(
            "compose-failed",
            "Could not prepare the service key in the project's .env file.",
        );
    }
    // Retire the old Node containers: the app now serves 8005, 8001 and
    // 8002 itself. One command, with the same narrow ignore as Stage 2.
    let retire = compose
        .run(folder, &["compose", "rm", "-sf", "gateway", "auth", "chat"])
        .await;
    let ignored = is_no_such_service(&retire);
    if !ignored && let Some(outcome) = classify(retire) {
        return outcome;
    }
    if let Some(outcome) = classify(compose.run(folder, &["compose", "up", "-d"]).await) {
        return outcome;
    }
    // Folder configuration is a unit: both configurations are loaded
    // before either is installed, and a load failure clears both, so
    // neither the old credentials nor the old database stays available
    // for a folder that cannot load.
    let gateway_config = match load_gateway_config(folder) {
        Ok(config) => config,
        Err(error) => {
            gateway.clear();
            core.clear();
            return Outcome::failed("compose-failed", error.to_string());
        }
    };
    let core_config = match crate::core::config::load(folder) {
        Ok(config) => config,
        Err(error) => {
            gateway.clear();
            core.clear();
            return Outcome::failed("compose-failed", error.to_string());
        }
    };
    gateway.configure(gateway_config);
    core.apply_config(core_config).await;
    Outcome::succeeded("started", "Nexus AI services are starting.")
}

/// Placeholder handed to `compose stop` through the child environment when
/// the folder's `.env` has no key yet: Compose interpolates the whole file
/// for every command, and `${NEXUS_SERVICE_KEY:?...}` would otherwise fail
/// the stop. `compose stop` never recreates containers, so this value can
/// never reach one, and Stop never writes it to `.env`.
const STOP_PLACEHOLDER: &str = "stop-only-placeholder";

pub async fn stop_services(compose: &Compose, folder: Option<&Path>) -> Outcome {
    let Some(folder) = folder else {
        return Outcome::failed("no-project-folder", "No project folder is configured.");
    };
    if !existing(folder) {
        return folder_missing();
    }
    let compose = if key_present(&folder.join(".env")) {
        compose.clone()
    } else {
        compose.clone().env("NEXUS_SERVICE_KEY", STOP_PLACEHOLDER)
    };
    classify(compose.run(folder, &["compose", "stop"]).await)
        .unwrap_or_else(|| Outcome::succeeded("stopped", "Nexus AI services stopped."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nexus-fix1-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn temp_leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect()
    }

    #[test]
    fn a_failed_write_removes_the_temp_file_and_keeps_the_target() {
        let dir = scratch_dir("write-fails");
        let target = dir.join(".env");
        let original = b"ORIGINAL=1\nNEXUS_SERVICE_KEY=existing-test-value\n".to_vec();
        std::fs::write(&target, &original).unwrap();

        let result = write_atomically_with(&target, |file| {
            file.write_all(b"PARTIAL")?;
            Err(io::Error::other("injected write failure"))
        });

        assert!(result.is_err(), "the injected failure is returned");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            original,
            "the target stays byte-identical"
        );
        assert_eq!(
            temp_leftovers(&dir),
            Vec::<String>::new(),
            "no temp copy of the .env is left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_rename_removes_the_temp_file() {
        let dir = scratch_dir("rename-fails");
        // The target is a directory: renaming the temp file over it fails.
        let target = dir.join("a-directory");
        std::fs::create_dir_all(&target).unwrap();

        let result = write_atomically_with(&target, |file| {
            file.write_all(b"contents")?;
            file.flush()
        });

        assert!(result.is_err(), "renaming over a directory fails");
        assert!(target.is_dir(), "the target is untouched");
        assert_eq!(temp_leftovers(&dir), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
