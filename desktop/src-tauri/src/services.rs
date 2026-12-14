// Service controls: the project folder setting, the gateway health probe and
// docker compose. They reproduce RC3's desktop/settings.js, health.js and
// docker.js, including every code and message the services gate shows.

use std::ffi::OsString;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SETTINGS_FILE: &str = "settings.json";
const COMPOSE_TIMEOUT: Duration = Duration::from_secs(300);
const GATEWAY_PORT: u16 = 8005;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTH_TTL: Duration = Duration::from_secs(5);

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

/// `GET /api` on the gateway, cached briefly so a renderer that asks on
/// every render does not hammer it.
pub struct Health {
    addr: SocketAddr,
    timeout: Duration,
    ttl: Duration,
    cache: Mutex<Option<(Instant, Status)>>,
}

impl Health {
    pub fn gateway() -> Self {
        Self::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, GATEWAY_PORT)),
            HEALTH_TIMEOUT,
            HEALTH_TTL,
        )
    }

    pub fn new(addr: SocketAddr, timeout: Duration, ttl: Duration) -> Self {
        Self {
            addr,
            timeout,
            ttl,
            cache: Mutex::new(None),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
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

    pub async fn status(&self) -> Status {
        if let Some((at, status)) = self.lock().as_ref()
            && at.elapsed() < self.ttl
        {
            return status.clone();
        }
        let status = match tokio::time::timeout(self.timeout, probe(self.addr)).await {
            Err(_) => Status {
                reachable: false,
                detail: "The gateway did not respond in time.".into(),
            },
            Ok(Ok(200)) => Status {
                reachable: true,
                detail: "Gateway is running.".into(),
            },
            Ok(Ok(code)) => Status {
                reachable: false,
                detail: format!("The gateway answered with HTTP {code}."),
            },
            Ok(Err(error)) => Status {
                reachable: false,
                detail: format!("The gateway is not reachable ({}).", error_code(&error)),
            },
        };
        *self.lock() = Some((Instant::now(), status.clone()));
        status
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

// Node's error.code for the faults a loopback probe meets; the message
// otherwise, as RC3's `error.code || error.message` gave it.
fn error_code(error: &io::Error) -> String {
    let code = match error.kind() {
        io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        io::ErrorKind::ConnectionAborted => "ECONNABORTED",
        io::ErrorKind::AddrNotAvailable => "EADDRNOTAVAIL",
        io::ErrorKind::HostUnreachable => "EHOSTUNREACH",
        io::ErrorKind::NetworkUnreachable => "ENETUNREACH",
        io::ErrorKind::TimedOut => "ETIMEDOUT",
        _ => return error.to_string(),
    };
    code.into()
}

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
                stderr: "docker compose timed out after 5 minutes.".into(),
            },
            Ok(Err(error)) => Run::Finished {
                success: false,
                stderr: error.to_string(),
            },
            Ok(Ok(output)) => Run::Finished {
                success: output.status.success(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
        }
    }
}

enum Run {
    SpawnFailed(io::Error),
    Finished { success: bool, stderr: String },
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

pub async fn start_services(compose: &Compose, folder: Option<&Path>) -> Outcome {
    let Some(folder) = folder else {
        return start_without_folder();
    };
    if !existing(folder) {
        return folder_missing();
    }
    classify(compose.run(folder, &["compose", "up", "-d"]).await)
        .unwrap_or_else(|| Outcome::succeeded("started", "Nexus AI services are starting."))
}

pub async fn stop_services(compose: &Compose, folder: Option<&Path>) -> Outcome {
    let Some(folder) = folder else {
        return Outcome::failed("no-project-folder", "No project folder is configured.");
    };
    if !existing(folder) {
        return folder_missing();
    }
    classify(compose.run(folder, &["compose", "stop"]).await)
        .unwrap_or_else(|| Outcome::succeeded("stopped", "Nexus AI services stopped."))
}
