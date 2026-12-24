// The agent sidecar: the Node agent the app runs from its own folder on
// 8003, in place of the Docker agent container.
//
// The app finds only its bundled Node (never one on PATH), gives the child a
// cleared environment built from the project's .env files, places it in a
// Job Object that kills the whole process tree when the app's handle closes,
// waits for its health route, and stops it within a fixed bound. The child's
// output goes to a capped log file and never to the UI.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

/// The agent's fixed loopback port.
pub const AGENT_PORT: u16 = 8003;
/// How long the app waits for the agent's health route after starting it.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(30);
/// The bound the app gives a sidecar stop, including at app exit.
pub const STOP_BOUND: Duration = Duration::from_secs(10);
/// The agent log's size cap; one rotated file of the same size is kept.
pub const LOG_CAP: u64 = 5 * 1024 * 1024;

const DEV_OVERRIDE: &str = "NEXUS_SIDECAR_DIR";
// Keys from the agent's .env that belonged to the Docker stack (Redis,
// ChromaDB, the container's CA mount) and must not reach the sidecar.
const DROPPED: [&str; 4] = [
    "REDIS_URL",
    "REDIS_PASSWORD",
    "CHROMA_URL",
    "NODE_EXTRA_CA_CERTS",
];
// The only key taken from the root .env, as Compose passed it to the agent.
const ROOT_KEYS: [&str; 1] = ["NEXUS_SERVICE_KEY"];
// Windows needs SystemRoot to load system DLLs (Node's crypto among them).
// It is a path, never a secret, and the only variable taken from the app.
const SYSTEM_KEYS: [&str; 1] = ["SystemRoot"];
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A sidecar failure, shown to the user by its fixed label only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarError {
    PortInUse,
    Missing,
    Unhealthy,
    Exited,
    Failed,
}

impl SidecarError {
    pub fn label(self) -> &'static str {
        match self {
            Self::PortInUse => "Agent port 8003 is in use",
            Self::Missing => "Agent files are missing",
            Self::Unhealthy => "Agent did not become healthy",
            Self::Exited => "Agent stopped unexpectedly",
            Self::Failed => "Agent could not be started",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::PortInUse => "agent-port-in-use",
            Self::Missing => "agent-missing",
            Self::Unhealthy => "agent-unhealthy",
            Self::Exited => "agent-exited",
            Self::Failed => "agent-failed",
        }
    }
}

impl fmt::Display for SidecarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl std::error::Error for SidecarError {}

/// Where the bundled Node and the agent's code are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarPaths {
    pub node: PathBuf,
    pub agent_dir: PathBuf,
}

/// The sidecar beside the app: `<exe_dir>\sidecar\node\node.exe` and
/// `<exe_dir>\sidecar\agent\index.js`. `NEXUS_SIDECAR_DIR` replaces the
/// `sidecar` folder for development. PATH is never searched.
pub fn locate(exe_dir: &Path) -> Result<SidecarPaths, SidecarError> {
    locate_in(exe_dir, std::env::var_os(DEV_OVERRIDE).as_deref())
}

/// [`locate`] with the dev override passed in instead of read.
pub fn locate_in(
    exe_dir: &Path,
    dev_override: Option<&OsStr>,
) -> Result<SidecarPaths, SidecarError> {
    let base = match dev_override.filter(|value| !value.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => exe_dir.join("sidecar"),
    };
    let paths = SidecarPaths {
        node: base.join("node").join("node.exe"),
        agent_dir: base.join("agent"),
    };
    if paths.node.is_file() && paths.agent_dir.join("index.js").is_file() {
        Ok(paths)
    } else {
        Err(SidecarError::Missing)
    }
}

/// The agent's environment. Its `Debug` lists the keys only, so API keys
/// and the service key never reach a log or a panic message.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AgentEnv(BTreeMap<String, String>);

impl AgentEnv {
    pub fn from_map(map: BTreeMap<String, String>) -> Self {
        Self(map)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }
}

impl fmt::Debug for AgentEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentEnv")
            .field("keys", &self.0.keys().collect::<Vec<_>>())
            .field("values", &"[redacted]")
            .finish()
    }
}

