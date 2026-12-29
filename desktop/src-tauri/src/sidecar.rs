// The agent sidecar: the Node agent the app runs from its own folder on
// 8003, in place of the Docker agent container.
//
// The app finds only its bundled Node (never one on PATH), gives the child a
// cleared environment built from the project's .env files, places it in a
// Job Object that kills the whole process tree when the app's handle closes,
// waits for its health route, and stops it within a fixed bound. The child's
// output goes to a capped log file and never to the UI.
//
// The agent sends the service key and user data to the addresses it is given,
// and the gateway sends them to the agent's port, so both directions follow
// ownership. A child counts as ours only after it printed its start line and
// answered; it stops counting at once on Stop, invalidation or exit; and it
// is forgotten only once its exit is proven (process and Job Object).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

/// The agent's fixed loopback port.
pub const AGENT_PORT: u16 = 8003;
/// How long the app waits for the agent's health route after starting it. A
/// cold Node start (24,888 files, real-time scanning) has taken over 30 s, so
/// the wait is generous; Stop, exit and a folder change end it at once.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(120);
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
// Tells the agent it runs as the app's sidecar (exit on stdin EOF).
const DESKTOP_FLAG: &str = "NEXUS_AGENT_DESKTOP";
// Node switches that add code to the process or send its requests through a
// proxy. The proxy addresses themselves are the user's to set.
const PROXY_SWITCHES: [&str; 2] = ["NODE_OPTIONS", "NODE_USE_ENV_PROXY"];
// The variable that gives the agent the Cookbook; empty when the app does not
// own the Cookbook ports.
const COOKBOOK_URL: &str = "COOKBOOK_SERVICE_URL";
// How long an earlier child gets to end before another one is started.
const RETIRE_BOUND: Duration = Duration::from_secs(5);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_SUSPENDED: u32 = 0x0000_0004;

/// A sidecar failure, shown to the user by its fixed label only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarError {
    PortInUse,
    Missing,
    Unhealthy,
    Exited,
    Failed,
    /// Stop, app exit or a folder change superseded this start.
    Cancelled,
    /// A service the agent would call is not, or is no longer, ours.
    Dependency,
    /// The exit of an earlier child could not be proven.
    NotStopped,
}

impl SidecarError {
    pub fn label(self) -> &'static str {
        match self {
            Self::PortInUse => {
                "Agent port 8003 is already in use, probably by the old Nexus AI agent container. \
                 Stop that container (for example with docker stop), then start again"
            }
            Self::Missing => "Agent files are missing",
            Self::Unhealthy => "Agent did not become healthy",
            Self::Exited => "Agent stopped unexpectedly",
            Self::Failed => "Agent could not be started",
            Self::Cancelled => "Agent start was cancelled",
            Self::Dependency => "A service the agent uses is not available. Start services again",
            Self::NotStopped => "The running agent did not stop. Close Nexus AI and open it again",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::PortInUse => "agent-port-in-use",
            Self::Missing => "agent-missing",
            Self::Unhealthy => "agent-unhealthy",
            Self::Exited => "agent-exited",
            Self::Failed => "agent-failed",
            Self::Cancelled => "agent-cancelled",
            Self::Dependency => "agent-dependency",
            Self::NotStopped => "agent-not-stopped",
        }
    }
}

impl fmt::Display for SidecarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl std::error::Error for SidecarError {}

impl From<SidecarError> for io::Error {
    fn from(error: SidecarError) -> Self {
        io::Error::other(error)
    }
}

/// Where the bundled Node and the agent's code are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarPaths {
    pub node: PathBuf,
    pub agent_dir: PathBuf,
}

/// The sidecar beside the app: `<exe_dir>\sidecar\node\node.exe` and
/// `<exe_dir>\sidecar\agent\index.js`. In development builds
/// `NEXUS_SIDECAR_DIR` replaces the `sidecar` folder. PATH is never searched.
pub fn locate(exe_dir: &Path) -> Result<SidecarPaths, SidecarError> {
    locate_for_build(
        exe_dir,
        cfg!(debug_assertions),
        std::env::var_os(DEV_OVERRIDE).as_deref(),
    )
}

