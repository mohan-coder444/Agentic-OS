// Trusted attendance verification: a Rust port of RC3's
// desktop/attendance/verify.mjs.
//
// The caller supplies only a reviewed revision and the saved snapshot
// records. The image, isolation flags, staging layout, timeout and report
// contract are fixed here; nothing about the run is caller-controlled. A run
// is `passed` only when a complete, clean report arrives from a container
// that exited zero. Missing, duplicated or malformed evidence is `blocked`,
// a reported check failure is `failed`. Source text, records, container
// stdout and stderr are never logged.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::attendance::store::Record;
use crate::attendance::template::{Revision, trusted};

pub const IMAGE: &str = "nexus-attendance-runner:desktop-v1";
pub const REPORT_PREFIX: &str = "NEXUS_REPORT ";
pub const REQUIRED_CHECKS: [&str; 12] = [
    "saved-records",
    "sandbox-network-blocked",
    "sandbox-source-read-only",
    "sandbox-no-host-env",
    "sign-in-required",
    "record-and-list",
    "restart-persistence",
    "absent-filter",
    "owner-isolation",
    "owner-unaffected",
    "no-external-requests",
    "checks-completed",
];
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

const STUDENTS: [&str; 2] = ["Alex Demo", "Blair Demo"];
const STATUSES: [&str; 2] = ["present", "absent"];
const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_RECORDS: usize = 100;
const SEED_ACCOUNT: &str = "room-north";
const MAX_REPORT_CHARS: usize = 300;
const STDOUT_TAIL_CHARS: usize = 40_000;
const KILL_TIMEOUT: Duration = Duration::from_secs(10);
const STAGING_PREFIX: &str = "nexus-attendance-verify-";

/// One named check from the container's report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The host-recomputed verdict for one verification run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerdictStatus {
    Passed,
    Failed,
    Blocked,
}

/// The outcome of one verification run. `failed` is set only for
/// `Failed` (names in report order); `reason` only for `Blocked`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub status: VerdictStatus,
    pub checks: Vec<Check>,
    pub failed: Vec<String>,
    pub reason: Option<String>,
    pub duration: Option<Duration>,
}

fn blocked(reason: impl Into<String>, checks: Vec<Check>) -> Verdict {
    Verdict {
        status: VerdictStatus::Blocked,
        checks,
        failed: Vec::new(),
        reason: Some(reason.into()),
        duration: None,
    }
}

/// RC3's `slice(0, 300)`, on a char boundary so multibyte text never panics.
fn truncate_head(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// RC3's `.slice(-40_000)` retention for streamed stdout.
fn retain_tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else {
        text.chars().skip(count - max_chars).collect()
    }
}

// Parse the one report line the container is allowed to emit. The container's
// own status field is never trusted: the host recomputes the verdict from the
// named checks and the exit code.
pub fn parse_report(stdout: &str) -> Verdict {
    let parts: Vec<&str> = stdout.split('\n').collect();
    let last = parts.len() - 1;
    let lines: Vec<&str> = parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            if index < last {
                part.strip_suffix('\r').unwrap_or(part)
            } else {
                part
            }
        })
        .filter(|line| line.starts_with(REPORT_PREFIX))
        .collect();
    if lines.len() != 1 {
        return blocked(
            format!("expected exactly one report line, saw {}", lines.len()),
            Vec::new(),
        );
    }
    let report: Value = match serde_json::from_str(&lines[0][REPORT_PREFIX.len()..]) {
        Ok(report) => report,
        Err(_) => return blocked("report line is not valid JSON", Vec::new()),
    };
    let Value::Object(map) = &report else {
        return blocked("report has no checks", Vec::new());
    };
    let Some(Value::Array(raw_checks)) = map.get("checks") else {
        return blocked("report has no checks", Vec::new());
    };
    if raw_checks.is_empty() {
        return blocked("report has no checks", Vec::new());
    }
    let mut checks: Vec<Check> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for raw in raw_checks {
        let Some(check) = raw.as_object() else {
            return blocked("report contains a malformed check", checks);
        };
        let (Some(Value::String(name)), Some(Value::Bool(ok))) =
            (check.get("name"), check.get("ok"))
        else {
            return blocked("report contains a malformed check", checks);
        };
        if !REQUIRED_CHECKS.contains(&name.as_str()) {
            return blocked(format!("unexpected check {name}"), checks);
        }
        if seen.contains(name) {
            return blocked(format!("duplicate check {name}"), checks);
        }
        seen.push(name.clone());
        let detail = match check.get("detail") {
            Some(Value::String(detail)) if !detail.is_empty() => {
                Some(truncate_head(detail, MAX_REPORT_CHARS))
            }
            _ => None,
        };
        checks.push(Check {
            name: name.clone(),
            ok: *ok,
            detail,
        });
    }
    if let Some(Value::String(reason)) = map.get("blocked")
        && !reason.is_empty()
    {
        return blocked(truncate_head(reason, MAX_REPORT_CHARS), checks);
    }
    let failed: Vec<String> = checks
        .iter()
        .filter(|check| !check.ok)
        .map(|check| check.name.clone())
        .collect();
    if !failed.is_empty() {
        return Verdict {
            status: VerdictStatus::Failed,
            checks,
            failed,
            reason: None,
            duration: None,
        };
    }
    let missing: Vec<&str> = REQUIRED_CHECKS
        .iter()
        .copied()
        .filter(|required| !seen.iter().any(|name| name == required))
        .collect();
    if !missing.is_empty() {
        return blocked(format!("missing checks: {}", missing.join(",")), checks);
    }
    Verdict {
        status: VerdictStatus::Passed,
        checks,
        failed: Vec::new(),
        reason: None,
        duration: None,
    }
}