/// The agent's environment from the root .env and the agent's .env: the
/// agent's keys minus the Docker-only ones, the service key from the root,
/// then the fixed loopback addresses of the services the app owns.
pub fn agent_env(
    root_env: &BTreeMap<String, String>,
    agent_env: &BTreeMap<String, String>,
    local_app_data: &Path,
) -> AgentEnv {
    let mut env: BTreeMap<String, String> = agent_env
        .iter()
        .filter(|(key, _)| !DROPPED.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for key in ROOT_KEYS {
        if let Some(value) = root_env.get(key) {
            env.insert(key.to_string(), value.clone());
        }
    }
    let upload_dir = local_app_data
        .join("Nexus AI")
        .join("Agent")
        .join("uploads");
    let fixed = [
        ("PORT", AGENT_PORT.to_string()),
        ("HOST", "127.0.0.1,::1".to_string()),
        ("CHAT_SERVICE_URL", "http://127.0.0.1:8002".to_string()),
        ("COOKBOOK_SERVICE_URL", "http://127.0.0.1:8004".to_string()),
        ("VECTOR_SERVICE_URL", "http://127.0.0.1:8007".to_string()),
        ("LOCAL_LLM_URL", "http://127.0.0.1:11434/v1".to_string()),
        ("OLLAMA_EMBED_URL", "http://127.0.0.1:11434/v1".to_string()),
        (
            "AGENT_UPLOAD_DIR",
            upload_dir.to_string_lossy().into_owned(),
        ),
    ];
    for (key, value) in fixed {
        env.insert(key.to_string(), value);
    }
    AgentEnv(env)
}

/// [`agent_env`] for a project folder: `<folder>\.env` and
/// `<folder>\backend\services\agent\.env`, the files Compose read.
pub fn agent_env_for_folder(
    folder: &Path,
    local_app_data: &Path,
) -> Result<AgentEnv, SidecarError> {
    let read = |path: PathBuf| -> Result<BTreeMap<String, String>, SidecarError> {
        crate::gateway::config::read_env_file(&path)
            .map(|map| map.into_iter().collect())
            .map_err(|_| SidecarError::Missing)
    };
    let root = read(folder.join(".env"))?;
    let agent = read(
        folder
            .join("backend")
            .join("services")
            .join("agent")
            .join(".env"),
    )?;
    Ok(agent_env(&root, &agent, local_app_data))
}

/// `%LOCALAPPDATA%\Nexus AI\Agent\agent.log`.
pub fn log_path(local_app_data: &Path) -> PathBuf {
    local_app_data
        .join("Nexus AI")
        .join("Agent")
        .join("agent.log")
}

/// The port and health wait of one start. The app uses [`AGENT_PORT`] and
/// [`HEALTH_TIMEOUT`]; tests use ephemeral ports and short waits.
#[derive(Debug, Clone, Copy)]
pub struct StartOptions {
    pub port: u16,
    pub health_timeout: Duration,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            port: AGENT_PORT,
            health_timeout: HEALTH_TIMEOUT,
        }
    }
}

/// A running sidecar. Dropping it kills the process tree: the child is
/// killed on drop and closing the Job Object ends every process in it.
pub struct SidecarHandle {
    child: Mutex<Child>,
    job: job::Job,
}

impl fmt::Debug for SidecarHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SidecarHandle").finish_non_exhaustive()
    }
}

/// Starts the sidecar on 8003 and waits for it to answer `GET /api`.
pub async fn start(
    paths: &SidecarPaths,
    env: &AgentEnv,
    log: &Path,
) -> Result<SidecarHandle, SidecarError> {
    start_with(paths, env, log, StartOptions::default()).await
}