/// [`locate`] for the given kind of build: a release build runs only the
/// files beside the app.
pub fn locate_for_build(
    exe_dir: &Path,
    development: bool,
    dev_override: Option<&OsStr>,
) -> Result<SidecarPaths, SidecarError> {
    locate_in(exe_dir, dev_override.filter(|_| development))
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
/// agent's keys minus the Docker-only and reserved ones, the service key from
/// the root, then the fixed loopback addresses of the services the app owns.
/// `cookbook` says whether the app owns the Cookbook ports.
pub fn agent_env(
    root_env: &BTreeMap<String, String>,
    agent_env: &BTreeMap<String, String>,
    local_app_data: &Path,
    cookbook: bool,
) -> AgentEnv {
    let agent_dir = local_app_data.join("Nexus AI").join("Agent");
    let upload_dir = agent_dir.join("uploads");
    let tmp_dir = agent_dir.join("tmp").to_string_lossy().into_owned();
    let cookbook_url = if cookbook {
        "http://127.0.0.1:8004"
    } else {
        ""
    };
    let fixed = [
        ("PORT", AGENT_PORT.to_string()),
        ("HOST", "127.0.0.1,::1".to_string()),
        ("CHAT_SERVICE_URL", "http://127.0.0.1:8002".to_string()),
        (COOKBOOK_URL, cookbook_url.to_string()),
        ("VECTOR_SERVICE_URL", "http://127.0.0.1:8007".to_string()),
        ("LOCAL_LLM_URL", "http://127.0.0.1:11434/v1".to_string()),
        ("OLLAMA_EMBED_URL", "http://127.0.0.1:11434/v1".to_string()),
        (
            "AGENT_UPLOAD_DIR",
            upload_dir.to_string_lossy().into_owned(),
        ),
        ("TEMP", tmp_dir.clone()),
        ("TMP", tmp_dir),
    ];
    // Windows ignores the case of environment names, so a reserved name
    // counts in any case. A non-ASCII name could fold onto one as well.
    let reserved = |key: &str| {
        !key.is_ascii()
            || DROPPED
                .iter()
                .chain(&ROOT_KEYS)
                .chain(&SYSTEM_KEYS)
                .chain(&PROXY_SWITCHES)
                .chain([&DESKTOP_FLAG])
                .copied()
                .chain(fixed.iter().map(|(name, _)| *name))
                .any(|name| name.eq_ignore_ascii_case(key))
    };
    let mut env: BTreeMap<String, String> = agent_env
        .iter()
        .filter(|(key, _)| !reserved(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for key in ROOT_KEYS {
        if let Some(value) = root_env.get(key) {
            env.insert(key.to_string(), value.clone());
        }
    }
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
    cookbook: bool,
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
    Ok(agent_env(&root, &agent, local_app_data, cookbook))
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
    // Set when the child prints its start line.
    announced: Arc<AtomicBool>,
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
    let handle = spawn(paths, env, log, options.port)?;
    let never = CancellationToken::new();
    match wait_healthy(&handle, options, &never, &never).await {
        Ok(()) => Ok(handle),
        Err(error) => {
            handle.stop(Duration::from_secs(2)).await;
            Err(error)
        }
    }
}

// Starts the child suspended, places it in a new Job Object, and only then
// lets it run, so neither Node nor anything it starts ever runs outside the
// job. The handle owns the job: dropping it ends the whole tree.
// `port` names the start line the child has to print.
fn spawn(
    paths: &SidecarPaths,
    env: &AgentEnv,
    log: &Path,
    port: u16,
) -> Result<SidecarHandle, SidecarError> {
    let log = CappedLog::open(log, LOG_CAP).map_err(|_| SidecarError::Failed)?;
    for key in ["TEMP", "TMP"] {
        if let Some(dir) = env.get(key) {
            std::fs::create_dir_all(dir).map_err(|_| SidecarError::Failed)?;
        }
    }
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
    // Set last so no .env entry can clear it: the agent exits on stdin EOF
    // only when this is set, which leaves Docker and CLI runs unchanged.
    command.env(DESKTOP_FLAG, "1");
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            SidecarError::Missing
        } else {
            SidecarError::Failed
        }
    })?;
    // The child has not run a single instruction yet. If it cannot join the
    // job, or cannot be resumed inside it, it is ended here and never runs.
    if job
        .assign(&child)
        .and_then(|()| job.resume(&child))
        .is_err()
    {
        job.terminate();
        let _ = child.start_kill();
        return Err(SidecarError::Failed);
    }
    let log = Arc::new(Mutex::new(log));
    let announced = Arc::new(AtomicBool::new(false));
    if let Some(stdout) = child.stdout.take() {
        let line = StartLine::new(port, announced.clone());
        tokio::spawn(copy_to_log(stdout, log.clone(), Some(line)));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(copy_to_log(stderr, log, None));
    }
    Ok(SidecarHandle {
        child: Mutex::new(child),
        job,
        announced,
    })
}

