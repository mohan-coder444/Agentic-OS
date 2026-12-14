// Trusted Docker verifier: pure report verdicts, the fixed container
// contract, and staging cleanup. Real Docker runs only in the #[ignore]d
// test at the bottom (cargo test --test verifier -- --include-ignored).

use std::path::{Path, PathBuf};
use std::time::Duration;

use nexus_desktop::attendance::store::Record;
use nexus_desktop::attendance::template::{Revision, Status as TemplateStatus, render};
use nexus_desktop::attendance::verify::{
    IMAGE, REQUIRED_CHECKS, VerdictStatus, assess, docker_args, parse_report, seed_file, verify,
    verify_with,
};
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

// The fake sleeping docker, an example of this package. A full `cargo test`
// builds it up front; `cargo test --test verifier` alone does not, so build
// it on demand in that case.
fn fake_sleep() -> PathBuf {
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
        .join(format!("fake_sleep{}", std::env::consts::EXE_SUFFIX));
    if !fake.is_file() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "--example", "fake_sleep"])
            .arg("--manifest-path")
            .arg(&manifest)
            .env("CARGO_BUILD_JOBS", "2")
            .env("CARGO_INCREMENTAL", "0")
            .status()
            .expect("cargo build --example fake_sleep");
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
    let program = fake_sleep();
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
            &fake_sleep(),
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