/// [`start`] with an explicit port and health wait. The child listens on the
/// port its `PORT` variable names; `options.port` is the one checked.
pub async fn start_with(
    paths: &SidecarPaths,
    env: &AgentEnv,
    log: &Path,
    options: StartOptions,
) -> Result<SidecarHandle, SidecarError> {
    if port_in_use(options.port).await {
        return Err(SidecarError::PortInUse);
    }
    let log = CappedLog::open(log, LOG_CAP).map_err(|_| SidecarError::Failed)?;
    let job = job::Job::new().map_err(|_| SidecarError::Failed)?;

    let mut command = Command::new(&paths.node);
    command
        .arg(paths.agent_dir.join("index.js"))
        .current_dir(&paths.agent_dir)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in SYSTEM_KEYS {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in env.iter() {
        command.env(key, value);
    }
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            SidecarError::Missing
        } else {
            SidecarError::Failed
        }
    })?;
    // Assigned at once, before Node can start a process of its own. If it
    // fails, the child is killed here: it must never run outside the job.
    if job.assign(&child).is_err() {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        return Err(SidecarError::Failed);
    }
    let log = Arc::new(Mutex::new(log));
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(copy_to_log(stdout, log.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(copy_to_log(stderr, log));
    }
    let handle = SidecarHandle {
        child: Mutex::new(child),
        job,
    };

    // A drop of this future (cancel) drops the handle and so the tree.
    let deadline = Instant::now() + options.health_timeout;
    loop {
        if handle.exited() {
            handle.stop(Duration::from_secs(2)).await;
            return Err(SidecarError::Exited);
        }
        if healthy(options.port).await {
            return Ok(handle);
        }
        if Instant::now() >= deadline {
            handle.stop(Duration::from_secs(2)).await;
            return Err(SidecarError::Unhealthy);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

impl SidecarHandle {
    /// Whether the child has exited on its own (or was killed).
    pub fn exited(&self) -> bool {
        let mut child = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !matches!(child.try_wait(), Ok(None))
    }

    /// Stops the sidecar within `bound`: closes its stdin and gives it a
    /// short grace period, then ends every process in its Job Object. The
    /// handle is dropped at the end in any case, which closes the job.
    pub async fn stop(self, bound: Duration) {
        let deadline = Instant::now() + bound;
        let grace = (bound / 4).min(Duration::from_secs(2));
        // Closing stdin is the only request to exit: nothing is written to
        // the agent, and there are no console signals without a console.
        drop(
            self.child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stdin
                .take(),
        );
        if !self.wait_until(Instant::now() + grace).await {
            self.job.terminate();
            self.wait_until(deadline).await;
        }
    }

    async fn wait_until(&self, deadline: Instant) -> bool {
        loop {
            if self.exited() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(left.min(Duration::from_millis(50))).await;
        }
    }
}

async fn port_in_use(port: u16) -> bool {
    let loopback = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];
    for ip in loopback {
        let addr = SocketAddr::new(ip, port);
        if let Ok(Ok(_)) =
            tokio::time::timeout(Duration::from_millis(300), TcpStream::connect(addr)).await
        {
            return true;
        }
        // A listener that does not accept (or one bound exclusively) still
        // holds the port; a missing IPv6 stack does not.
        if let Err(error) = std::net::TcpListener::bind(addr)
            && error.kind() == io::ErrorKind::AddrInUse
        {
            return true;
        }
    }
    false
}

async fn healthy(port: u16) -> bool {
    let probe = async {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
        stream
            .write_all(b"GET /api HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await?;
        let mut head = [0u8; 16];
        let mut read = 0;
        while read < 12 {
            let n = stream.read(&mut head[read..]).await?;
            if n == 0 {
                break;
            }
            read += n;
        }
        io::Result::Ok(
            head[..read].starts_with(b"HTTP/1.1 200") || head[..read].starts_with(b"HTTP/1.0 200"),
        )
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(1), probe).await,
        Ok(Ok(true))
    )
}

async fn copy_to_log(mut source: impl AsyncRead + Unpin, log: Arc<Mutex<CappedLog>>) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match source.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let mut log = log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // A full disk or a locked file loses log lines, never the agent.
                let _ = log.write(&buf[..n]);
            }
        }
    }
}

// The agent log: appended until `cap`, then renamed to `<name>.1` (replacing
// the previous rotation) and started again, so at most two files of at most
// `cap` bytes each exist.
struct CappedLog {
    path: PathBuf,
    rotated: PathBuf,
    file: Option<std::fs::File>,
    written: u64,
    cap: u64,
}