// Waits until the child has printed its start line and answers the health
// route, until the deadline, the child exits, or one of the tokens fires;
// a token ends the wait at once, mid-probe included. The start line comes
// first, so a 200 from anything else on the port proves nothing.
async fn wait_healthy(
    handle: &SidecarHandle,
    options: StartOptions,
    cancel: &CancellationToken,
    retired: &CancellationToken,
) -> Result<(), SidecarError> {
    let deadline = Instant::now() + options.health_timeout;
    let probe = async {
        loop {
            if handle.exited() {
                return Err(SidecarError::Exited);
            }
            if handle.announced.load(Ordering::SeqCst) && healthy(options.port).await {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(SidecarError::Unhealthy);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(SidecarError::Cancelled),
        () = retired.cancelled() => Err(SidecarError::Dependency),
        result = probe => result,
    }
}

impl SidecarHandle {
    /// Whether the child is no longer known to run. This is reason enough not
    /// to use it; it does not prove that it has ended.
    pub fn exited(&self) -> bool {
        !matches!(guard(&self.child).try_wait(), Ok(None))
    }

    // The process has ended and its Job Object holds no process. A wait or
    // query error proves nothing.
    fn gone(&self) -> bool {
        matches!(guard(&self.child).try_wait(), Ok(Some(_))) && self.job.is_empty()
    }

    /// Stops the sidecar within `bound`: closes its stdin and gives it up to
    /// half the bound (at most 5 s) to drain and exit, then ends every
    /// process in its Job Object. Returns whether the exit is proven. The
    /// handle is dropped at the end in any case, which closes the job.
    pub async fn stop(self, bound: Duration) -> bool {
        self.stop_confirmed(bound).await
    }

    async fn stop_confirmed(&self, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        let grace = (bound / 2).min(Duration::from_secs(5));
        // Closing stdin is the only request to exit (the agent honours it
        // under the desktop flag): nothing is written to the agent, and
        // there are no console signals without a console.
        drop(guard(&self.child).stdin.take());
        wait_until(Instant::now() + grace, || self.exited()).await;
        // Also ends anything the child left behind.
        self.job.terminate();
        wait_until(deadline, || self.gone()).await
    }
}

async fn wait_until(deadline: Instant, done: impl Fn() -> bool) -> bool {
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(left.min(Duration::from_millis(50))).await;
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

// Watches the child's output for the line it prints once both of its
// listeners are bound.
struct StartLine {
    expected: Vec<u8>,
    partial: Vec<u8>,
    seen: Arc<AtomicBool>,
}

impl StartLine {
    fn new(port: u16, seen: Arc<AtomicBool>) -> Self {
        Self {
            expected: format!("agent started at {port}").into_bytes(),
            partial: Vec::new(),
            seen,
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                if self.partial.strip_suffix(b"\r").unwrap_or(&self.partial) == self.expected {
                    self.seen.store(true, Ordering::SeqCst);
                }
                self.partial.clear();
            } else if self.partial.len() <= self.expected.len() + 1 {
                // A longer line is kept only far enough not to match.
                self.partial.push(byte);
            }
        }
    }
}

async fn copy_to_log(
    mut source: impl AsyncRead + Unpin,
    log: Arc<Mutex<CappedLog>>,
    mut start_line: Option<StartLine>,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match source.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                if let Some(line) = start_line.as_mut() {
                    line.feed(&buf[..n]);
                }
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

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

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

        /// Resumes the threads of a child created suspended. A new process
        /// has one thread; its id is found through a ToolHelp snapshot,
        /// since std does not expose the primary thread handle. The child is
        /// alive (held suspended by its open handle), so its id is not reused.
        pub(super) fn resume(&self, child: &tokio::process::Child) -> io::Result<()> {
            let pid = child
                .id()
                .ok_or_else(|| io::Error::other("the child has exited"))?;
            // SAFETY: a thread snapshot takes no pointers; the result is
            // checked and closed below.
            let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the struct is plain data, so all-zero is valid.
            let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut resumed = 0;
            let mut failed = false;
            // SAFETY: the snapshot is open and `entry` is a live struct
            // whose dwSize is set, as Thread32First/Next require.
            let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    // SAFETY: plain call; the result is checked.
                    let thread =
                        unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                    if thread.is_null() {
                        failed = true;
                    } else {
                        // SAFETY: the thread handle is open and closed once.
                        unsafe {
                            if ResumeThread(thread) == u32::MAX {
                                failed = true;
                            } else {
                                resumed += 1;
                            }
                            CloseHandle(thread);
                        }
                    }
                }
                // SAFETY: as for Thread32First.
                more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
            }
            // SAFETY: the snapshot handle is open and closed only here.
            unsafe {
                CloseHandle(snapshot);
            }
            if failed || resumed == 0 {
                Err(io::Error::other("the child could not be resumed"))
            } else {
                Ok(())
            }
        }

        /// Whether no process of the job is still running. False when the
        /// job cannot be queried.
        pub(super) fn is_empty(&self) -> bool {
            // SAFETY: the struct is plain data, so all-zero is valid.
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the handle is open, and the pointer and size describe
            // the live struct for the named information class.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            ok != 0 && info.ActiveProcesses == 0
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

        pub(super) fn resume(&self, _child: &tokio::process::Child) -> io::Result<()> {
            Ok(())
        }

        pub(super) fn is_empty(&self) -> bool {
            true
        }

        pub(super) fn terminate(&self) {}
    }
}

