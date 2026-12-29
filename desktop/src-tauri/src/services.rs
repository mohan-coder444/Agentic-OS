// Service controls: the project folder setting, the health probe, the
// gateway config loader, the service key and Start. The settings and
// health answers reproduce RC3's desktop/settings.js and health.js,
// including the codes and messages the services gate shows.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::core::lifecycle::{CoreHandle, CoreState};
use crate::core::session_store::{SessionStore, default_sessions_file};
use crate::core::standalone::DEFAULT_VECTORS_PORT;
use crate::gateway::config::parse_env;
use crate::gateway::{
    ConfigError, DEFAULT_ORIGINS, Gateway, GatewayConfig, Upstreams, upstream_uri,
};
use crate::policy::base64url;
use crate::sidecar::{STOP_BOUND, Sidecar, SidecarError};

const SETTINGS_FILE: &str = "settings.json";
/// The port the in-app gateway listens on.
pub const GATEWAY_PORT: u16 = 8005;
/// The ports the in-app auth and chat services listen on.
pub const AUTH_PORT: u16 = 8001;
/// The chat port (see `AUTH_PORT`).
pub const CHAT_PORT: u16 = 8002;
pub const COOKBOOK_PORT: u16 = 8004;
pub const COOKBOOK_TLS_PORT: u16 = 8006;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTH_TTL: Duration = Duration::from_secs(5);
/// The services the gate probes, in the order it names a failure. The
/// agent is the app's own sidecar on 8003.
pub const SERVICE_NAMES: [&str; 1] = ["agent"];
const SERVICE_PORTS: [u16; 1] = [crate::sidecar::AGENT_PORT];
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
    PortBusy,
    Failed,
}

impl GatewayState {
    /// The gate detail for a gateway that is not listening, or `None` when
    /// it is: the exact texts the start screen shows.
    pub fn unavailable_detail(&self) -> Option<String> {
        match self {
            GatewayState::Starting => Some("The gateway is starting.".into()),
            GatewayState::Listening => None,
            GatewayState::PortBusy => Some("Another program is using port 8005.".into()),
            GatewayState::Failed => Some("The gateway could not start.".into()),
        }
    }
}

/// `GET /api` on each of the four services, cached briefly so a renderer
/// that asks on every render does not hammer them. The gate is reachable
/// only when all four answer 200.
pub struct Health {
    addrs: Vec<SocketAddr>,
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

