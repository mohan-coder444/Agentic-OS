// Service controls: settings, gateway health and docker compose.
//
// Docker is never run here. Each case points the runner at a fake docker
// (tests/fake_docker.rs, built as an example) that records its arguments and
// working folder and then behaves as the case asks, or at a path that does
// not exist.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use nexus_desktop::services::{
    Compose, Health, Outcome, Settings, start_services, start_without_folder, stop_services,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nexus-t2-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// The fake docker, built by cargo as an example of this package.
// `cargo test` builds the examples into <target>/<profile>/examples.
fn fake_docker() -> PathBuf {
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
        .join(format!("fake_docker{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "missing {}", fake.display());
    fake
}

struct Fake {
    compose: Compose,
    log: PathBuf,
}

fn fake(name: &str, behavior: &str, timeout: Duration) -> Fake {
    let dir = temp_dir(&format!("fake-{name}"));
    let log = dir.join("calls.log");
    Fake {
        compose: Compose::with_binary(fake_docker(), timeout)
            .env("NEXUS_FAKE_DOCKER", behavior)
            .env("NEXUS_FAKE_DOCKER_LOG", &log),
        log,
    }
}

fn calls(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

const LONG: Duration = Duration::from_secs(30);

#[test]
fn start_without_folder_asks_for_one() {
    let outcome = start_without_folder();
    assert_eq!(outcome.code, "no-project-folder");
    assert_eq!(outcome.message, "Choose the Nexus AI project folder first.");
    assert!(!outcome.ok);
}

#[test]
fn compose_timeout_is_five_minutes_by_default() {
    assert_eq!(Compose::docker().timeout(), Duration::from_secs(300));
}

#[tokio::test]
async fn no_folder_never_spawns() {
    let f = fake("none", "ok", LONG);
    let start = start_services(&f.compose, None).await;
    assert_eq!(
        start,
        Outcome::failed(
            "no-project-folder",
            "Choose the Nexus AI project folder first."
        )
    );
    let stop = stop_services(&f.compose, None).await;
    assert_eq!(
        stop,
        Outcome::failed("no-project-folder", "No project folder is configured.")
    );
    assert_eq!(calls(&f.log), "");
}

#[tokio::test]
async fn a_missing_folder_is_not_a_missing_binary() {
    let f = fake("gone", "ok", LONG);
    let gone = temp_dir("gone").join("moved away");
    for outcome in [
        start_services(&f.compose, Some(&gone)).await,
        stop_services(&f.compose, Some(&gone)).await,
    ] {
        assert_eq!(
            outcome,
            Outcome::failed(
                "project-folder-missing",
                "The project folder no longer exists. Choose it again."
            )
        );
    }
    // A file is not a folder either.
    let file = temp_dir("file").join("docker-compose.yml");
    std::fs::write(&file, "services: {}\n").unwrap();
    assert_eq!(
        start_services(&f.compose, Some(&file)).await.code,
        "project-folder-missing"
    );
    assert_eq!(calls(&f.log), "");
}

#[tokio::test]
async fn a_missing_binary_is_reported() {
    let compose = Compose::with_binary(temp_dir("nobin").join("docker.exe"), LONG);
    let project = temp_dir("nobin-project");
    assert_eq!(
        start_services(&compose, Some(&project)).await,
        Outcome::failed(
            "docker-missing",
            "Docker Desktop is not installed on this machine."
        )
    );
}

#[tokio::test]
async fn success_runs_the_fixed_commands_in_the_folder() {
    let f = fake("ok", "ok", LONG);
    let project = temp_dir("with spaces").join("Nexus AI project");
    std::fs::create_dir_all(&project).unwrap();

    assert_eq!(
        start_services(&f.compose, Some(&project)).await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    assert_eq!(
        stop_services(&f.compose, Some(&project)).await,
        Outcome::succeeded("stopped", "Nexus AI services stopped.")
    );
    let canonical = std::fs::canonicalize(&project).unwrap();
    let log = calls(&f.log);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    for (line, args) in lines.iter().zip(["compose|up|-d", "compose|stop"]) {
        let (cwd, got) = line.split_once('\t').unwrap();
        assert_eq!(got, args);
        assert_eq!(
            std::fs::canonicalize(cwd).unwrap(),
            canonical,
            "runs in the project folder"
        );
    }
}

#[tokio::test]
async fn a_stopped_daemon_is_reported() {
    let f = fake("daemon", "daemon-down", LONG);
    let project = temp_dir("daemon-project");
    assert_eq!(
        start_services(&f.compose, Some(&project)).await,
        Outcome::failed(
            "docker-not-running",
            "Docker Desktop is not running. Start it and try again."
        )
    );
}

#[tokio::test]
async fn compose_failure_carries_trimmed_stderr() {
    let f = fake("fail", "fail", LONG);
    let project = temp_dir("fail-project");
    assert_eq!(
        stop_services(&f.compose, Some(&project)).await,
        Outcome::failed(
            "compose-failed",
            "no configuration file provided: not found"
        )
    );
    let f = fake("silent", "fail-silent", LONG);
    assert_eq!(
        start_services(&f.compose, Some(&project)).await,
        Outcome::failed("compose-failed", "docker compose failed.")
    );
}

#[tokio::test]
async fn a_hung_compose_times_out_and_is_killed() {
    let f = fake("hang", "hang", Duration::from_millis(700));
    let project = temp_dir("hang-project");
    let started = std::time::Instant::now();
    let outcome = start_services(&f.compose, Some(&project)).await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        outcome,
        Outcome::failed(
            "compose-failed",
            "docker compose timed out after 5 minutes."
        )
    );
    // The fake writes "done" if it is left to finish its sleep.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!calls(&f.log).contains("done"), "the child was killed");
}

// --- Settings ------------------------------------------------------------

#[test]
fn settings_read_the_rc3_file() {
    let dir = temp_dir("settings");
    let settings = Settings::new(&dir);
    assert_eq!(settings.project_folder(), None, "no file");

    std::fs::write(
        dir.join("settings.json"),
        r#"{ "projectFolder": "D:\\Nexus AI\\repo" }"#,
    )
    .unwrap();
    assert_eq!(
        settings.project_folder(),
        Some(PathBuf::from("D:\\Nexus AI\\repo"))
    );

    for broken in [
        "{",
        "[]",
        "null",
        r#"{"projectFolder": ""}"#,
        r#"{"projectFolder": 7}"#,
        r#"{"projectFolder": null}"#,
    ] {
        std::fs::write(dir.join("settings.json"), broken).unwrap();
        assert_eq!(settings.project_folder(), None, "{broken}");
    }
}

#[test]
fn settings_write_the_rc3_shape() {
    let dir = temp_dir("settings-write").join("nested");
    let settings = Settings::new(&dir);
    settings
        .set_project_folder(Path::new("C:\\Users\\me\\Nexus AI"))
        .unwrap();
    let text = std::fs::read_to_string(dir.join("settings.json")).unwrap();
    assert_eq!(
        text,
        "{\n  \"projectFolder\": \"C:\\\\Users\\\\me\\\\Nexus AI\"\n}"
    );
    assert_eq!(
        settings.project_folder(),
        Some(PathBuf::from("C:\\Users\\me\\Nexus AI"))
    );
}

// --- Health --------------------------------------------------------------

// A one-route HTTP server that answers every request with `status` and
// counts the requests it saw.
async fn gateway(
    status: u16,
    delay: Duration,
) -> (SocketAddr, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                assert!(String::from_utf8_lossy(&buf).starts_with("GET /api HTTP/1.1\r\n"));
                tokio::time::sleep(delay).await;
                let body = "{\"ok\":true}";
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (addr, hits)
}

#[tokio::test]
async fn health_reports_the_gateway() {
    let (addr, hits) = gateway(200, Duration::ZERO).await;
    let health = Health::new(addr, Duration::from_secs(3), Duration::from_secs(5));
    let status = health.status().await;
    assert!(status.reachable);
    assert_eq!(status.detail, "Gateway is running.");
    // Cached for five seconds.
    let _ = health.status().await;
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Invalidated after a successful service change.
    health.invalidate();
    let _ = health.status().await;
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn health_reports_a_bad_status() {
    let (addr, _) = gateway(503, Duration::ZERO).await;
    let health = Health::new(addr, Duration::from_secs(3), Duration::from_secs(5));
    let status = health.status().await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "The gateway answered with HTTP 503.");
}

#[tokio::test]
async fn health_times_out() {
    let (addr, _) = gateway(200, Duration::from_secs(5)).await;
    let health = Health::new(addr, Duration::from_millis(300), Duration::from_secs(5));
    let status = health.status().await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "The gateway did not respond in time.");
}

#[tokio::test]
async fn health_reports_a_refused_connection() {
    let port = {
        let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        l.local_addr().unwrap().port()
    };
    let health = Health::new(
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        Duration::from_secs(3),
        Duration::from_secs(5),
    );
    let status = health.status().await;
    assert!(!status.reachable);
    assert_eq!(
        status.detail,
        "The gateway is not reachable (ECONNREFUSED)."
    );
}

#[test]
fn health_defaults_match_rc3() {
    let health = Health::gateway();
    assert_eq!(health.addr(), SocketAddr::from((Ipv4Addr::LOCALHOST, 8005)));
    assert_eq!(health.timeout(), Duration::from_secs(3));
    assert_eq!(health.ttl(), Duration::from_secs(5));
}
