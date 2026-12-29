// Trusted Docker verifier: pure report verdicts, the fixed container
// contract, and staging cleanup. Real Docker runs only in the #[ignore]d
// test at the bottom (cargo test --test verifier -- --include-ignored).

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_desktop::attendance::edit::{Build, IsCurrent, RealStore, RealVerifier, SessionResolver};
use nexus_desktop::attendance::store::{Record, Store};
use nexus_desktop::attendance::template::{Revision, Status as TemplateStatus, render};
use nexus_desktop::attendance::verify::{
    IMAGE, REQUIRED_CHECKS, VerdictStatus, assess, docker_args, docker_program, parse_report,
    seed_file, verify, verify_with,
};
use nexus_desktop::attendance::worker::{BoxFut, Propose, WorkerError};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn complete_fragments() -> Vec<String> {
    REQUIRED_CHECKS
        .iter()
        .map(|name| format!(r#"{{"name":"{name}","ok":true}}"#))
        .collect()
}

fn report_line(report_json: &str) -> String {
    format!("NEXUS_REPORT {report_json}\n")
}

fn good_stdout() -> String {
    report_line(&format!(
        r#"{{"checks":[{}]}}"#,
        complete_fragments().join(",")
    ))
}

fn record(student: &str, status: &str) -> Record {
    Record {
        student: student.to_string(),
        status: status.to_string(),
    }
}

fn saved_records() -> Vec<Record> {
    vec![
        record("Alex Demo", "present"),
        record("Blair Demo", "absent"),
    ]
}

fn staging_parent(name: &str) -> PathBuf {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "nexus-verifier-{name}-{}-{millis}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn assert_no_staging(parent: &Path) {
    let leftovers: Vec<String> = std::fs::read_dir(parent)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("nexus-attendance-verify-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "staging dirs left behind: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(parent);
}

// The fake dockers, examples of this package. A full `cargo test` builds them
// up front; `cargo test --test verifier` alone does not, so build one on
// demand in that case.
fn example(name: &str) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let fake = target
        .join(profile)
        .join("examples")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if !fake.is_file() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "--example", name])
            .arg("--manifest-path")
            .arg(&manifest)
            .env("CARGO_BUILD_JOBS", "2")
            .env("CARGO_INCREMENTAL", "0")
            .status()
            .expect("cargo build --example");
        assert!(
            status.success() && fake.is_file(),
            "missing {} after on-demand build",
            fake.display()
        );
    }
    fake
}

#[test]
fn a_complete_report_passes_exactly_once() {
    let verdict = assess(Some(0), &good_stdout(), false, false);
    assert_eq!(verdict.status, VerdictStatus::Passed);
    let names: Vec<&str> = verdict
        .checks
        .iter()
        .map(|check| check.name.as_str())
        .collect();
    assert_eq!(names, REQUIRED_CHECKS.to_vec());
    assert!(verdict.checks.iter().all(|check| check.ok));
    assert!(verdict.failed.is_empty());
    assert_eq!(verdict.reason, None);
    assert_eq!(parse_report(&good_stdout()).status, VerdictStatus::Passed);
}