/// What one start runs: the folder it belongs to, the files, the
/// environment (redacted in `Debug`), the log and the port.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub folder: PathBuf,
    pub paths: SidecarPaths,
    pub env: AgentEnv,
    pub log: PathBuf,
    pub options: StartOptions,
}

/// A start's claim, taken at the start of the command that asked for it.
/// Stop, app exit and a folder change invalidate every earlier ticket: its
/// start is cancelled (health wait included) and can never publish.
#[derive(Debug, Clone)]
pub struct Ticket {
    epoch: u64,
    cancel: CancellationToken,
}

// One spawned child, kept until its exit is proven.
struct Owned {
    handle: SidecarHandle,
    folder: PathBuf,
    paths: SidecarPaths,
    env: AgentEnv,
    // The ticket that started or last reused it. A teardown for an older
    // epoch never touches it.
    epoch: AtomicU64,
    // Fired when the child is given up, which ends a start still waiting.
    retired: CancellationToken,
}

#[derive(Default)]
struct Children {
    // Every child that may still run.
    alive: Vec<Arc<Owned>>,
    // The healthy one that traffic may go to.
    current: Option<Arc<Owned>>,
    // Changes whenever "the running agent" becomes a different one.
    identity: u64,
}

impl Children {
    fn is_current(&self, child: &Arc<Owned>) -> bool {
        self.current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, child))
    }
}

type CookbookOwner = Arc<dyn Fn() -> bool + Send + Sync>;

fn wants_cookbook(env: &AgentEnv) -> bool {
    env.get(COOKBOOK_URL).is_some_and(|url| !url.is_empty())
}

/// The app's one sidecar: started with the services, stopped with them, on
/// a folder change and at exit. A crash is reported and never restarted on
/// its own.
#[derive(Default)]
pub struct Sidecar {
    // The current epoch and the token every ticket of that epoch shares.
    tickets: Mutex<(u64, CancellationToken)>,
    // Serializes starts; never held by a stop.
    starting: tokio::sync::Mutex<()>,
    // Held from the Cookbook ownership check until the child is listed, so a
    // release cannot miss a child that was just allowed to use it.
    spawning: Mutex<()>,
    // Locked briefly only, never across an await. Taken after `tickets`.
    children: Mutex<Children>,
    // Starts in progress per ticket epoch, so a stop can wait for the
    // cancelled ones to end their child.
    in_flight: Mutex<BTreeMap<u64, usize>>,
    settled: tokio::sync::Notify,
    last: Mutex<Option<(u64, SidecarError)>>,
    cookbook_owner: OnceLock<CookbookOwner>,
    exit_unprovable: AtomicBool,
}