/// Combine the process outcome with the report into a verdict, in RC3's
/// order: cancelled, timed out, nonzero exit, then the report itself.
pub fn assess(exit_code: Option<i32>, stdout: &str, cancelled: bool, timed_out: bool) -> Verdict {
    if cancelled {
        return blocked("verification cancelled", Vec::new());
    }
    if timed_out {
        return blocked("verification timed out", Vec::new());
    }
    if exit_code != Some(0) {
        return blocked(
            match exit_code {
                Some(code) => format!("container exited {code}"),
                None => "container exited without a status".to_string(),
            },
            Vec::new(),
        );
    }
    parse_report(stdout)
}

/// The fixed `docker run` arguments: RC3's `dockerArgs`, plus `--pull=never`
/// so a missing image blocks the run instead of being fetched.
pub fn docker_args(staging: &Path, name: &str) -> Vec<String> {
    let mount = format!(
        "type=bind,source={},target=/source,readonly",
        staging.display()
    );
    let args: &[&str] = &[
        "run",
        "--rm",
        "--pull=never",
        "--init",
        "--name",
        name,
        "--network",
        "none",
        "--read-only",
        "--tmpfs",
        "/tmp:size=384m,mode=1777",
        "--tmpfs",
        "/data:size=32m,mode=1777",
        "--shm-size",
        "256m",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--user",
        "1000:1000",
        "--memory",
        "1536m",
        "--cpus",
        "1",
        "--pids-limit",
        "512",
        "--ulimit",
        "nofile=1024:1024",
        "--mount",
        &mount,
        "--env",
        "PORT=3000",
        "--env",
        "DATA_DIR=/data",
        "--env",
        "HOME=/tmp",
        "--env",
        "NODE_ENV=production",
        "--env",
        "TZ=UTC",
        "--stop-timeout",
        "1",
        IMAGE,
    ];
    args.iter().map(|arg| (*arg).to_string()).collect()
}

#[derive(Serialize)]
struct SeedRow<'a> {
    owner: &'a str,
    student: &'a str,
    status: &'a str,
}

/// The staged seed snapshot: validated records under the runner account,
/// compact JSON with owner/student/status key order, as `JSON.stringify`.
pub fn seed_file(records: &[Record]) -> String {
    let rows: Vec<SeedRow<'_>> = records
        .iter()
        .map(|record| SeedRow {
            owner: SEED_ACCOUNT,
            student: &record.student,
            status: &record.status,
        })
        .collect();
    serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string())
}

fn records_valid(records: &[Record]) -> bool {
    records.len() <= MAX_RECORDS
        && records.iter().all(|record| {
            STUDENTS.contains(&record.student.as_str())
                && STATUSES.contains(&record.status.as_str())
        })
}