#[test]
fn a_missing_required_check_blocks() {
    let checks: Vec<String> = complete_fragments()
        .into_iter()
        .filter(|fragment| !fragment.contains("absent-filter"))
        .collect();
    let stdout = report_line(&format!(r#"{{"checks":[{}]}}"#, checks.join(",")));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(
        verdict.reason.as_deref(),
        Some("missing checks: absent-filter")
    );
}

#[test]
fn a_duplicate_check_blocks() {
    let mut checks = complete_fragments();
    checks.push(r#"{"name":"saved-records","ok":true}"#.to_string());
    let stdout = report_line(&format!(r#"{{"checks":[{}]}}"#, checks.join(",")));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(
        verdict.reason.as_deref(),
        Some("duplicate check saved-records")
    );
}

#[test]
fn an_unknown_check_blocks() {
    let mut checks = complete_fragments();
    checks.push(r#"{"name":"totally-fine","ok":true}"#.to_string());
    let stdout = report_line(&format!(r#"{{"checks":[{}]}}"#, checks.join(",")));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(
        verdict.reason.as_deref(),
        Some("unexpected check totally-fine")
    );
}

#[test]
fn a_real_failure_is_failed_even_when_later_checks_never_ran() {
    let keep = [
        "saved-records",
        "sandbox-network-blocked",
        "sign-in-required",
        "record-and-list",
    ];
    let mut checks: Vec<String> = complete_fragments()
        .into_iter()
        .filter(|fragment| keep.iter().any(|name| fragment.contains(name)))
        .collect();
    checks.push(
        r#"{"name":"absent-filter","ok":false,"detail":"Absent showed every row"}"#.to_string(),
    );
    let stdout = report_line(&format!(r#"{{"checks":[{}]}}"#, checks.join(",")));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Failed);
    assert_eq!(verdict.failed, ["absent-filter"]);
    assert_eq!(verdict.reason, None);
}

#[test]
fn a_nonzero_exit_blocks_a_passing_report() {
    assert_eq!(
        assess(Some(1), &good_stdout(), false, false).status,
        VerdictStatus::Blocked
    );
    let verdict = assess(Some(1), &good_stdout(), false, false);
    assert_eq!(verdict.reason.as_deref(), Some("container exited 1"));
    let no_status = assess(None, &good_stdout(), false, false);
    assert_eq!(
        no_status.reason.as_deref(),
        Some("container exited without a status")
    );
}

#[test]
fn malformed_missing_or_unparsable_reports_block() {
    let clean = good_stdout();
    for stdout in [
        String::new(),
        "no report here".to_string(),
        "NEXUS_REPORT {not json}\n".to_string(),
        format!("{clean}{clean}"),
        report_line(r#"{"checks":[]}"#),
        report_line("{}"),
        report_line("[]"),
        report_line("null"),
    ] {
        assert_eq!(
            assess(Some(0), &stdout, false, false).status,
            VerdictStatus::Blocked,
            "stdout: {stdout:?}"
        );
    }
    // Malformed check: name is not a string, ok is not a bool.
    let mut malformed = complete_fragments();
    malformed[0] = r#"{"name":7,"ok":"yes"}"#.to_string();
    let stdout = report_line(&format!(r#"{{"checks":[{}]}}"#, malformed.join(",")));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(
        verdict.reason.as_deref(),
        Some("report contains a malformed check")
    );
    // Explicit blocked field.
    let stdout = report_line(&format!(
        r#"{{"checks":[{}],"blocked":"browser missing"}}"#,
        complete_fragments().join(",")
    ));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(verdict.reason.as_deref(), Some("browser missing"));
}

#[test]
fn timeout_and_cancellation_block_instead_of_a_verdict() {
    let stdout = good_stdout();
    let timed_out = assess(None, &stdout, false, true);
    assert_eq!(timed_out.status, VerdictStatus::Blocked);
    assert_eq!(timed_out.reason.as_deref(), Some("verification timed out"));
    let cancelled = assess(None, &stdout, true, false);
    assert_eq!(cancelled.status, VerdictStatus::Blocked);
    assert_eq!(cancelled.reason.as_deref(), Some("verification cancelled"));
    // Cancellation wins over timeout, as in RC3.
    let both = assess(None, &stdout, true, true);
    assert_eq!(both.reason.as_deref(), Some("verification cancelled"));
}

#[test]
fn detail_and_blocked_truncate_to_300_chars_without_panicking() {
    let long_detail = "é".repeat(400);
    let mut checks = complete_fragments();
    checks[0] = format!(r#"{{"name":"saved-records","ok":true,"detail":"{long_detail}"}}"#);
    let stdout = report_line(&format!(r#"{{"checks":[{}]}}"#, checks.join(",")));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Passed);
    let detail = verdict.checks[0].detail.clone().expect("detail kept");
    assert_eq!(detail.chars().count(), 300);
    assert_eq!(detail, "é".repeat(300));

    // An empty-string detail is omitted, exactly as RC3 omits it.
    let mut checks = complete_fragments();
    checks[0] = r#"{"name":"saved-records","ok":true,"detail":""}"#.to_string();
    let stdout = report_line(&format!(r#"{{"checks":[{}]}}"#, checks.join(",")));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.checks[0].detail, None);

    let long_blocked = "ü".repeat(400);
    let stdout = report_line(&format!(
        r#"{{"checks":[{}],"blocked":"{long_blocked}"}}"#,
        complete_fragments().join(",")
    ));
    let verdict = assess(Some(0), &stdout, false, false);
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    let reason = verdict.reason.clone().expect("reason");
    assert_eq!(reason.chars().count(), 300);
    assert_eq!(reason, "ü".repeat(300));
}

#[test]
fn docker_args_match_the_rc3_contract_exactly() {
    let args = docker_args(Path::new(r"C:\staging"), "nexus-attendance-test");
    let mounts: Vec<&str> = args
        .windows(2)
        .filter(|pair| pair[0] == "--mount")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(
        mounts,
        ["type=bind,source=C:\\staging,target=/source,readonly"]
    );
    let value_after = |flag: &str| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
    };
    assert_eq!(value_after("--network"), Some("none"));
    assert_eq!(value_after("--memory"), Some("1536m"));
    assert_eq!(value_after("--cpus"), Some("1"));
    assert_eq!(value_after("--pids-limit"), Some("512"));
    assert_eq!(value_after("--cap-drop"), Some("ALL"));
    assert_eq!(value_after("--user"), Some("1000:1000"));
    assert!(args.iter().any(|arg| arg == "--read-only"));
    assert!(!args.iter().any(|arg| arg == "-p" || arg == "--publish"));
    assert!(!args.iter().any(|arg| arg == "--env-file"));
    assert!(!args.iter().any(|arg| arg.contains("docker.sock")));
    assert_eq!(args.last().map(String::as_str), Some(IMAGE));

    // The full list equals RC3's dockerArgs (verify.mjs:139-164) verbatim.
    let expected: Vec<String> = [
        "run",
        "--rm",
        "--pull=never",
        "--init",
        "--name",
        "nexus-attendance-test",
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
        r"type=bind,source=C:\staging,target=/source,readonly",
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
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect();
    assert_eq!(args, expected);
}

#[test]
fn seed_file_matches_the_js_shape() {
    assert_eq!(
        seed_file(&saved_records()),
        r#"[{"owner":"room-north","student":"Alex Demo","status":"present"},{"owner":"room-north","student":"Blair Demo","status":"absent"}]"#
    );
    assert_eq!(seed_file(&[]), "[]");
}

#[tokio::test]
async fn an_already_cancelled_token_blocks_before_docker() {
    let parent = staging_parent("already-cancelled");
    let token = CancellationToken::new();
    token.cancel();
    let missing_program = parent.join("no-such-docker.exe");
    let started = std::time::Instant::now();
    let verdict = verify_with(
        &missing_program,
        Duration::from_secs(120),
        &parent,
        render(None).source,
        &saved_records(),
        token,
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(verdict.reason.as_deref(), Some("verification cancelled"));
    assert_no_staging(&parent);
}

#[tokio::test]
async fn arbitrary_source_and_invalid_records_are_refused_before_staging() {
    let Some(root) = child_root() else {
        // A docker.exe is within reach, so a regressed gate would run it.
        let root = staging_parent("refused-input");
        let bin = root.join("on path");
        install_fake_docker(&bin);
        let path = std::env::join_paths([bin]).unwrap();
        let log = rerun_isolated(
            "arbitrary_source_and_invalid_records_are_refused_before_staging",
            &root,
            &path,
            &[("NEXUS_FAKE_DOCKER", "missing-image")],
        );
        assert_eq!(log, "", "docker ran for refused input");
        let _ = std::fs::remove_dir_all(root);
        return;
    };
    isolated_lookup(&root).expect("fake docker");
    let bogus = Revision {
        source: "process.exit(0)",
        revision_id: "bogus".to_string(),
    };
    let verdict = verify(&bogus, &saved_records(), CancellationToken::new()).await;
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert!(
        verdict
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("source")),
        "{verdict:?}"
    );

    let mallory = vec![record("Mallory", "present")];
    let verdict = verify(&render(None), &mallory, CancellationToken::new()).await;
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert!(
        verdict
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("records")),
        "{verdict:?}"
    );

    let mut too_many = saved_records();
    too_many.resize(101, record("Alex Demo", "present"));
    let verdict = verify(&render(None), &too_many, CancellationToken::new()).await;
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert!(
        verdict
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("records")),
        "{verdict:?}"
    );

    let bad_status = vec![record("Alex Demo", "late")];
    let verdict = verify(&render(None), &bad_status, CancellationToken::new()).await;
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert!(
        verdict
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("records")),
        "{verdict:?}"
    );
}

#[tokio::test]
async fn a_missing_docker_binary_blocks_and_removes_staging() {
    let parent = staging_parent("spawn-failure");
    let missing_program = parent.join("no-such-docker.exe");
    let verdict = verify_with(
        &missing_program,
        Duration::from_secs(120),
        &parent,
        render(None).source,
        &saved_records(),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(verdict.reason.as_deref(), Some("docker could not start"));
    assert!(verdict.duration.is_some());
    assert_no_staging(&parent);
}

#[tokio::test]
async fn cancellation_kills_the_run_and_removes_staging() {
    let parent = staging_parent("cancel-cleanup");
    let program = example("fake_sleep");
    let token = CancellationToken::new();
    let task_token = token.clone();
    let task_parent = parent.clone();
    let task = tokio::spawn(async move {
        verify_with(
            &program,
            Duration::from_secs(120),
            &task_parent,
            render(None).source,
            &saved_records(),
            task_token,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    token.cancel();
    let verdict = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("verification ignored cancellation")
        .expect("verification task panicked");
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(verdict.reason.as_deref(), Some("verification cancelled"));
    assert_no_staging(&parent);
}

#[tokio::test]
async fn timeout_blocks_and_removes_staging() {
    let parent = staging_parent("timeout-cleanup");
    let verdict = tokio::time::timeout(
        Duration::from_secs(10),
        verify_with(
            &example("fake_sleep"),
            Duration::from_millis(300),
            &parent,
            render(None).source,
            &saved_records(),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("verification ignored its timeout");
    assert_eq!(verdict.status, VerdictStatus::Blocked);
    assert_eq!(verdict.reason.as_deref(), Some("verification timed out"));
    assert_no_staging(&parent);
}

const PROGRAM_FILES_BIN: &str = r"Docker\Docker\resources\bin";
const LOCAL_APP_DATA_BIN: &str = r"Programs\DockerDesktop\resources\bin";

/// An empty `docker.exe` in `dir`, for lookups that never run it.
fn plant(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let binary = dir.join("docker.exe");
    std::fs::write(&binary, b"").unwrap();
    binary
}

/// The fake docker, installed as `docker.exe` in `dir`.
fn install_fake_docker(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let binary = dir.join("docker.exe");
    std::fs::copy(example("fake_docker"), &binary).unwrap();
    binary
}

#[test]
fn path_docker_wins_and_is_absolute() {
    let root = staging_parent("path-wins");
    let first = plant(&root.join("first on path"));
    let second = plant(&root.join("second"));
    let program_files = root.join("Program Files");
    plant(&program_files.join(PROGRAM_FILES_BIN));
    let path = std::env::join_paths([
        root.join("empty"),
        first.parent().unwrap().to_path_buf(),
        second.parent().unwrap().to_path_buf(),
    ])
    .unwrap();

    let found = docker_program(Some(&path), Some(program_files.as_os_str()), None).unwrap();
    assert!(found.is_absolute());
    assert_eq!(found, first);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn finds_docker_desktop_outside_path() {
    let root = staging_parent("desktop-folders");
    let program_files = root.join("Program Files");
    let local = root.join("Local App Data");
    let machine = plant(&program_files.join(PROGRAM_FILES_BIN));
    let per_user = plant(&local.join(LOCAL_APP_DATA_BIN));
    let path = std::env::join_paths([root.join("empty")]).unwrap();
    let find = |path: Option<&OsStr>| {
        docker_program(
            path,
            Some(program_files.as_os_str()),
            Some(local.as_os_str()),
        )
    };

    assert_eq!(find(Some(&path)), Some(machine.clone()));
    assert_eq!(find(None), Some(machine.clone()));
    std::fs::remove_file(&machine).unwrap();
    assert_eq!(find(Some(&path)), Some(per_user.clone()));
    // A directory with that name is not a program.
    std::fs::create_dir(&machine).unwrap();
    assert_eq!(find(Some(&path)), Some(per_user.clone()));
    std::fs::remove_file(&per_user).unwrap();
    assert_eq!(find(Some(&path)), None);
    assert_eq!(docker_program(None, None, None), None);
    let _ = std::fs::remove_dir_all(root);
}

// `verify()` finds docker through its own process environment, so the tests
// below run their body in a second copy of this test binary with a private one.
const CHILD_ROOT: &str = "NEXUS_VERIFIER_CHILD";
const CHILD_LOG: &str = "NEXUS_FAKE_DOCKER_LOG";

fn child_root() -> Option<PathBuf> {
    std::env::var_os(CHILD_ROOT).map(PathBuf::from)
}

/// Run `test` again with PATH, the install folders, the temp folder and the
/// working folder all inside `root`. Returns the fake docker's log.
fn rerun_isolated(test: &str, root: &Path, path: &OsStr, envs: &[(&str, &str)]) -> String {
    let cwd = root.join("cwd");
    let tmp = root.join("tmp");
    let log = root.join("docker-calls.log");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .current_dir(&cwd)
        .env(CHILD_ROOT, root)
        .env("PATH", path)
        .env("ProgramFiles", root.join("Program Files"))
        // With it set, Windows restores the real ProgramFiles in the child.
        .env_remove("ProgramW6432")
        .env("LOCALAPPDATA", root.join("Local App Data"))
        .env("TEMP", &tmp)
        .env("TMP", &tmp)
        .env(CHILD_LOG, &log)
        .envs(envs.iter().copied())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_no_staging(&tmp);
    std::fs::read_to_string(log).unwrap_or_default()
}

/// What this child would resolve. Refuses to go on if that is not a fixture.
fn isolated_lookup(root: &Path) -> Option<PathBuf> {
    let found = docker_program(
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("ProgramFiles").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
    );
    assert!(
        found.as_deref().is_none_or(|path| path.starts_with(root)),
        "docker outside the fixture: {found:?}"
    );
    found
}

#[tokio::test]
async fn absent_docker_blocks_with_docker_could_not_start() {
    if let Some(root) = child_root() {
        assert_eq!(isolated_lookup(&root), None);
        let verdict = verify(&render(None), &saved_records(), CancellationToken::new()).await;
        assert_eq!(verdict.status, VerdictStatus::Blocked);
        assert_eq!(verdict.reason.as_deref(), Some("docker could not start"));
        assert!(verdict.duration.is_some());
        return;
    }
    // Every docker.exe here is reachable only from the working folder.
    let root = staging_parent("absent-docker");
    let cwd = root.join("cwd");
    for dir in ["", "relative", PROGRAM_FILES_BIN, LOCAL_APP_DATA_BIN] {
        install_fake_docker(&cwd.join(dir));
    }
    install_fake_docker(&cwd.join("relative base").join(PROGRAM_FILES_BIN));
    let log = rerun_isolated(
        "absent_docker_blocks_with_docker_could_not_start",
        &root,
        OsStr::new(".;relative;;"),
        &[("ProgramFiles", "relative base"), ("LOCALAPPDATA", "")],
    );
    assert_eq!(log, "", "a docker under the working folder ran");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn run_and_kill_use_the_same_executable() {
    if let Some(root) = child_root() {
        let resolved = isolated_lookup(&root).expect("fake docker");
        let token = CancellationToken::new();
        let task_token = token.clone();
        let task =
            tokio::spawn(async move { verify(&render(None), &saved_records(), task_token).await });
        let log = PathBuf::from(std::env::var_os(CHILD_LOG).unwrap());
        tokio::time::timeout(Duration::from_secs(10), async {
            while !std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("exe\trun\t")
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("docker run never started");
        // A docker appearing earlier on PATH mid-run must not get the kill.
        std::fs::copy(&resolved, root.join("early").join("docker.exe")).unwrap();
        token.cancel();
        let verdict = tokio::time::timeout(Duration::from_secs(20), task)
            .await
            .expect("verification ignored cancellation")
            .unwrap();
        assert_eq!(verdict.reason.as_deref(), Some("verification cancelled"));
        return;
    }
    let root = staging_parent("run-and-kill");
    let installed = install_fake_docker(&root.join("Program Files").join(PROGRAM_FILES_BIN));
    let early = root.join("early");
    std::fs::create_dir_all(&early).unwrap();
    let log = rerun_isolated(
        "run_and_kill_use_the_same_executable",
        &root,
        early.as_os_str(),
        &[
            ("NEXUS_FAKE_DOCKER", "hang"),
            ("NEXUS_FAKE_DOCKER_RECORD_EXE", "1"),
        ],
    );
    // `exe <verb> <own path> <first PATH entry> <second PATH entry>`
    let calls: Vec<Vec<&str>> = log
        .lines()
        .filter_map(|line| line.strip_prefix("exe\t"))
        .map(|line| line.split('\t').collect())
        .collect();
    let verbs: Vec<&str> = calls.iter().map(|call| call[0]).collect();
    assert_eq!(verbs, ["run", "kill"], "{log}");
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap();
    for call in &calls {
        assert_eq!(
            canonical(Path::new(call[1])),
            canonical(&installed),
            "{log}"
        );
        // Docker's helpers sit beside it, so its folder leads the child PATH.
        assert_eq!(
            canonical(Path::new(call[2])),
            canonical(installed.parent().unwrap()),
            "{log}"
        );
        // The inherited PATH follows it.
        assert_eq!(canonical(Path::new(call[3])), canonical(&early), "{log}");
    }
    let _ = std::fs::remove_dir_all(root);
}

/// One signed-in, current document whose worker always proposes "absent".
struct Editor;

impl SessionResolver for Editor {
    fn resolve_owner(&self) -> BoxFut<'_, Option<String>> {
        Box::pin(async { Some("room-north".to_string()) })
    }
}

impl IsCurrent for Editor {
    fn is_current(&self) -> BoxFut<'_, bool> {
        Box::pin(async { true })
    }
}

impl Propose for Editor {
    fn propose(
        &self,
        _brief: String,
        _feedback: Option<Vec<String>>,
    ) -> BoxFut<'_, Result<Value, WorkerError>> {
        Box::pin(async { Ok(json!({ "operation": "add-status-filter", "status": "absent" })) })
    }
}

#[tokio::test]
async fn missing_image_blocks() {
    if let Some(root) = child_root() {
        isolated_lookup(&root).expect("fake docker");
        let verdict = verify(&render(None), &saved_records(), CancellationToken::new()).await;
        assert_eq!(verdict.status, VerdictStatus::Blocked);
        assert_eq!(verdict.reason.as_deref(), Some("container exited 125"));

        let store = Store::new(root.join("store"));
        let accepted = store.open("room-north").await.unwrap();
        let editor = Arc::new(Editor);
        let build = Build::new(
            Arc::new(RealStore(store.clone())),
            editor.clone(),
            editor.clone(),
            Arc::new(RealVerifier),
            editor,
            Arc::new(Mutex::new(HashSet::new())),
        );
        let request = json!({
            "snapshotId": accepted.snapshot_id,
            "brief": "Add an Absent view",
        });
        assert_eq!(
            build.edit(Some(&request)).await,
            json!({ "ok": false, "code": "verification-unavailable", "checks": [] })
        );
        assert_eq!(store.open("room-north").await.unwrap(), accepted);
        return;
    }
    let root = staging_parent("missing-image");
    let bin = root.join("on path");
    install_fake_docker(&bin);
    let path: OsString = std::env::join_paths([bin]).unwrap();
    let log = rerun_isolated(
        "missing_image_blocks",
        &root,
        &path,
        &[("NEXUS_FAKE_DOCKER", "missing-image")],
    );
    let calls: Vec<&str> = log
        .lines()
        .filter_map(|line| line.split_once('\t').map(|(_, args)| args))
        .collect();
    // One run for the direct verification and one for the edit; a missing
    // image is never pulled, built or retried.
    assert_eq!(calls.len(), 2, "{log}");
    for call in calls {
        assert!(call.starts_with("run|--rm|--pull=never|"), "{call}");
    }
    let _ = std::fs::remove_dir_all(root);
}

// Opt-in Docker integration proof against the already-built isolated runner
// image. Run once with: cargo test --test verifier -- --include-ignored
#[tokio::test]
#[ignore = "requires the local nexus-attendance-runner:desktop-v1 Docker image"]
async fn real_docker_base_absent_and_present() {
    let records = saved_records();
    let before = records.clone();

    let base = verify(&render(None), &records, CancellationToken::new()).await;
    assert_eq!(base.status, VerdictStatus::Failed, "{base:?}");
    assert_eq!(base.failed, ["absent-filter"], "{base:?}");

    let absent = verify(
        &render(Some(TemplateStatus::Absent)),
        &records,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(absent.status, VerdictStatus::Passed, "{absent:?}");
    let mut names: Vec<&str> = absent
        .checks
        .iter()
        .map(|check| check.name.as_str())
        .collect();
    names.sort();
    let mut expected: Vec<&str> = REQUIRED_CHECKS.to_vec();
    expected.sort();
    assert_eq!(names, expected, "{absent:?}");
    assert!(absent.checks.iter().all(|check| check.ok), "{absent:?}");

    let present = verify(
        &render(Some(TemplateStatus::Present)),
        &records,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(present.status, VerdictStatus::Failed, "{present:?}");
    assert_eq!(present.failed, ["absent-filter"], "{present:?}");

    assert_eq!(records, before, "caller records were mutated");
}