fn guard<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Flight<'a> {
    sidecar: &'a Sidecar,
    epoch: u64,
}

impl<'a> Flight<'a> {
    fn new(sidecar: &'a Sidecar, epoch: u64) -> Self {
        *guard(&sidecar.in_flight).entry(epoch).or_default() += 1;
        Self { sidecar, epoch }
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut flights = guard(&self.sidecar.in_flight);
        if let Some(count) = flights.get_mut(&self.epoch) {
            *count -= 1;
            if *count == 0 {
                flights.remove(&self.epoch);
            }
        }
        drop(flights);
        self.sidecar.settled.notify_waiters();
    }
}

// Ends the child of a start that is dropped before it publishes. It stays
// listed until a later stop proves it gone.
struct Unpublished(Option<Arc<Owned>>);

impl Drop for Unpublished {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            child.handle.job.terminate();
        }
    }
}

impl Sidecar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Says whether the app owns the Cookbook ports right now. A child that
    /// is given the Cookbook is spawned only while it does.
    pub fn set_cookbook_owner_check(&self, check: CookbookOwner) {
        let _ = self.cookbook_owner.set(check);
    }

    /// Makes every exit unprovable, to test the failure paths.
    #[doc(hidden)]
    pub fn set_exit_unprovable_for_test(&self, unprovable: bool) {
        self.exit_unprovable.store(unprovable, Ordering::SeqCst);
    }

    /// Takes a ticket for a start. Call it when the command begins, before
    /// anything it awaits, so a Stop issued meanwhile supersedes it.
    pub fn ticket(&self) -> Ticket {
        let tickets = guard(&self.tickets);
        Ticket {
            epoch: tickets.0,
            cancel: tickets.1.clone(),
        }
    }

    /// Supersedes every ticket taken so far and cancels their starts. The
    /// running agent stops counting as ours at once. Returns the new epoch;
    /// tickets taken from now on carry it.
    pub fn invalidate(&self) -> u64 {
        let mut tickets = guard(&self.tickets);
        tickets.0 += 1;
        tickets.1.cancel();
        tickets.1 = CancellationToken::new();
        guard(&self.children).identity += 1;
        tickets.0
    }

    /// The folder of the agent that traffic may go to: a published child of
    /// the current epoch that is still running.
    pub fn live_folder(&self) -> Option<PathBuf> {
        let tickets = guard(&self.tickets);
        guard(&self.children)
            .current
            .as_ref()
            .filter(|child| child.epoch.load(Ordering::SeqCst) == tickets.0)
            .filter(|child| !child.handle.exited())
            .map(|child| child.folder.clone())
    }

    /// Changes when the live agent does, so a request accepted for one agent
    /// is never sent to another.
    pub fn identity(&self) -> u64 {
        guard(&self.children).identity
    }

    /// Starts the sidecar for `folder` from the bundled files and the
    /// folder's .env files, unless the same one is already running.
    pub async fn start(
        &self,
        ticket: &Ticket,
        exe_dir: &Path,
        folder: &Path,
        local_app_data: &Path,
        cookbook: bool,
    ) -> Result<(), SidecarError> {
        let spec = locate(exe_dir).and_then(|paths| {
            Ok(LaunchSpec {
                folder: folder.to_path_buf(),
                paths,
                env: agent_env_for_folder(folder, local_app_data, cookbook)?,
                log: log_path(local_app_data),
                options: StartOptions::default(),
            })
        });
        match spec {
            Ok(spec) => self.launch(ticket, spec).await,
            Err(error) => {
                self.record(ticket, Some(error));
                Err(error)
            }
        }
    }

    /// Runs `spec` for `ticket`. A running sidecar is reused only when its
    /// folder, files and environment are the same; otherwise it is stopped
    /// first. Returns `Cancelled` once the ticket is superseded, `Dependency`
    /// when the Cookbook it was given is not ours and `NotStopped` while an
    /// earlier child may still run.
    pub async fn launch(&self, ticket: &Ticket, spec: LaunchSpec) -> Result<(), SidecarError> {
        let _flight = Flight::new(self, ticket.epoch);
        let result = self.launch_serialized(ticket, spec).await;
        if result != Err(SidecarError::Cancelled) {
            self.record(ticket, result.err());
        }
        result
    }

    async fn launch_serialized(
        &self,
        ticket: &Ticket,
        spec: LaunchSpec,
    ) -> Result<(), SidecarError> {
        let _serial = tokio::select! {
            biased;
            () = ticket.cancel.cancelled() => return Err(SidecarError::Cancelled),
            serial = self.starting.lock() => serial,
        };
        let earlier = {
            let tickets = guard(&self.tickets);
            if tickets.0 != ticket.epoch {
                return Err(SidecarError::Cancelled);
            }
            let children = guard(&self.children);
            if let Some(current) = children.current.as_ref()
                && !current.handle.exited()
                && !current.retired.is_cancelled()
                && current.folder == spec.folder
                && current.paths == spec.paths
                && current.env == spec.env
            {
                current.epoch.store(ticket.epoch, Ordering::SeqCst);
                return Ok(());
            }
            children.alive.clone()
        };
        for child in &earlier {
            if !self.retire(child, RETIRE_BOUND).await {
                return Err(SidecarError::NotStopped);
            }
        }
        if port_in_use(spec.options.port).await {
            return Err(SidecarError::PortInUse);
        }
        if ticket.cancel.is_cancelled() {
            return Err(SidecarError::Cancelled);
        }
        let options = spec.options;
        let child = self.spawn_listed(ticket, spec)?;
        let mut unpublished = Unpublished(Some(child.clone()));
        let result =
            match wait_healthy(&child.handle, options, &ticket.cancel, &child.retired).await {
                Ok(()) => self.publish(ticket, &child),
                Err(error) => Err(error),
            };
        match result {
            Ok(()) => unpublished.0 = None,
            // An unproven exit stays listed and blocks the next start.
            Err(_) => {
                self.retire(&child, RETIRE_BOUND).await;
            }
        }
        result
    }

    // Checks what the child is given, starts it and lists it in one step.
    fn spawn_listed(&self, ticket: &Ticket, spec: LaunchSpec) -> Result<Arc<Owned>, SidecarError> {
        let _spawning = guard(&self.spawning);
        if wants_cookbook(&spec.env) && self.cookbook_owner.get().is_some_and(|owned| !owned()) {
            return Err(SidecarError::Dependency);
        }
        let handle = spawn(&spec.paths, &spec.env, &spec.log, spec.options.port)?;
        let child = Arc::new(Owned {
            handle,
            folder: spec.folder,
            paths: spec.paths,
            env: spec.env,
            epoch: AtomicU64::new(ticket.epoch),
            retired: CancellationToken::new(),
        });
        guard(&self.children).alive.push(child.clone());
        Ok(child)
    }

    // Publishes a healthy sidecar only while its ticket is current, it has
    // not been given up and the child is still alive. The check and the store
    // happen under the ticket lock, so a Stop either sees the published
    // sidecar or refuses this one.
    fn publish(&self, ticket: &Ticket, child: &Arc<Owned>) -> Result<(), SidecarError> {
        let tickets = guard(&self.tickets);
        if tickets.0 != ticket.epoch {
            return Err(SidecarError::Cancelled);
        }
        let mut children = guard(&self.children);
        if child.retired.is_cancelled() {
            return Err(SidecarError::Dependency);
        }
        if child.handle.exited() {
            return Err(SidecarError::Exited);
        }
        children.current = Some(child.clone());
        children.identity += 1;
        Ok(())
    }

    // Gives a child up: it stops counting as ours first, then it is ended.
    // It is forgotten only when its exit is proven.
    async fn retire(&self, child: &Arc<Owned>, bound: Duration) -> bool {
        child.retired.cancel();
        {
            let mut children = guard(&self.children);
            if children.is_current(child) {
                children.current = None;
                children.identity += 1;
            }
        }
        let stopped = child.handle.stop_confirmed(bound).await
            && !self.exit_unprovable.load(Ordering::SeqCst);
        if stopped {
            guard(&self.children)
                .alive
                .retain(|other| !Arc::ptr_eq(other, child));
        }
        stopped
    }

    /// Ends every child that was given the Cookbook, running or still
    /// starting. Returns true only when none of them can still run, so the
    /// Cookbook ports may be released. Other children are left alone.
    pub async fn release_cookbook(&self, bound: Duration) -> bool {
        let dependents: Vec<Arc<Owned>> = {
            let _spawning = guard(&self.spawning);
            guard(&self.children)
                .alive
                .iter()
                .filter(|child| wants_cookbook(&child.env))
                .cloned()
                .collect()
        };
        let mut all = true;
        for child in dependents {
            if guard(&self.children).is_current(&child) {
                let epoch = child.epoch.load(Ordering::SeqCst);
                *guard(&self.last) = Some((epoch, SidecarError::Dependency));
            }
            all &= self.retire(&child, bound).await;
        }
        all
    }

    fn record(&self, ticket: &Ticket, error: Option<SidecarError>) {
        let tickets = guard(&self.tickets);
        if tickets.0 == ticket.epoch {
            *guard(&self.last) = error.map(|error| (ticket.epoch, error));
        }
    }

    /// Stops the sidecar, if any, within `bound`: supersedes every pending
    /// start, waits for them to end their child, and stops the running one.
    /// Returns true only when the exit of every one of them is proven.
    pub async fn stop(&self, bound: Duration) -> bool {
        let epoch = self.invalidate();
        self.stop_before(epoch, bound).await
    }

    /// The teardown half of [`stop`](Self::stop) for an epoch returned by
    /// [`invalidate`](Self::invalidate): only a sidecar started (or reused)
    /// by an older ticket is stopped, so a later start is never touched.
    pub async fn stop_before(&self, epoch: u64, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        let older = |child: &Arc<Owned>| child.epoch.load(Ordering::SeqCst) < epoch;
        let stale: Vec<Arc<Owned>> = guard(&self.children)
            .alive
            .iter()
            .filter(|child| older(child))
            .cloned()
            .collect();
        let stop_stale = async {
            for child in &stale {
                self.retire(child, deadline.saturating_duration_since(Instant::now()))
                    .await;
            }
        };
        let ((), settled) = tokio::join!(stop_stale, self.wait_settled(epoch, deadline));
        {
            let mut last = guard(&self.last);
            if last.is_some_and(|(at, _)| at < epoch) {
                *last = None;
            }
        }
        settled && !guard(&self.children).alive.iter().any(older)
    }

    async fn wait_settled(&self, epoch: u64, deadline: Instant) -> bool {
        loop {
            let notified = self.settled.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !guard(&self.in_flight).range(..epoch).any(|(_, n)| *n > 0) {
                return true;
            }
            let until = tokio::time::Instant::from_std(deadline);
            if tokio::time::timeout_at(until, notified).await.is_err() {
                return false;
            }
        }
    }

    /// The failure to show, if any: a crash of the running sidecar or the
    /// last current start's error.
    pub fn failure(&self) -> Option<SidecarError> {
        if guard(&self.children)
            .current
            .as_ref()
            .is_some_and(|current| current.handle.exited())
        {
            return Some(SidecarError::Exited);
        }
        guard(&self.last).map(|(_, error)| error)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    // A child that exits between the health answer and the publish is
    // refused with Exited, and nothing is published.
    #[tokio::test]
    async fn publish_rechecks_that_the_child_is_still_running() {
        let mut child = Command::new("cmd")
            .args(["/c", "exit", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _ = child.wait().await;
        let handle = SidecarHandle {
            child: Mutex::new(child),
            job: job::Job::new().unwrap(),
            announced: Arc::default(),
        };
        assert!(handle.exited());
        let sidecar = Sidecar::new();
        let ticket = sidecar.ticket();
        let child = Arc::new(Owned {
            handle,
            folder: PathBuf::from("folder"),
            paths: SidecarPaths {
                node: PathBuf::from("node.exe"),
                agent_dir: PathBuf::from("agent"),
            },
            env: AgentEnv::default(),
            epoch: AtomicU64::new(ticket.epoch),
            retired: CancellationToken::new(),
        });
        let Err(error) = sidecar.publish(&ticket, &child) else {
            panic!("an exited child was published");
        };
        assert_eq!(error, SidecarError::Exited);
        assert!(guard(&sidecar.children).current.is_none());
    }
}