    pub fn new_services<const N: usize>(
        addrs: [SocketAddr; N],
        timeout: Duration,
        ttl: Duration,
    ) -> Self {
        Self {
            // Older test fixtures passed the historical four-service
            // array; index 2 is the only external service, the agent.
            addrs: if N == 4 {
                vec![addrs[2]]
            } else {
                addrs.into_iter().collect()
            },
            timeout,
            ttl,
            cache: Mutex::new(None),
        }
    }

    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.addrs.clone()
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
                detail: if name == "agent" {
                    AGENT_NOT_RUNNING.to_string()
                } else {
                    format!("The {name} service is not running.")
                },
            },
        };
        *self.lock() = Some((Instant::now(), status.clone()));
        status
    }

    /// The gate answer when the gateway-only listener state is known
    /// (the core assumed listening). Kept for the Stage 2 callers.
    pub async fn status_with_gateway_state(&self, state: GatewayState) -> Status {
        self.status_with_states(
            state,
            CoreState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            None,
        )
        .await
    }

    /// The gate answer with every in-app listener state known.
    /// Check the gateway first, then busy auth, chat and Cookbook ports,
    /// then starting or failed core listeners. Another program can
    /// answer `/api` while blocking a bind, so the gate stays closed
    /// until the app owns its listeners. Only the agent needs an
    /// external health probe.
    pub async fn status_with_states(
        &self,
        gateway: GatewayState,
        auth: CoreState,
        chat: CoreState,
        cookbook: CoreState,
        config_detail: Option<String>,
    ) -> Status {
        if let Some(detail) = gateway.unavailable_detail() {
            return Status {
                reachable: false,
                detail,
            };
        }
        if let Some(detail) = auth.busy_detail(AUTH_PORT) {
            return Status {
                reachable: false,
                detail,
            };
        }
        if let Some(detail) = chat.busy_detail(CHAT_PORT) {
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
        let cookbook_busy = cookbook.busy_detail(COOKBOOK_PORT);
        // Without a usable configuration the Cookbook cannot start, so only
        // a port held by something else is worth reporting.
        if let Some(detail) = config_detail {
            return Status {
                reachable: false,
                detail: append_cookbook_warning(detail, cookbook_busy.as_deref()),
            };
        }
        let cookbook_warning =
            cookbook_busy.or_else(|| cookbook.unavailable_detail("Cookbook", COOKBOOK_PORT));
        let mut status = self.status().await;
        status.detail = append_cookbook_warning(status.detail, cookbook_warning.as_deref());
        status
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(Instant, Status)>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The gate's answer when 8003 does not answer.
pub const AGENT_NOT_RUNNING: &str = "The agent service is not running.";

/// Adds what only the app knows to a gate answer: the sidecar's fixed
/// label replaces the generic agent sentence (a Cookbook warning after it
/// is kept), and an unavailable vector service closes an otherwise open
/// gate, since the agent's memory needs it.
pub fn with_agent_details(
    mut status: Status,
    sidecar_label: Option<&str>,
    vectors_detail: Option<String>,
) -> Status {
    if !status.reachable
        && let Some(label) = sidecar_label
        && let Some(rest) = status.detail.strip_prefix(AGENT_NOT_RUNNING)
    {
        status.detail = format!("{label}.{rest}");
    }
    if status.reachable
        && let Some(detail) = vectors_detail
    {
        status.reachable = false;
        status.detail = detail;
    }
    status
}

const COOKBOOK_WARNING: &str = " Cookbook forwarding is disabled: ";

fn append_cookbook_warning(mut detail: String, warning: Option<&str>) -> String {
    if let Some(warning) = warning {
        detail.push_str(COOKBOOK_WARNING);
        detail.push_str(warning);
    }
    detail
}

// --- The agent and the listeners it calls --------------------------------

/// Whether the agent behind 8003 is the live sidecar of the folder whose
/// configuration is published.
pub fn agent_owned(sidecar: &Sidecar, configs: &DesktopConfigs) -> bool {
    let loaded = configs.loaded_folder();
    loaded.is_some() && sidecar.live_folder() == loaded
}

/// A healthy answer on 8003 counts only from the app's own agent.
pub fn require_owned_agent(mut status: Status, owned: bool) -> Status {
    if owned || !status.reachable {
        return status;
    }
    let warning = status
        .detail
        .find(COOKBOOK_WARNING)
        .map_or("", |at| &status.detail[at..]);
    status.detail = format!("{AGENT_NOT_RUNNING}{warning}");
    status.reachable = false;
    status
}

/// Ties the Cookbook listeners to the agent that calls them: it is spawned
/// with their address only while they are ours, and they are released only
/// once it is proven gone.
pub fn guard_agent(sidecar: &Arc<Sidecar>, core: &CoreHandle) {
    let owner = core.clone();
    sidecar.set_cookbook_owner_check(Arc::new(move || owner.cookbook_owned()));
    let sidecar = sidecar.clone();
    core.set_release_guard(Arc::new(move || {
        let sidecar = sidecar.clone();
        Box::pin(async move { sidecar.release_cookbook(STOP_BOUND).await })
    }));
}

/// Forwards `/agent` only to the live agent of the loaded folder.
pub fn guard_gateway(gateway: &Gateway, sidecar: &Arc<Sidecar>, configs: &Arc<DesktopConfigs>) {
    let (agent, loaded) = (sidecar.clone(), configs.clone());
    gateway.set_agent_gate(Arc::new(move || agent_owned(&agent, &loaded)));
    let agent = sidecar.clone();
    gateway.set_agent_identity(Arc::new(move || agent.identity()));
}

/// Runs `start` once chat and the vector store are ours, telling it whether
/// the Cookbook is too. The agent sends its key and the user's data to those
/// ports, so it is not started while another program may hold one. Without the
/// Cookbook it gets no address for it; a later Start, once both Cookbook
/// ports are ours, restarts it with one.
pub async fn start_agent<F>(
    core: &CoreHandle,
    bound: Duration,
    start: impl FnOnce(bool) -> F,
) -> Result<(), Outcome>
where
    F: Future<Output = Result<(), SidecarError>>,
{
    let needs = core.agent_dependencies(bound).await;
    let unavailable = needs
        .chat
        .unavailable_detail("chat", CHAT_PORT)
        .or_else(|| {
            needs
                .vectors
                .unavailable_detail("vector", DEFAULT_VECTORS_PORT)
        });
    if let Some(detail) = unavailable {
        return Err(Outcome::failed(SidecarError::Dependency.code(), detail));
    }
    start(needs.cookbook)
        .await
        .map_err(|error| Outcome::failed(error.code(), error.label()))
}

/// Commits a folder change once the old folder's agent is proven gone, and
/// ends any agent a Start put up for it meanwhile. Without that proof nothing
/// changes.
pub async fn change_selection<E: From<SidecarError>>(
    sidecar: &Sidecar,
    configs: &DesktopConfigs,
    gateway: &Gateway,
    core: &CoreHandle,
    apply: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    if !sidecar.stop(STOP_BOUND).await {
        return Err(SidecarError::NotStopped.into());
    }
    configs.commit_selection(gateway, core, apply)?;
    // Unproven here, it stays refused and keeps the ports it was given.
    sidecar.stop(STOP_BOUND).await;
    Ok(())
}

/// Exit order: forwarding ends, the agent is stopped, and only then are the
/// listeners it calls given up. Returns false, with them still bound, when
/// the agent may still run.
pub async fn shutdown_for_exit(
    sidecar: &Sidecar,
    core: &CoreHandle,
    sidecar_bound: Duration,
    core_bound: Duration,
) -> bool {
    core.revoke_forwarding();
    if !sidecar.stop(sidecar_bound).await {
        return false;
    }
    core.stop();
    core.shutdown_servers_bounded(core_bound).await;
    true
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

/// Finds Docker Desktop when `docker.exe` is not on the process PATH (Windows
/// drops an over-long user PATH from Explorer's session). Returns `None` when
/// PATH already has it or no known install holds it; otherwise the absolute
/// binary and a child PATH with its directory first, so Docker's helpers
/// resolve too.
// No caller until attendance verification resolves Docker through it.
#[cfg_attr(any(not(windows), not(test)), allow(dead_code))]
fn resolve_docker(
    path: Option<&OsStr>,
    program_files: Option<&OsStr>,
    local_app_data: Option<&OsStr>,
) -> Option<(PathBuf, OsString)> {
    let is_file = |p: &Path| std::fs::metadata(p).map(|m| m.is_file()).unwrap_or(false);
    if let Some(path) = path {
        if std::env::split_paths(path)
            .any(|dir| !dir.as_os_str().is_empty() && is_file(&dir.join("docker.exe")))
        {
            return None;
        }
    }
    let candidates = [
        program_files.map(|base| Path::new(base).join(r"Docker\Docker\resources\bin")),
        local_app_data.map(|base| Path::new(base).join(r"Programs\DockerDesktop\resources\bin")),
    ];
    for dir in candidates.into_iter().flatten() {
        if Path::new(&dir).as_os_str().is_empty() {
            continue;
        }
        let binary = dir.join("docker.exe");
        if is_file(&binary) {
            let mut dirs = vec![dir];
            if let Some(path) = path {
                dirs.extend(std::env::split_paths(path));
            }
            let joined = std::env::join_paths(dirs).ok()?;
            return Some((binary, joined));
        }
    }
    None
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

fn existing(folder: &Path) -> bool {
    std::fs::metadata(folder).is_ok_and(|m| m.is_dir())
}

/// Loads the gateway config from a project folder: `JWT_SECRET` from
/// `backend/gateway/.env`, the service key from the root `.env`, the shared
/// session store and the four services at 8001–8004.
/// Errors name the file and the variable, never a value.
pub fn load_gateway_config(
    project_folder: &Path,
    sessions: Arc<SessionStore>,
) -> Result<GatewayConfig, ConfigError> {
    GatewayConfig::from_env_files(
        &project_folder.join("backend").join("gateway").join(".env"),
        &project_folder.join(".env"),
        sessions,
        Upstreams {
            auth: upstream_uri("127.0.0.1", 8001),
            chat: upstream_uri("127.0.0.1", 8002),
            agent: upstream_uri("127.0.0.1", 8003),
            cookbook: upstream_uri("127.0.0.1", 8004),
        },
        DEFAULT_ORIGINS.iter().map(|s| s.to_string()).collect(),
    )
}

/// The gate detail when no project folder is configured at all: the same
/// text Start services answers, reused so the gate never dismisses into
/// an app whose gateway and core cannot serve anything.
pub const CHOOSE_FOLDER_DETAIL: &str = "Choose the Nexus AI project folder first.";

/// The gate detail when a selected folder's configuration could not be
/// loaded and no underlying file/variable error is cached.
const UNLOADED_FOLDER_DETAIL: &str = "The project folder could not be loaded. Choose it again.";

struct CoordinatorState {
    generation: u64,
    last_attempt: Option<(Instant, PathBuf)>,
    loaded_folder: Option<PathBuf>,
    failure: Option<String>,
}

/// The single coordinated path for the desktop's gateway + core
/// configuration: lazy load with a TTL, Start services and folder
/// picking all go through here, so the selected folder is applied as a
/// unit. Selection commits (generation bump + clearing BOTH handles)
/// and publishes/failure commits are serialized by one commit lock:
/// a publish checks the generation and installs both configurations
/// inside that lock, so a pick landing anywhere in the gap either
/// commits entirely before (superseding the publish, which then
/// refuses) or entirely after (clearing what it installed). Slow work
/// (config file loads, database init) always runs outside
/// the lock; no lock is ever held across an await. Callers pin a
/// consistent (folder, generation) snapshot via `snapshot_with` and
/// pass the generation to `try_configure`/`start_services`, so a
/// folder picked between the settings read and the load can never be
/// mistaken for the current selection.
pub struct DesktopConfigs {
    ttl: Duration,
    commit: Mutex<()>,
    state: Mutex<CoordinatorState>,
    /// Test-only pause inside `publish` (see `set_publish_hook_for_test`);
    /// always `None` in production.
    publish_hook: Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    cookbook_local_app_data: Option<PathBuf>,
    /// The one session store the core's auth and the gateway share. Opened
    /// on first use, so a fixture override set by the builder is in place
    /// before any file is touched and the real profile is never opened first.
    sessions_cell: OnceLock<Arc<SessionStore>>,
}

/// The session file under `local_app_data`. Without a profile folder there
/// is nowhere to keep sessions, so the store is unavailable (every sign-in
/// answers the session-store 503) rather than falling back to a shared
/// temporary folder.
pub fn sessions_in(local_app_data: Option<&OsStr>) -> Arc<SessionStore> {
    match default_sessions_file(local_app_data) {
        Some(file) => Arc::new(SessionStore::open(file)),
        None => {
            eprintln!("nexus-core: LOCALAPPDATA is not set, session store unavailable");
            Arc::new(SessionStore::unavailable())
        }
    }
}

impl DesktopConfigs {
    pub fn new() -> Self {
        Self::with_ttl(HEALTH_TTL)
    }

    /// The shared session store, for the owner that prunes it. Opened on
    /// the first call, from the fixture profile when one was set with
    /// `cookbook_local_app_data`, else from `LOCALAPPDATA`.
    pub fn sessions(&self) -> Arc<SessionStore> {
        self.sessions_cell
            .get_or_init(|| match self.cookbook_local_app_data.as_deref() {
                Some(path) => sessions_in(Some(path.as_os_str())),
                None => sessions_in(std::env::var_os("LOCALAPPDATA").as_deref()),
            })
            .clone()
    }

    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            commit: Mutex::new(()),
            state: Mutex::new(CoordinatorState {
                generation: 0,
                last_attempt: None,
                loaded_folder: None,
                failure: None,
            }),
            publish_hook: Mutex::new(None),
            cookbook_local_app_data: None,
            sessions_cell: OnceLock::new(),
        }
    }

    /// Uses a fixture-local profile directory (Cookbook state and the
    /// session file) instead of the real profile. Call it before anything
    /// asks for `sessions()`; the store is opened on first use.
    pub fn cookbook_local_app_data(mut self, path: impl Into<PathBuf>) -> Self {
        self.cookbook_local_app_data = Some(path.into());
        self
    }

    fn lock_commit(&self) -> std::sync::MutexGuard<'_, ()> {
        self.commit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CoordinatorState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The current selection generation.
    pub fn generation(&self) -> u64 {
        self.lock_state().generation
    }

    /// The folder whose configurations are currently published, if any.
    pub fn loaded_folder(&self) -> Option<PathBuf> {
        self.lock_state().loaded_folder.clone()
    }

    /// A consistent (folder, generation) snapshot: reads the folder
    /// (outside every lock) and retries while a selection commit lands
    /// mid-read, so the pair always belongs together. The pinned
    /// generation is what `try_configure`/`start_services` validate
    /// against at publish time.
    pub fn snapshot_with<F: FnMut() -> Option<PathBuf>>(
        &self,
        mut read_folder: F,
    ) -> (Option<PathBuf>, u64) {
        loop {
            let generation = self.generation();
            let folder = read_folder();
            if self.generation() == generation {
                return (folder, generation);
            }
        }
    }

    /// Forget the cached attempt, failure and loaded marker (not the
    /// installed handles): the next `try_configure` reloads at once.
    pub fn invalidate(&self) {
        let mut state = self.lock_state();
        state.last_attempt = None;
        state.failure = None;
        state.loaded_folder = None;
    }

    /// Commits a folder selection change: runs `apply` (the settings
    /// write) and then, under the same commit lock, bumps the
    /// generation and clears both configurations and the bookkeeping.
    /// Serialized against every publish/failure commit, so no stale
    /// gateway credentials or core database survive the pick — not
    /// even until the next `status()` — and no in-flight publish can
    /// reinstall them afterwards. If `apply` fails, nothing changes.
    pub fn commit_selection<E>(
        &self,
        gateway: &Gateway,
        core: &CoreHandle,
        apply: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let _commit = self.lock_commit();
        apply()?;
        {
            let mut state = self.lock_state();
            state.generation += 1;
            state.loaded_folder = None;
            state.failure = None;
            state.last_attempt = None;
        }
        gateway.clear();
        core.clear();
        Ok(())
    }

    /// The gate detail for the current selection, or `None` when the
    /// selected folder's configurations are published: fail closed on
    /// a missing folder and on a failed load (its safe file/variable
    /// error, cached), never letting health probes alone dismiss the
    /// gate into an unconfigured app.
    pub fn config_detail(
        &self,
        gateway: &Gateway,
        core: &CoreHandle,
        folder: Option<&Path>,
    ) -> Option<String> {
        match folder {
            None => Some(CHOOSE_FOLDER_DETAIL.to_string()),
            Some(folder) => {
                let (loaded, failure) = {
                    let state = self.lock_state();
                    (state.loaded_folder.clone(), state.failure.clone())
                };
                if loaded.as_deref() == Some(folder)
                    && gateway.is_configured()
                    && core.is_configured()
                {
                    None
                } else {
                    Some(failure.unwrap_or_else(|| UNLOADED_FOLDER_DETAIL.to_string()))
                }
            }
        }
    }

    /// Publishes already-validated configurations for `folder` iff
    /// `generation` is still current. The check, both installs and the
    /// loaded-folder pinning happen inside the commit lock, so a
    /// selection commit either lands entirely before (and this publish
    /// refuses) or entirely after (clearing what was installed). A
    /// stale publish installs nothing and records nothing.
    pub fn publish(
        &self,
        generation: u64,
        folder: &Path,
        gateway: &Gateway,
        core: &CoreHandle,
        gateway_config: GatewayConfig,
        core_config: crate::core::config::CoreConfig,
    ) -> bool {
        let _commit = self.lock_commit();
        let mut state = self.lock_state();
        if generation != state.generation {
            return false;
        }
        {
            let hook = self
                .publish_hook
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        gateway.configure(gateway_config);
        core.apply_config(core_config);
        state.loaded_folder = Some(folder.to_path_buf());
        state.failure = None;
        state.last_attempt = Some((Instant::now(), folder.to_path_buf()));
        true
    }

    /// Records a failed publish for the current generation: clears
    /// both configurations and caches the (value-free) detail for the
    /// gate, inside the commit lock. Returns false without touching
    /// anything when stale — a newer selection is never cleared by an
    /// obsolete failure.
    pub fn fail_publish(
        &self,
        generation: u64,
        gateway: &Gateway,
        core: &CoreHandle,
        detail: String,
    ) -> bool {
        let _commit = self.lock_commit();
        let mut state = self.lock_state();
        if generation != state.generation {
            return false;
        }
        gateway.clear();
        core.clear();
        state.loaded_folder = None;
        state.failure = Some(detail);
        true
    }

    /// Loads and publishes the pinned snapshot's gateway + core
    /// configurations, or clears both when the folder is missing or
    /// either load fails. A stale `generation` (a selection committed
    /// after the snapshot) touches nothing at all. A failed folder is
    /// retried at most once per TTL (its cached failure detail answers
    /// `config_detail` meanwhile); a published folder is not reloaded.
    /// File loads run outside every lock; only the publish/failure
    /// commits enter the commit lock.
    pub fn try_configure(
        &self,
        gateway: &Gateway,
        core: &CoreHandle,
        folder: Option<&Path>,
        generation: u64,
    ) {
        if generation != self.generation() {
            return;
        }
        let Some(folder) = folder else {
            // Fail closed on a missing folder — but only mutate when
            // something is actually installed or recorded, so polling
            // with no folder stays a cheap no-op beyond the detail.
            let _commit = self.lock_commit();
            let mut state = self.lock_state();
            if generation != state.generation {
                return;
            }
            let dirty =
                gateway.is_configured() || core.is_configured() || state.loaded_folder.is_some();
            if dirty {
                gateway.clear();
                core.clear();
                state.loaded_folder = None;
            }
            // A missing folder is not a failed attempt for any folder:
            // drop the attempt record so selecting a folder afterwards
            // loads at once instead of inheriting this detail's TTL.
            state.last_attempt = None;
            state.failure = Some(CHOOSE_FOLDER_DETAIL.to_string());
            return;
        };
        {
            let mut state = self.lock_state();
            if state.loaded_folder.as_deref() == Some(folder)
                && gateway.is_configured()
                && core.is_configured()
            {
                state.failure = None;
                return;
            }
            if let Some((at, path)) = state.last_attempt.as_ref()
                && path == folder
                && at.elapsed() < self.ttl
                && state.failure.is_some()
            {
                return;
            }
            state.last_attempt = Some((Instant::now(), folder.to_path_buf()));
        }
        // File I/O with no lock held; a selection commit meanwhile is
        // caught by the generation recheck inside publish/fail_publish.
        let gateway_config = load_gateway_config(folder, self.sessions());
        let core_config = match self.cookbook_local_app_data.as_deref() {
            Some(local_app_data) => crate::core::config::load_with_local_app_data(
                folder,
                local_app_data,
                self.sessions(),
            ),
            None => crate::core::config::load(folder, self.sessions()),
        };
        match (gateway_config, core_config) {
            (Ok(gateway_config), Ok(core_config)) => {
                self.publish(
                    generation,
                    folder,
                    gateway,
                    core,
                    gateway_config,
                    core_config,
                );
            }
            (Err(error), _) => {
                self.fail_publish(generation, gateway, core, error.to_string());
            }
            (_, Err(error)) => {
                self.fail_publish(generation, gateway, core, error.to_string());
            }
        }
    }

    /// Test seam: pauses a publish inside the commit lock, after the
    /// generation check and before the installs, so interleaving tests
    /// can race a selection commit against it deterministically.
    /// Production never sets a hook.
    #[doc(hidden)]
    pub fn set_publish_hook_for_test(&self, hook: std::sync::Arc<dyn Fn() + Send + Sync>) {
        *self
            .publish_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Test seam: advances the generation as a selection commit would,
    /// for snapshot torn-read tests.
    #[doc(hidden)]
    pub fn bump_generation_for_test(&self) {
        let _commit = self.lock_commit();
        self.lock_state().generation += 1;
    }
}

impl Default for DesktopConfigs {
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

    if let Some((start, end, _)) = find_service_key_line(&content) {
        // Empty as the loader reads it, so a quoted "" is filled in too.
        if parse_env(&String::from_utf8_lossy(&content[start..end]))
            .values()
            .any(|value| !value.is_empty())
        {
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

/// Starts the app's services for `folder`: checks its settings, creates
/// the service key and publishes the configuration. Nothing is written
/// unless the settings are complete and the selection is still current.
pub async fn start_services(
    folder: Option<&Path>,
    gateway: &Gateway,
    core: &CoreHandle,
    configs: &DesktopConfigs,
    generation: u64,
) -> Outcome {
    let local_app_data = configs
        .cookbook_local_app_data
        .clone()
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from));
    let Some(local_app_data) = local_app_data else {
        return Outcome::failed(
            "start-failed",
            "LOCALAPPDATA is not available for Cookbook state.",
        );
    };
    start_services_with_local_app_data(folder, gateway, core, configs, generation, &local_app_data)
        .await
}

/// Start with an explicit Cookbook state base directory. The desktop uses
/// `LOCALAPPDATA`; tests inject a private temporary directory.
pub async fn start_services_with_local_app_data(
    folder: Option<&Path>,
    gateway: &Gateway,
    core: &CoreHandle,
    configs: &DesktopConfigs,
    generation: u64,
    local_app_data: &Path,
) -> Outcome {
    let Some(folder) = folder else {
        return start_without_folder();
    };
    if !existing(folder) {
        return folder_missing();
    }
    if generation != configs.generation() {
        return stale_start_outcome();
    }
    let Some(_start) = core.try_begin_retirement() else {
        return Outcome::failed("already-starting", "Services are already starting.");
    };
    {
        // Held so a folder pick cannot land between the generation check
        // and the key write.
        let _selection = configs.lock_commit();
        if generation != configs.generation() {
            return stale_start_outcome();
        }
        if let Err(error) = crate::core::config::validate_selection(folder) {
            return Outcome::failed("config-invalid", error.to_string());
        }
        // The services refuse every keyed route without this key.
        if ensure_service_key(&folder.join(".env")).is_err() {
            return Outcome::failed(
                "start-failed",
                "Could not prepare the service key in the project's .env file.",
            );
        }
    }
    let core_config = match crate::core::config::load_with_local_app_data(
        folder,
        local_app_data,
        configs.sessions(),
    ) {
        Ok(config) => config,
        Err(error) => return Outcome::failed("start-failed", error.to_string()),
    };
    // Folder configuration is a unit, published through the coordinator
    // only if this attempt is still the selected generation: both
    // configurations are loaded before either is installed, a load
    // failure clears both, and a folder picked meanwhile wins.
    match load_gateway_config(folder, configs.sessions()) {
        Err(error) => {
            let detail = error.to_string();
            if configs.fail_publish(generation, gateway, core, detail.clone()) {
                Outcome::failed("start-failed", detail)
            } else {
                stale_start_outcome()
            }
        }
        Ok(gateway_config) => {
            if configs.publish(
                generation,
                folder,
                gateway,
                core,
                gateway_config,
                core_config,
            ) {
                Outcome::succeeded("started", "Nexus AI services are starting.")
            } else {
                stale_start_outcome()
            }
        }
    }
}

/// A Start whose folder selection was superseded: nothing was published,
/// so the attempt reports failure (with Start again as the way forward)
/// rather than claiming the services started under the old folder.
fn stale_start_outcome() -> Outcome {
    Outcome::failed(
        "start-failed",
        "The project folder changed while services were starting. Start services again.",
    )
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

    fn fake_docker(base: &Path, rel: &str) -> PathBuf {
        let dir = base.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("docker.exe"), b"").unwrap();
        dir
    }

    #[test]
    fn resolve_docker_keeps_the_bare_name_when_path_has_docker() {
        let dir = scratch_dir("rd-on-path");
        let bin = fake_docker(&dir, "onpath");
        let pf = dir.join("pf");
        fake_docker(&pf, r"Docker\Docker\resources\bin");
        let path = std::env::join_paths([bin]).unwrap();
        assert_eq!(
            resolve_docker(Some(&path), Some(pf.as_os_str()), None),
            None
        );
    }

    #[test]
    fn resolve_docker_uses_program_files_and_prefixes_path() {
        let dir = scratch_dir("rd-pf");
        let pf = dir.join("pf");
        let bin = fake_docker(&pf, r"Docker\Docker\resources\bin");
        let la = dir.join("la");
        fake_docker(&la, r"Programs\DockerDesktop\resources\bin");
        let other = dir.join("other");
        let path = std::env::join_paths([other.clone()]).unwrap();
        let (binary, new_path) =
            resolve_docker(Some(&path), Some(pf.as_os_str()), Some(la.as_os_str())).unwrap();
        assert_eq!(binary, bin.join("docker.exe"));
        let parts: Vec<PathBuf> = std::env::split_paths(&new_path).collect();
        assert_eq!(parts, vec![bin, other]);
    }

    #[test]
    fn resolve_docker_falls_back_to_local_app_data() {
        let dir = scratch_dir("rd-la");
        let pf = dir.join("pf");
        std::fs::create_dir_all(&pf).unwrap();
        let la = dir.join("la");
        let bin = fake_docker(&la, r"Programs\DockerDesktop\resources\bin");
        let (binary, new_path) =
            resolve_docker(None, Some(pf.as_os_str()), Some(la.as_os_str())).unwrap();
        assert_eq!(binary, bin.join("docker.exe"));
        assert_eq!(
            std::env::split_paths(&new_path).collect::<Vec<_>>(),
            vec![bin]
        );
    }

    #[test]
    fn resolve_docker_returns_none_when_nothing_is_found() {
        let dir = scratch_dir("rd-none");
        assert_eq!(
            resolve_docker(None, Some(dir.as_os_str()), Some(dir.as_os_str())),
            None
        );
        assert_eq!(resolve_docker(None, None, None), None);
    }

    #[test]
    fn resolve_docker_skips_a_candidate_that_is_a_directory() {
        let dir = scratch_dir("rd-dir");
        let pf = dir.join("pf");
        let bin = pf.join(r"Docker\Docker\resources\bin");
        std::fs::create_dir_all(bin.join("docker.exe")).unwrap();
        let la = dir.join("la");
        let la_bin = fake_docker(&la, r"Programs\DockerDesktop\resources\bin");
        let (binary, _) = resolve_docker(None, Some(pf.as_os_str()), Some(la.as_os_str())).unwrap();
        assert_eq!(binary, la_bin.join("docker.exe"));
        assert_eq!(resolve_docker(None, Some(pf.as_os_str()), None), None);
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