fn random_hex(bytes: usize) -> Option<String> {
    let mut buffer = vec![0_u8; bytes];
    getrandom::fill(&mut buffer).ok()?;
    Some(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

async fn create_staging_dir(parent: &Path) -> Option<PathBuf> {
    for _ in 0..8 {
        let suffix = random_hex(8)?;
        let path = parent.join(format!("{STAGING_PREFIX}{suffix}"));
        match tokio::fs::create_dir(&path).await {
            Ok(()) => return Some(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    None
}

async fn remove_staging_dir(staging: &Path, parent: &Path) {
    // Only ever remove the directory this call created, directly under the
    // staging parent.
    if staging.parent() != Some(parent) {
        return;
    }
    let Some(name) = staging.file_name() else {
        return;
    };
    if !name.to_string_lossy().starts_with(STAGING_PREFIX) {
        return;
    }
    for attempt in 0..6 {
        match tokio::fs::remove_dir_all(staging).await {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                // Windows may hold the bind mount briefly after exit.
                if attempt < 5 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }
}

async fn write_new(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    file.write_all(contents.as_bytes()).await?;
    file.flush().await
}

fn container_name() -> Option<String> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    Some(format!(
        "nexus-attendance-{}-{millis}-{}",
        std::process::id(),
        random_hex(2)?
    ))
}

/// The first `docker.exe` on an absolute PATH entry, else in Docker Desktop's
/// two install folders: Windows can drop an over-long user PATH from Explorer's
/// session. Relative and empty entries are ignored everywhere, so nothing is
/// ever found through the working folder.
pub fn docker_program(
    path: Option<&OsStr>,
    program_files: Option<&OsStr>,
    local_app_data: Option<&OsStr>,
) -> Option<PathBuf> {
    let desktop = [
        program_files.map(|base| Path::new(base).join(r"Docker\Docker\resources\bin")),
        local_app_data.map(|base| Path::new(base).join(r"Programs\DockerDesktop\resources\bin")),
    ];
    path.into_iter()
        .flat_map(std::env::split_paths)
        .chain(desktop.into_iter().flatten())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("docker.exe"))
        .find(|binary| binary.is_file())
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    // Docker's helpers sit beside it and may not be on this process's PATH.
    if program.is_absolute()
        && let Some(dir) = program.parent()
    {
        let inherited = std::env::var_os("PATH");
        let dirs = std::iter::once(dir.to_path_buf())
            .chain(inherited.iter().flat_map(std::env::split_paths));
        if let Ok(path) = std::env::join_paths(dirs) {
            command.env("PATH", path);
        }
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Drain stdout keeping only the last 40,000 characters, as RC3 does. Bytes
/// are decoded incrementally so a multibyte character split across chunks is
/// not mangled.
async fn drain_stdout<R: AsyncRead + Unpin>(mut reader: R) -> String {
    let mut text = String::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(count) => {
                let mut data = pending.clone();
                data.extend_from_slice(&buffer[..count]);
                match std::str::from_utf8(&data) {
                    Ok(decoded) => {
                        text.push_str(decoded);
                        pending.clear();
                    }
                    Err(error) if error.error_len().is_none() => {
                        let valid = error.valid_up_to();
                        if let Ok(decoded) = std::str::from_utf8(&data[..valid]) {
                            text.push_str(decoded);
                        }
                        pending = data[valid..].to_vec();
                    }
                    Err(_) => {
                        text.push_str(&String::from_utf8_lossy(&data));
                        pending.clear();
                    }
                }
                text = retain_tail(&text, STDOUT_TAIL_CHARS);
            }
            Err(_) => break,
        }
    }
    text
}

/// Drain stderr without keeping or logging any of it, so the child can never
/// block on a full pipe.
async fn drain_discard<R: AsyncRead + Unpin>(mut reader: R) {
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// Stop this run only: kill our docker client child, then ask Docker to kill
/// our own uniquely named container (bounded, errors ignored).
async fn terminate(child: &mut Child, program: &Path, name: &str) {
    let _ = child.start_kill();
    let mut kill = command(program);
    kill.arg("kill")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Ok(mut kill_child) = kill.spawn() {
        let _ = tokio::time::timeout(KILL_TIMEOUT, kill_child.wait()).await;
    }
}

/// Verify one reviewed revision against already-validated-form records. The
/// source must be one of the three exact reviewed sources.
pub async fn verify(revision: &Revision, records: &[Record], cancel: CancellationToken) -> Verdict {
    let parent = std::env::temp_dir();
    // Resolved once, so `run` and `kill` use the same program. With none found
    // the empty path cannot spawn, and the run blocks without any search.
    let program = docker_program(
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("ProgramFiles").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    )
    .unwrap_or_default();
    verify_with(
        &program,
        DEFAULT_TIMEOUT,
        &parent,
        revision.source,
        records,
        cancel,
    )
    .await
}

// Verify with the docker program, timeout and staging parent injected. The
// production path is `verify`; tests use this to point at a fake or missing
// docker and to observe staging cleanup in a private parent folder.
pub async fn verify_with(
    program: &Path,
    timeout: Duration,
    staging_parent: &Path,
    source: &str,
    records: &[Record],
    cancel: CancellationToken,
) -> Verdict {
    if cancel.is_cancelled() {
        return blocked("verification cancelled", Vec::new());
    }
    if source.is_empty() || source.len() > MAX_SOURCE_BYTES || trusted(source).is_none() {
        return blocked("untrusted attendance source", Vec::new());
    }
    if !records_valid(records) {
        return blocked("invalid attendance records", Vec::new());
    }

    let started = Instant::now();
    let Some(staging) = create_staging_dir(staging_parent).await else {
        return blocked("verification could not start", Vec::new());
    };

    // Verify one trusted revision against the host's saved records. Staging
    // holds only the rendered server and the seed snapshot; the container
    // gets it read-only and copies the seed into tmpfs before the browser
    // runs. This block runs under the always-cleanup below.
    let mut verdict = async {
        let Some(name) = container_name() else {
            return blocked("verification could not start", Vec::new());
        };
        if write_new(&staging.join("server.mjs"), source)
            .await
            .is_err()
            || write_new(&staging.join("seed-records.json"), &seed_file(records))
                .await
                .is_err()
        {
            return blocked("verification could not start", Vec::new());
        }
        if cancel.is_cancelled() {
            return blocked("verification cancelled", Vec::new());
        }

        let mut run = command(program);
        run.args(docker_args(&staging, &name))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = match run.spawn() {
            Ok(child) => child,
            Err(_) => return blocked("docker could not start", Vec::new()),
        };
        let Some(stdout_pipe) = child.stdout.take() else {
            return blocked("docker could not start", Vec::new());
        };
        let Some(stderr_pipe) = child.stderr.take() else {
            return blocked("docker could not start", Vec::new());
        };
        let stdout_task = tokio::spawn(drain_stdout(stdout_pipe));
        let stderr_task = tokio::spawn(drain_discard(stderr_pipe));

        let mut cancelled = false;
        let mut timed_out = false;
        let status = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancelled = true;
                terminate(&mut child, program, &name).await;
                child.wait().await.ok()
            }
            _ = tokio::time::sleep(timeout) => {
                timed_out = true;
                terminate(&mut child, program, &name).await;
                child.wait().await.ok()
            }
            result = child.wait() => result.ok(),
        };
        let stdout = stdout_task.await.unwrap_or_default();
        let _ = stderr_task.await;

        assess(
            status.and_then(|status| status.code()),
            &stdout,
            cancelled,
            timed_out,
        )
    }
    .await;

    verdict.duration = Some(started.elapsed());
    remove_staging_dir(&staging, staging_parent).await;
    verdict
}

#[cfg(test)]
mod tests {
    use super::{retain_tail, truncate_head};

    #[test]
    fn tail_keeps_only_the_last_40000_chars() {
        let text = "a".repeat(50_000);
        let tail = retain_tail(&text, 40_000);
        assert_eq!(tail.chars().count(), 40_000);
        assert_eq!(tail, "a".repeat(40_000));

        let mixed = "ab".repeat(25_000);
        assert_eq!(retain_tail(&mixed, 40_000), "ab".repeat(20_000));
    }

    #[test]
    fn tail_and_head_are_char_safe_for_multibyte_text() {
        let text = "é".repeat(45_000);
        let tail = retain_tail(&text, 40_000);
        assert_eq!(tail.chars().count(), 40_000);
        assert_eq!(tail, "é".repeat(40_000));

        let head = truncate_head(&"ü".repeat(400), 300);
        assert_eq!(head.chars().count(), 300);
        assert_eq!(head, "ü".repeat(300));

        assert_eq!(retain_tail("short", 40_000), "short");
        assert_eq!(truncate_head("short", 300), "short");
    }
}