impl CappedLog {
    fn open(path: &Path, cap: u64) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".1");
        let mut log = Self {
            path: path.to_path_buf(),
            rotated: path.with_file_name(name),
            file: None,
            written: 0,
            cap,
        };
        log.reopen()?;
        if log.written >= cap {
            log.rotate()?;
        }
        Ok(log)
    }

    fn reopen(&mut self) -> io::Result<()> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        self.written = file.metadata()?.len();
        self.file = Some(file);
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        if self.rotated.exists() {
            std::fs::remove_file(&self.rotated)?;
        }
        std::fs::rename(&self.path, &self.rotated)?;
        self.reopen()
    }

    fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            if self.written >= self.cap {
                self.rotate()?;
            }
            let room = usize::try_from(self.cap - self.written).unwrap_or(usize::MAX);
            let (now, rest) = bytes.split_at(bytes.len().min(room));
            let file = self
                .file
                .as_mut()
                .ok_or_else(|| io::Error::other("closed"))?;
            file.write_all(now)?;
            self.written += now.len() as u64;
            bytes = rest;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod job {
    use std::io;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    /// An unnamed Job Object with kill-on-close. Only processes the app
    /// assigned are in it, so terminating it never touches anything else.
    pub(super) struct Job(HANDLE);

    // SAFETY: a job handle is a kernel handle usable from any thread; the
    // wrapper owns it and closes it exactly once in Drop.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        pub(super) fn new() -> io::Result<Self> {
            // SAFETY: null attributes and name create an unnamed job with
            // default security; the result is checked before use.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(handle);
            // SAFETY: the struct is plain data, so all-zero is valid.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the handle is open, and the pointer and size describe
            // the live struct for the named information class.
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }

        pub(super) fn assign(&self, child: &tokio::process::Child) -> io::Result<()> {
            let process = child
                .raw_handle()
                .ok_or_else(|| io::Error::other("the child has exited"))?;
            // SAFETY: both handles are open: the job is owned here, and the
            // process handle is owned by `child`, borrowed for the call.
            let ok = unsafe { AssignProcessToJobObject(self.0, process) };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        pub(super) fn terminate(&self) {
            // SAFETY: the handle is open; it ends only this job's processes.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is open and closed only here. With
            // kill-on-close, this ends every process still in the job.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(not(windows))]
mod job {
    use std::io;

    pub(super) struct Job;

    impl Job {
        pub(super) fn new() -> io::Result<Self> {
            Ok(Self)
        }

        pub(super) fn assign(&self, _child: &tokio::process::Child) -> io::Result<()> {
            Ok(())
        }

        pub(super) fn terminate(&self) {}
    }
}

/// The app's one sidecar: started with the services, stopped with them and
/// at exit. A crash is reported and never restarted on its own.
#[derive(Default)]
pub struct Sidecar {
    running: tokio::sync::Mutex<Option<SidecarHandle>>,
    last: Mutex<Option<SidecarError>>,
}

impl Sidecar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts the sidecar for `folder` unless one is already running.
    pub async fn start(
        &self,
        exe_dir: &Path,
        folder: &Path,
        local_app_data: &Path,
    ) -> Result<(), SidecarError> {
        let mut running = self.running.lock().await;
        if let Some(handle) = running.as_ref()
            && !handle.exited()
        {
            return Ok(());
        }
        if let Some(old) = running.take() {
            old.stop(Duration::from_secs(2)).await;
        }
        let result = async {
            let paths = locate(exe_dir)?;
            let env = agent_env_for_folder(folder, local_app_data)?;
            start(&paths, &env, &log_path(local_app_data)).await
        }
        .await;
        let outcome = match result {
            Ok(handle) => {
                *running = Some(handle);
                Ok(())
            }
            Err(error) => Err(error),
        };
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = outcome.err();
        outcome
    }

    /// Stops the sidecar, if any, within `bound`.
    pub async fn stop(&self, bound: Duration) {
        let deadline = Instant::now() + bound;
        let Ok(mut running) = tokio::time::timeout(bound, self.running.lock()).await else {
            return;
        };
        if let Some(handle) = running.take() {
            handle
                .stop(deadline.saturating_duration_since(Instant::now()))
                .await;
        }
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// The failure to show, if any: a crash of the running sidecar or the
    /// last start's error.
    pub fn failure(&self) -> Option<SidecarError> {
        if let Ok(running) = self.running.try_lock()
            && let Some(handle) = running.as_ref()
            && handle.exited()
        {
            return Some(SidecarError::Exited);
        }
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
