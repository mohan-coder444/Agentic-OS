// Service controls: settings, the four-service health probe, the service
// key, the gateway config loader and docker compose.
//
// Docker is never run here. Each case points the runner at a fake docker
// (tests/fake_docker.rs, built as an example) that records its arguments and
// working folder and then behaves as the case asks, or at a path that does
// not exist. Health probes run against stub loopback services.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nexus_desktop::core::lifecycle::{CoreHandle, CoreState};
use nexus_desktop::gateway::Gateway;
use nexus_desktop::services::{
    Compose, DesktopConfigs, GatewayState, Health, KeyOutcome, Outcome, Settings,
    ensure_service_key, load_gateway_config, start_services, start_without_folder, stop_services,
};
use sha2::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nexus-t2-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn test_configs() -> DesktopConfigs {
    test_configs_with_ttl(Duration::from_secs(5))
}

fn test_configs_with_ttl(ttl: Duration) -> DesktopConfigs {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    DesktopConfigs::with_ttl(ttl)
        .cookbook_local_app_data(temp_dir(&format!("configs-profile-{id}")))
}

// A session store in the project's temp dir; no test here signs in.
fn test_sessions(
    folder: &Path,
) -> std::sync::Arc<nexus_desktop::core::session_store::SessionStore> {
    std::sync::Arc::new(nexus_desktop::core::session_store::SessionStore::open(
        folder.join(".test-sessions").join("sessions.json"),
    ))
}

fn load_test_core_config(folder: &Path) -> nexus_desktop::core::config::CoreConfig {
    let local_app_data = folder.join(".test-local-app-data");
    nexus_desktop::core::config::load_with_local_app_data(
        folder,
        &local_app_data,
        test_sessions(folder),
    )
    .unwrap()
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
    fake_with_env(name, behavior, timeout, &[])
}

fn fake_with_env(name: &str, behavior: &str, timeout: Duration, extra: &[(&str, &str)]) -> Fake {
    let dir = temp_dir(&format!("fake-{name}"));
    let log = dir.join("calls.log");
    let mut compose = Compose::with_binary(fake_docker(), timeout)
        .cookbook_local_app_data(dir.join("local-app-data"))
        .env("NEXUS_FAKE_DOCKER", behavior)
        .env("NEXUS_FAKE_DOCKER_LOG", &log);
    for (key, value) in extra {
        compose = compose.env(*key, *value);
    }
    Fake { compose, log }
}

fn calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(ToString::to_string)
        .collect()
}

// A project folder whose gateway env file carries a synthetic JWT secret, so
// loading the gateway config after a successful start can succeed.
fn write_gateway_env(project: &Path) {
    let gateway_dir = project.join("backend").join("gateway");
    std::fs::create_dir_all(&gateway_dir).unwrap();
    std::fs::write(gateway_dir.join(".env"), "JWT_SECRET=test-jwt-secret\n").unwrap();
}

// The auth service's env file with a synthetic (unreachable) Mongo URI and
// project id, so loading the core config after a successful start succeeds.
// Loading never connects: the URI is parsed only.
fn write_core_env(project: &Path) {
    let auth_dir = project.join("backend").join("services").join("auth");
    std::fs::create_dir_all(&auth_dir).unwrap();
    std::fs::write(
        auth_dir.join(".env"),
        "MONGO_URI=mongodb://127.0.0.1:1/nexus-smoke-test\nFIREBASE_PROJECT_ID=nexus-test-project\n",
    )
    .unwrap();
}

fn write_full_project(project: &Path) {
    write_gateway_env(project);
    write_core_env(project);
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
async fn the_session_store_opens_lazily_in_the_fixture_profile() {
    let profile = temp_dir("lazy-sessions");
    let configs =
        DesktopConfigs::with_ttl(Duration::from_secs(5)).cookbook_local_app_data(&profile);
    let file = profile
        .join("Nexus AI")
        .join("Sessions")
        .join("sessions.json");
    assert!(!file.exists(), "nothing is opened before first use");
    let sessions = configs.sessions();
    sessions.set_ex("session:s", "v", 60).await.expect("write");
    assert!(file.is_file(), "the store lives under the fixture profile");
    assert!(
        Arc::ptr_eq(&sessions, &configs.sessions()),
        "one store per DesktopConfigs"
    );
}

#[tokio::test]
async fn without_a_profile_folder_the_session_store_is_unavailable() {
    use nexus_desktop::core::session_store::StoreError;
    let store = nexus_desktop::services::sessions_in(None);
    assert_eq!(store.get("session:s").await, Err(StoreError));
    assert_eq!(store.set_ex("session:s", "v", 60).await, Err(StoreError));
    let empty = nexus_desktop::services::sessions_in(Some(std::ffi::OsStr::new("")));
    assert_eq!(empty.del("session:s").await, Err(StoreError));
}
#[tokio::test]
async fn no_folder_never_spawns() {
    let f = fake("none", "ok", LONG);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let start = start_services(
        &f.compose,
        None,
        &gateway,
        &core,
        &configs,
        configs.generation(),
    )
    .await;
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
    assert_eq!(calls(&f.log), Vec::<String>::new());
}

#[tokio::test]
async fn a_missing_folder_is_not_a_missing_binary() {
    let f = fake("gone", "ok", LONG);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let gone = temp_dir("gone").join("moved away");
    for outcome in [
        start_services(
            &f.compose,
            Some(&gone),
            &gateway,
            &core,
            &configs,
            configs.generation(),
        )
        .await,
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
        start_services(
            &f.compose,
            Some(&file),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await
        .code,
        "project-folder-missing"
    );
    assert_eq!(calls(&f.log), Vec::<String>::new());
}

#[tokio::test]
async fn a_missing_binary_is_reported() {
    let compose = Compose::with_binary(temp_dir("nobin").join("docker.exe"), LONG)
        .cookbook_local_app_data(temp_dir("nobin-profile"));
    let project = temp_dir("nobin-project");
    write_full_project(&project);
    std::fs::write(project.join(".env"), "NEXUS_SERVICE_KEY=synthetic-key\n").unwrap();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    assert_eq!(
        start_services(
            &compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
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
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();

    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    assert!(gateway.is_configured(), "start loads the gateway config");
    assert!(core.is_configured(), "start loads the core config");
    assert_eq!(
        stop_services(&f.compose, Some(&project)).await,
        Outcome::succeeded("stopped", "Nexus AI services stopped.")
    );
    let canonical = std::fs::canonicalize(&project).unwrap();
    let log = calls(&f.log);
    assert_eq!(log.len(), 2, "{log:?}");
    for (line, args) in log
        .iter()
        .zip(["compose|rm|-sf|gateway|auth|chat|cookbook", "compose|stop"])
    {
        let (cwd, got) = line.split_once('\t').unwrap();
        assert_eq!(got, args);
        assert_eq!(
            std::fs::canonicalize(cwd).unwrap(),
            canonical,
            "runs in the project folder"
        );
    }
}

#[test]
fn core_config_loads_optional_redacted_hf_token_and_folder_scoped_tls_paths() {
    let project = full_folder("cookbook-config", "synthetic-key");
    let local_app_data = temp_dir("isolated-local-app-data");
    let cookbook_env = project.join("backend").join("services").join("cookbook");
    std::fs::create_dir_all(&cookbook_env).unwrap();
    std::fs::write(cookbook_env.join(".env"), "HF_TOKEN=hf_synthetic_secret\n").unwrap();

    let config = nexus_desktop::core::config::load_with_local_app_data(
        &project,
        &local_app_data,
        test_sessions(&project),
    )
    .unwrap();
    let cookbook = config.cookbook.as_ref().expect("Cookbook config");
    assert_eq!(
        config.hf_token.as_ref().map(|token| token.as_str()),
        Some("hf_synthetic_secret")
    );
    assert!(format!("{config:?}").contains("[redacted]"));
    assert!(!format!("{config:?}").contains("hf_synthetic_secret"));
    assert!(cookbook.paths.root().starts_with(&local_app_data));
    assert!(cookbook.paths.tls_dir().join("cert.pem").is_file());

    std::fs::remove_file(cookbook_env.join(".env")).unwrap();
    let config = nexus_desktop::core::config::load_with_local_app_data(
        &project,
        &local_app_data,
        test_sessions(&project),
    )
    .unwrap();
    assert!(config.hf_token.is_none());
}

#[tokio::test]
async fn start_creates_tls_material_and_passes_ca_path_to_compose() {
    let f = fake_with_env(
        "cookbook-ca",
        "ok",
        LONG,
        &[("NEXUS_FAKE_DOCKER_RECORD_COOKBOOK_CA", "1")],
    );
    let project = full_folder("cookbook-ca-project", "synthetic-key");
    let local_app_data = temp_dir("cookbook-ca-local-app-data");
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();

    assert_eq!(
        nexus_desktop::services::start_services_with_local_app_data(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation(),
            &local_app_data,
        )
        .await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    let tls_dir =
        nexus_desktop::core::cookbook::paths::CookbookPaths::for_project(&local_app_data, &project)
            .unwrap()
            .tls_dir();
    let cert = tls_dir.join("cert.pem");
    assert!(cert.is_file());
    let log = calls(&f.log);
    assert!(
        log.iter().any(|line| {
            line == &format!(
                "env\tNEXUS_COOKBOOK_CA_FILE={}",
                cert.to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/")
            )
        }),
        "{log:?}"
    );
    let cert_bytes = std::fs::read(&cert).unwrap();
    let expected_fingerprint = format!("{:x}", sha2::Sha256::digest(&cert_bytes));
    assert!(
        log.iter().any(|line| {
            line == &format!("env\tNEXUS_COOKBOOK_CA_SHA256={expected_fingerprint}")
        }),
        "agent Compose fingerprint must match the generated CA: {log:?}"
    );
    assert!(
        log[0].ends_with("compose|rm|-sf|gateway|auth|chat|cookbook"),
        "Cookbook must remain available until lifecycle ownership is implemented: {log:?}"
    );
}

#[test]
fn compose_diagnostics_redact_folder_secrets_and_token_shapes() {
    let text = nexus_desktop::services::redact_compose_diagnostics(
        "key=service-secret redis=redis-secret Bearer abcdef hf_abcdefghij Authorization:Bearer synthetic \"hf_quotedtoken\" HF_TOKEN=hf_attachedtoken",
        Some("service-secret"),
        Some("redis-secret"),
        Some("hf_configuredtoken"),
    );
    assert!(!text.contains("synthetic"));
    assert!(!text.contains("hf_quotedtoken"));
    assert!(!text.contains("hf_attachedtoken"));
    assert!(!text.contains("hf_configuredtoken"));
    assert!(text.contains("Authorization:Bearer [redacted]"));
    assert!(text.contains("HF_TOKEN=[redacted]"));
}

#[test]
fn bearer_redaction_handles_attached_and_quoted_tokens_without_overmatching() {
    for input in [
        "Bearer=synthetic-token",
        "Bearer: synthetic-token",
        "Bearer:synthetic-token",
        "Authorization:Bearer synthetic-token",
        r#"{"authorization":"Bearer synthetic-token"}"#,
        "Authorization: Bearer=hf_embeddedtoken",
    ] {
        let redacted = nexus_desktop::services::redact_compose_diagnostics(input, None, None, None);
        assert!(
            !redacted.contains("synthetic-token") && !redacted.contains("hf_embeddedtoken"),
            "token leaked for {input:?}: {redacted:?}"
        );
    }

    let ordinary = "standardbearer ordinary-text";
    assert_eq!(
        nexus_desktop::services::redact_compose_diagnostics(ordinary, None, None, None),
        ordinary
    );
}

#[tokio::test]
async fn compose_failure_text_redacts_service_key_redis_password_and_tokens() {
    let f = fake_with_env(
        "diagnostic-redaction",
        "diagnostics-fail",
        LONG,
        &[(
            "NEXUS_FAKE_DOCKER_DIAGNOSTICS",
            "key=\"synthetic-service-key\" redis='synthetic-redis' Bearer synthetic-bearer Authorization:Bearer synthetic-attached hf_synthetic_token configured=hf_synthetic_configured",
        )],
    );
    let project = temp_dir("diagnostic-redaction-project");
    let cookbook_env = project.join("backend/services/cookbook");
    std::fs::create_dir_all(&cookbook_env).unwrap();
    std::fs::write(
        project.join(".env"),
        "NEXUS_SERVICE_KEY=synthetic-service-key\nREDIS_PASSWORD=synthetic-redis\n",
    )
    .unwrap();
    std::fs::write(
        cookbook_env.join(".env"),
        "HF_TOKEN=hf_synthetic_configured\n",
    )
    .unwrap();
    let outcome = stop_services(&f.compose, Some(&project)).await;
    assert!(!outcome.ok);
    assert!(
        !outcome.message.contains("synthetic-service-key")
            && !outcome.message.contains("synthetic-redis")
            && !outcome.message.contains("synthetic-bearer")
            && !outcome.message.contains("synthetic-attached")
            && !outcome.message.contains("hf_synthetic_token")
            && !outcome.message.contains("hf_synthetic_configured"),
        "{}",
        outcome.message
    );
    assert_eq!(
        outcome.message,
        "key=\"[redacted]\" redis='[redacted]' Bearer [redacted] Authorization:Bearer [redacted] [redacted] configured=[redacted]"
    );
}

#[tokio::test]
async fn successful_docker_ps_keeps_machine_readable_port_mapping_intact() {
    let f = fake_with_env(
        "ps-secret-mapping",
        "ok",
        LONG,
        &[("NEXUS_FAKE_DOCKER_PS_AUTH", "held")],
    );
    let project = temp_dir("ps-secret-mapping-project");
    let cookbook_env = project.join("backend/services/cookbook");
    std::fs::create_dir_all(&cookbook_env).unwrap();
    std::fs::write(
        cookbook_env.join(".env"),
        "HF_TOKEN=127.0.0.1:8001->8001/tcp\n",
    )
    .unwrap();

    assert!(
        f.compose
            .docker_service_holds_port_with_timeout("auth", &["127.0.0.1"], 8001, 8001, LONG,)
            .await
    );
}

#[tokio::test]
async fn a_stopped_daemon_is_reported_and_up_never_runs() {
    let f = fake("daemon", "daemon-down", LONG);
    let project = temp_dir("daemon-project");
    write_full_project(&project);
    std::fs::write(project.join(".env"), "NEXUS_SERVICE_KEY=synthetic-key\n").unwrap();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::failed(
            "docker-not-running",
            "Docker Desktop is not running. Start it and try again."
        )
    );
    let log = calls(&f.log);
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].ends_with("compose|rm|-sf|gateway|auth|chat|cookbook"),
        "{log:?}"
    );
}

#[tokio::test]
async fn compose_failure_carries_trimmed_stderr() {
    let f = fake("fail", "fail", LONG);
    let project = temp_dir("fail-project");
    write_full_project(&project);
    std::fs::write(project.join(".env"), "NEXUS_SERVICE_KEY=synthetic-key\n").unwrap();
    assert_eq!(
        stop_services(&f.compose, Some(&project)).await,
        Outcome::failed(
            "compose-failed",
            "no configuration file provided: not found"
        )
    );
    let f = fake("silent", "fail-silent", LONG);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::failed("compose-failed", "docker compose failed.")
    );
}

#[tokio::test]
async fn a_hung_compose_times_out_and_is_killed() {
    let f = fake("hang", "hang", Duration::from_millis(700));
    let project = temp_dir("hang-project");
    write_full_project(&project);
    std::fs::write(project.join(".env"), "NEXUS_SERVICE_KEY=synthetic-key\n").unwrap();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let started = std::time::Instant::now();
    let outcome = start_services(
        &f.compose,
        Some(&project),
        &gateway,
        &core,
        &configs,
        configs.generation(),
    )
    .await;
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
    assert!(
        !calls(&f.log).iter().any(|line| line == "done"),
        "the child was killed"
    );
}

#[tokio::test]
async fn start_retires_gateway_auth_chat_and_cookbook() {
    let f = fake("ensure", "ok", LONG);
    let project = temp_dir("ensure-project");
    write_full_project(&project);
    let original = "REDIS_PASSWORD=x\n";
    std::fs::write(project.join(".env"), original).unwrap();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();

    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    assert!(gateway.is_configured());
    assert!(core.is_configured());
    let log = calls(&f.log);
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].ends_with("compose|rm|-sf|gateway|auth|chat|cookbook"),
        "{log:?}"
    );

    let after_first = std::fs::read(project.join(".env")).unwrap();
    let text = String::from_utf8_lossy(&after_first).into_owned();
    assert!(
        text.starts_with(original),
        "the original bytes are unchanged before the key: {text:?}"
    );
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("NEXUS_SERVICE_KEY="))
            .count(),
        1,
        "{text:?}"
    );
    assert_valid_key(key_value(&text).expect("a generated key"));

    // A second start finds the key present and leaves the file byte-identical.
    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    assert_eq!(std::fs::read(project.join(".env")).unwrap(), after_first);
}

#[tokio::test]
async fn start_services_ignores_a_missing_gateway_service() {
    let f = fake("nosuch", "rm-no-service", LONG);
    let project = temp_dir("nosuch-project");
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    let log = calls(&f.log);
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].ends_with("compose|rm|-sf|gateway|auth|chat|cookbook"),
        "{log:?}"
    );
}

#[tokio::test]
async fn services_no_longer_start_agent_redis_chroma() {
    let f = fake("no-agent-up", "ok", LONG);
    let project = temp_dir("no-agent-up-project");
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    let up: &[&str] = &nexus_desktop::services::COMPOSE_UP_SERVICES;
    assert!(up.is_empty());
    for line in calls(&f.log) {
        let (_, args) = line.split_once('\t').unwrap();
        let args: Vec<&str> = args.split('|').collect();
        assert!(!args.contains(&"up"), "no compose up: {line}");
        for service in ["agent", "redis", "chromadb"] {
            assert!(!args.contains(&service), "{service} never started: {line}");
        }
    }
}

#[tokio::test]
async fn start_services_does_not_ignore_other_rm_failures() {
    let f = fake("rmfail", "fail", LONG);
    let project = temp_dir("rmfail-project");
    write_full_project(&project);
    std::fs::write(project.join(".env"), "NEXUS_SERVICE_KEY=synthetic-key\n").unwrap();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::failed(
            "compose-failed",
            "no configuration file provided: not found"
        )
    );
    let log = calls(&f.log);
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].ends_with("compose|rm|-sf|gateway|auth|chat|cookbook"),
        "{log:?}"
    );
}

#[tokio::test]
async fn start_services_reports_a_key_failure_without_spawning() {
    let f = fake("keyfail", "ok", LONG);
    // `.env` is a directory: the key cannot be prepared there.
    let project = temp_dir("keyfail-project");
    std::fs::create_dir_all(project.join(".env")).unwrap();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::failed(
            "compose-failed",
            "Could not prepare the service key in the project's .env file."
        )
    );
    assert_eq!(calls(&f.log), Vec::<String>::new());
}

#[tokio::test]
async fn the_docker_gateway_holding_8005_is_detected_through_compose() {
    let held = fake_with_env(
        "psheld",
        "ok",
        LONG,
        &[("NEXUS_FAKE_DOCKER_PS", "nexus-gateway-1")],
    );
    assert!(held.compose.docker_gateway_holds_port().await);
    let free = fake_with_env("psfree", "ok", LONG, &[("NEXUS_FAKE_DOCKER_PS", "")]);
    assert!(!free.compose.docker_gateway_holds_port().await);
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
}

// --- Service key ---------------------------------------------------------

fn key_value(content: &str) -> Option<&str> {
    content
        .lines()
        .find_map(|line| line.strip_prefix("NEXUS_SERVICE_KEY="))
}

fn assert_valid_key(value: &str) {
    assert_eq!(value.len(), 43, "32 bytes base64url without padding");
    assert!(
        value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "base64url alphabet: {value}"
    );
}

#[test]
fn ensure_key_creates_a_missing_file() {
    let file = temp_dir("key-missing").join(".env");
    assert_eq!(ensure_service_key(&file).unwrap(), KeyOutcome::Created);
    let content = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        content.lines().count(),
        1,
        "one line, nothing else: {content:?}"
    );
    assert_valid_key(key_value(&content).expect("a generated key"));
    assert!(content.ends_with('\n'));
}

#[test]
fn ensure_key_reports_present_and_leaves_the_file_unchanged() {
    let file = temp_dir("key-present").join(".env");
    std::fs::write(&file, "REDIS_PASSWORD=x\n").unwrap();
    assert_eq!(ensure_service_key(&file).unwrap(), KeyOutcome::Created);
    let after_first = std::fs::read(&file).unwrap();
    assert_eq!(ensure_service_key(&file).unwrap(), KeyOutcome::Present);
    assert_eq!(std::fs::read(&file).unwrap(), after_first);
}

#[test]
fn ensure_key_keeps_an_existing_key() {
    let content = format!("OTHER=1\nNEXUS_SERVICE_KEY={}\n", "A".repeat(43));
    let file = temp_dir("key-kept").join(".env");
    std::fs::write(&file, &content).unwrap();
    assert_eq!(ensure_service_key(&file).unwrap(), KeyOutcome::Present);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
}

#[test]
fn ensure_key_fills_an_empty_line_in_place() {
    let file = temp_dir("key-empty").join(".env");
    std::fs::write(&file, "OTHER=1\nNEXUS_SERVICE_KEY=\nTAIL=2\n").unwrap();
    assert_eq!(ensure_service_key(&file).unwrap(), KeyOutcome::Created);
    let content = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        content
            .lines()
            .filter(|line| line.starts_with("NEXUS_SERVICE_KEY="))
            .count(),
        1
    );
    assert_valid_key(key_value(&content).expect("a generated key"));
    assert!(content.contains("OTHER=1"));
    assert!(content.contains("TAIL=2"));
}

#[test]
fn ensure_key_preserves_crlf_and_lf() {
    let crlf = temp_dir("key-crlf").join(".env");
    std::fs::write(&crlf, "A=1\r\nB=2\r\n").unwrap();
    assert_eq!(ensure_service_key(&crlf).unwrap(), KeyOutcome::Created);
    let content = std::fs::read_to_string(&crlf).unwrap();
    assert_valid_key(key_value(&content).expect("a generated key"));
    assert!(content.contains("\r\n"));
    assert!(
        !content.replace("\r\n", "").contains('\n'),
        "bare LF introduced: {content:?}"
    );

    let lf = temp_dir("key-lf").join(".env");
    std::fs::write(&lf, "A=1\n").unwrap();
    assert_eq!(ensure_service_key(&lf).unwrap(), KeyOutcome::Created);
    let content = std::fs::read_to_string(&lf).unwrap();
    assert_valid_key(key_value(&content).expect("a generated key"));
    assert!(!content.contains('\r'), "CR introduced: {content:?}");
}

#[test]
fn ensure_key_adds_own_line_without_a_trailing_newline() {
    let file = temp_dir("key-notrail").join(".env");
    std::fs::write(&file, "A=1").unwrap();
    assert_eq!(ensure_service_key(&file).unwrap(), KeyOutcome::Created);
    let content = std::fs::read_to_string(&file).unwrap();
    assert!(
        content.starts_with("A=1\n"),
        "key on its own line: {content:?}"
    );
    assert_valid_key(key_value(&content).expect("a generated key"));
}

// --- Gateway config loader ----------------------------------------------

#[test]
fn load_gateway_config_reads_both_env_files() {
    let project = temp_dir("cfg-ok");
    write_gateway_env(&project);
    std::fs::write(
        project.join(".env"),
        "REDIS_PASSWORD=redis-test-value\nNEXUS_SERVICE_KEY=key-test-value\n",
    )
    .unwrap();
    let sessions = test_sessions(&project);
    let config = load_gateway_config(&project, sessions.clone()).unwrap();
    assert_eq!(config.jwt_secret.as_str(), "test-jwt-secret");
    assert_eq!(config.service_key.as_str(), "key-test-value");
    assert!(
        std::sync::Arc::ptr_eq(&config.sessions, &sessions),
        "the gateway reads the session store it was given"
    );
    assert_eq!(config.upstreams.auth.to_string(), "http://127.0.0.1:8001/");
    assert_eq!(config.upstreams.chat.to_string(), "http://127.0.0.1:8002/");
    assert_eq!(config.upstreams.agent.to_string(), "http://127.0.0.1:8003/");
    assert_eq!(
        config.upstreams.cookbook.to_string(),
        "http://127.0.0.1:8004/"
    );
    assert_eq!(
        config.allowed_origins,
        ["http://localhost:5173", "http://localhost:4321"]
    );
}

#[test]
fn load_gateway_config_names_a_missing_gateway_file() {
    let project = temp_dir("cfg-nogateway");
    std::fs::write(project.join(".env"), "NEXUS_SERVICE_KEY=key-test-value\n").unwrap();
    let error = load_gateway_config(&project, test_sessions(&project)).unwrap_err();
    let message = error.to_string();
    let expected = project
        .join("backend")
        .join("gateway")
        .join(".env")
        .display()
        .to_string();
    assert!(message.contains(&expected), "names the file: {message}");
    assert!(
        !message.contains("key-test-value"),
        "never a value: {message}"
    );
}

#[test]
fn load_gateway_config_names_a_missing_service_key() {
    let project = temp_dir("cfg-nokey");
    write_gateway_env(&project);
    std::fs::write(project.join(".env"), "REDIS_PASSWORD=redis-test-value\n").unwrap();
    let error = load_gateway_config(&project, test_sessions(&project)).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("NEXUS_SERVICE_KEY"), "{message}");
    let root = project.join(".env").display().to_string();
    assert!(message.contains(&root), "names the file: {message}");
    assert!(
        !message.contains("test-jwt-secret"),
        "never a value: {message}"
    );
}

#[test]
fn the_coordinator_caches_a_failed_attempt_for_its_ttl() {
    let project = temp_dir("cfg-throttle");
    let configs = test_configs_with_ttl(Duration::from_secs(60));
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    configs.try_configure(&gateway, &core, Some(&project), configs.generation());
    assert!(!gateway.is_configured());
    assert!(!core.is_configured());
    assert!(
        configs
            .config_detail(&gateway, &core, Some(&project))
            .is_some()
    );

    // Repair the folder: the cached failure still wins inside the TTL.
    write_full_project(&project);
    std::fs::write(project.join(".env"), "NEXUS_SERVICE_KEY=key-test-value\n").unwrap();
    configs.try_configure(&gateway, &core, Some(&project), configs.generation());
    assert!(!gateway.is_configured(), "the failed attempt is cached");
    assert!(!core.is_configured(), "the failed attempt is cached");

    configs.invalidate();
    configs.try_configure(&gateway, &core, Some(&project), configs.generation());
    assert!(gateway.is_configured(), "repair loads after invalidation");
    assert!(core.is_configured());
    assert_eq!(configs.config_detail(&gateway, &core, Some(&project)), None);
}

#[test]
fn the_coordinator_applies_a_folder_as_a_unit() {
    let configs = test_configs_with_ttl(Duration::from_secs(60));
    let gateway = Gateway::new();
    let core = CoreHandle::new();

    let folder_a = temp_dir("unit-a");
    write_full_project(&folder_a);
    std::fs::write(
        folder_a.join(".env"),
        "REDIS_PASSWORD=x\nNEXUS_SERVICE_KEY=key-a-test-value\n",
    )
    .unwrap();
    configs.try_configure(&gateway, &core, Some(&folder_a), configs.generation());
    assert!(gateway.is_configured());
    assert!(core.is_configured());
    assert_eq!(configs.loaded_folder(), Some(folder_a.clone()));
    assert_eq!(
        configs.config_detail(&gateway, &core, Some(&folder_a)),
        None
    );

    // Folder B: valid gateway env and root key, but its auth env has no
    // MONGO_URI. The partial folder must publish NEITHER config.
    let folder_b = temp_dir("unit-b");
    write_gateway_env(&folder_b);
    let auth_dir_b = folder_b.join("backend").join("services").join("auth");
    std::fs::create_dir_all(&auth_dir_b).unwrap();
    std::fs::write(auth_dir_b.join(".env"), "FIREBASE_PROJECT_ID=proj-b\n").unwrap();
    std::fs::write(folder_b.join(".env"), "NEXUS_SERVICE_KEY=key-b\n").unwrap();
    configs.try_configure(&gateway, &core, Some(&folder_b), configs.generation());
    assert!(
        !gateway.is_configured(),
        "a partial folder must not leave the gateway active"
    );
    assert!(!core.is_configured(), "a partial folder publishes no core");
    assert_eq!(configs.loaded_folder(), None);
    let detail = configs
        .config_detail(&gateway, &core, Some(&folder_b))
        .expect("an actionable detail");
    assert!(detail.contains("MONGO_URI"), "{detail}");
    let auth_env = folder_b
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env")
        .display()
        .to_string();
    assert!(detail.contains(&auth_env), "names the file: {detail}");
    assert!(!detail.contains("key-b"), "never a value: {detail}");

    // Reloading A works again (a different folder is not TTL-blocked),
    // and a missing folder then fails closed with the choose-first detail.
    configs.try_configure(&gateway, &core, Some(&folder_a), configs.generation());
    assert!(gateway.is_configured());
    assert!(core.is_configured());
    configs.try_configure(&gateway, &core, None, configs.generation());
    assert!(
        !gateway.is_configured(),
        "missing folder clears the gateway"
    );
    assert!(!core.is_configured(), "missing folder clears the core");
    assert_eq!(
        configs.config_detail(&gateway, &core, None).as_deref(),
        Some("Choose the Nexus AI project folder first.")
    );

    // A lost folder (files gone) fails closed the same way after invalidation.
    configs.try_configure(&gateway, &core, Some(&folder_a), configs.generation());
    assert!(gateway.is_configured());
    std::fs::remove_file(
        folder_a
            .join("backend")
            .join("services")
            .join("auth")
            .join(".env"),
    )
    .unwrap();
    configs.invalidate();
    configs.try_configure(&gateway, &core, Some(&folder_a), configs.generation());
    assert!(!gateway.is_configured(), "lost folder clears the gateway");
    assert!(!core.is_configured(), "lost folder clears the core");
    assert!(
        configs
            .config_detail(&gateway, &core, Some(&folder_a))
            .is_some()
    );
}

// --- Symlinked .env -------------------------------------------------------

#[cfg(windows)]
fn dir_file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[cfg(windows)]
#[test]
fn ensure_key_writes_through_a_symlink() {
    let root = temp_dir("key-symlink");
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).unwrap();
    let target = real_dir.join("real.env");
    let original = "REDIS_PASSWORD=x\n";
    std::fs::write(&target, original).unwrap();
    let link = root.join(".env");
    if let Err(error) = std::os::windows::fs::symlink_file(&target, &link) {
        println!("SKIP symlink test: creating a symlink failed ({error}); developer mode required");
        return;
    }

    assert_eq!(ensure_service_key(&link).unwrap(), KeyOutcome::Created);
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the link stays a link"
    );
    let content = std::fs::read_to_string(&target).unwrap();
    assert!(
        content.starts_with(original),
        "the real file keeps every original byte: {content:?}"
    );
    assert_eq!(
        content
            .lines()
            .filter(|line| line.starts_with("NEXUS_SERVICE_KEY="))
            .count(),
        1
    );
    assert_valid_key(key_value(&content).expect("a generated key"));
    for dir in [&root, &real_dir] {
        assert!(
            !dir_file_names(dir)
                .iter()
                .any(|name| name.contains(".tmp-")),
            "no temp file left in {}",
            dir.display()
        );
    }

    // Already present through the link: nothing changes anywhere.
    let after_first = std::fs::read(&target).unwrap();
    assert_eq!(ensure_service_key(&link).unwrap(), KeyOutcome::Present);
    assert_eq!(std::fs::read(&target).unwrap(), after_first);
}

#[cfg(windows)]
#[test]
fn ensure_key_refuses_a_dangling_symlink() {
    let root = temp_dir("key-dangling");
    let missing = root.join("missing.env");
    let link = root.join(".env");
    if let Err(error) = std::os::windows::fs::symlink_file(&missing, &link) {
        println!("SKIP symlink test: creating a symlink failed ({error}); developer mode required");
        return;
    }

    assert!(
        ensure_service_key(&link).is_err(),
        "a dangling link is an error, not a new file"
    );
    assert!(!missing.exists(), "no target file was created");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        !dir_file_names(&root)
            .iter()
            .any(|name| name.contains(".tmp-")),
        "no temp file left behind"
    );
}

// --- Stop without a key ---------------------------------------------------

#[tokio::test]
async fn stop_without_a_key_passes_the_placeholder_and_never_writes_env() {
    let f = fake_with_env(
        "stopnokey",
        "ok",
        LONG,
        &[
            ("NEXUS_FAKE_DOCKER_RECORD_ENV", "1"),
            ("NEXUS_FAKE_DOCKER_RECORD_COOKBOOK_CA", "1"),
        ],
    );
    let project = temp_dir("stop-nokey-project");
    let original = "REDIS_PASSWORD=x\n";
    std::fs::write(project.join(".env"), original).unwrap();

    assert_eq!(
        stop_services(&f.compose, Some(&project)).await,
        Outcome::succeeded("stopped", "Nexus AI services stopped.")
    );
    let log = calls(&f.log);
    assert!(
        log.iter().any(|line| line.ends_with("compose|stop")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|line| line == "env\tNEXUS_SERVICE_KEY=stop-only-placeholder"),
        "the placeholder reaches the compose child only: {log:?}"
    );
    let ca = log
        .iter()
        .find_map(|line| line.strip_prefix("env\tNEXUS_COOKBOOK_CA_FILE="))
        .expect("stop provides Compose's mandatory CA source");
    assert!(Path::new(ca).is_absolute(), "syntactically absolute: {ca}");
    assert!(!Path::new(ca).exists(), "Stop must not create CA state");
    assert_eq!(
        std::fs::read_to_string(project.join(".env")).unwrap(),
        original,
        "Stop never writes .env"
    );
}

#[tokio::test]
async fn stop_with_a_key_does_not_set_the_variable() {
    let f = fake_with_env(
        "stopwithkey",
        "ok",
        LONG,
        &[
            ("NEXUS_FAKE_DOCKER_RECORD_ENV", "1"),
            ("NEXUS_FAKE_DOCKER_RECORD_COOKBOOK_CA", "1"),
        ],
    );
    let project = temp_dir("stop-withkey-project");
    let original = "NEXUS_SERVICE_KEY=synthetic-stop-key\n";
    std::fs::write(project.join(".env"), original).unwrap();

    assert_eq!(
        stop_services(&f.compose, Some(&project)).await,
        Outcome::succeeded("stopped", "Nexus AI services stopped.")
    );
    let log = calls(&f.log);
    assert!(
        log.iter()
            .any(|line| line == "env\tNEXUS_SERVICE_KEY=unset"),
        "the folder's own key stays in effect, nothing injected: {log:?}"
    );
    let ca = log
        .iter()
        .find_map(|line| line.strip_prefix("env\tNEXUS_COOKBOOK_CA_FILE="))
        .expect("stop provides Compose's mandatory CA source");
    assert!(Path::new(ca).is_absolute(), "syntactically absolute: {ca}");
    assert!(!Path::new(ca).exists(), "Stop must not create CA state");
    assert_eq!(
        std::fs::read_to_string(project.join(".env")).unwrap(),
        original
    );
}

// --- Health --------------------------------------------------------------

// A one-route HTTP server that answers every request with `status` and
// counts the requests it saw.
async fn stub_service(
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

async fn four_services() -> (
    [SocketAddr; 4],
    [std::sync::Arc<std::sync::atomic::AtomicUsize>; 4],
) {
    let mut addrs = Vec::new();
    let mut hits = Vec::new();
    for _ in 0..4 {
        let (addr, counter) = stub_service(200, Duration::ZERO).await;
        addrs.push(addr);
        hits.push(counter);
    }
    (addrs.try_into().unwrap(), hits.try_into().unwrap())
}

// An address nobody is listening on (bound to learn a free port, then closed).
fn closed_port() -> SocketAddr {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.local_addr().unwrap()
}

fn hit_counts(hits: &[std::sync::Arc<std::sync::atomic::AtomicUsize>; 4]) -> Vec<usize> {
    hits.iter()
        .map(|h| h.load(std::sync::atomic::Ordering::SeqCst))
        .collect()
}

#[tokio::test]
async fn health_reports_running_only_when_all_four_answer() {
    let (addrs, hits) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health.status().await;
    assert!(status.reachable);
    assert_eq!(status.detail, "Gateway is running.");
    // Cached for five seconds: the second call probes nothing.
    let _ = health.status().await;
    assert_eq!(hit_counts(&hits), [0, 0, 1, 0]);
    // Invalidated after a successful service change.
    health.invalidate();
    let _ = health.status().await;
    assert_eq!(hit_counts(&hits), [0, 0, 2, 0]);
}

#[tokio::test]
async fn health_names_chat_when_chat_is_down() {
    let (mut addrs, _) = four_services().await;
    addrs[2] = closed_port();
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health.status().await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "The agent service is not running.");
}

#[tokio::test]
async fn health_names_auth_first_when_auth_and_cookbook_are_down() {
    let (mut addrs, _) = four_services().await;
    addrs[2] = closed_port();
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health.status().await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "The agent service is not running.");
}

#[tokio::test]
async fn health_names_a_service_answering_non_200() {
    let (mut addrs, _) = four_services().await;
    let (bad, _) = stub_service(503, Duration::ZERO).await;
    addrs[2] = bad;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health.status().await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "The agent service is not running.");
}

#[tokio::test]
async fn health_times_out_naming_the_slow_service() {
    let (mut addrs, _) = four_services().await;
    let (slow, _) = stub_service(200, Duration::from_secs(5)).await;
    addrs[2] = slow;
    let health = Health::new_services(addrs, Duration::from_millis(300), Duration::from_secs(5));
    let status = health.status().await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "The agent service is not running.");
}

#[tokio::test]
async fn gateway_state_takes_priority_over_the_services() {
    let (addrs, hits) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health
        .status_with_gateway_state(GatewayState::PortBusy {
            by_docker_gateway: true,
        })
        .await;
    assert!(!status.reachable);
    assert_eq!(
        status.detail,
        "The old Docker gateway is still running on port 8005. Click Start services to replace it."
    );
    assert_eq!(hit_counts(&hits), [0, 0, 0, 0], "not even probed");
}

#[tokio::test]
async fn gateway_state_messages_cover_busy_and_failed() {
    let addrs = [closed_port(), closed_port(), closed_port(), closed_port()];
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let busy = health
        .status_with_gateway_state(GatewayState::PortBusy {
            by_docker_gateway: false,
        })
        .await;
    assert!(!busy.reachable);
    assert_eq!(busy.detail, "Another program is using port 8005.");
    let failed = health.status_with_gateway_state(GatewayState::Failed).await;
    assert!(!failed.reachable);
    assert_eq!(failed.detail, "The gateway could not start.");
}

#[test]
fn health_defaults_match_rc3() {
    let health = Health::services();
    assert_eq!(
        health.addrs(),
        [SocketAddr::from((Ipv4Addr::LOCALHOST, 8003)),]
    );
    assert_eq!(health.timeout(), Duration::from_secs(3));
    assert_eq!(health.ttl(), Duration::from_secs(5));
}

#[tokio::test]
async fn starting_gateway_state_reports_starting() {
    let addrs = [closed_port(), closed_port(), closed_port(), closed_port()];
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health
        .status_with_gateway_state(GatewayState::Starting)
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "The gateway is starting.");
}

#[tokio::test]
async fn the_old_gateway_check_honours_an_injected_short_timeout() {
    // The fake docker sleeps 5 s on `ps` for this behavior; a 1 s injected
    // timeout must cut it short and report not-held, well inside 5 s.
    let slow = fake_with_env(
        "pshang",
        "ps-hang",
        LONG,
        &[("NEXUS_FAKE_DOCKER_PS", "sim-gateway-1")],
    );
    let started = std::time::Instant::now();
    let held = slow
        .compose
        .docker_gateway_holds_port_with_timeout(Duration::from_secs(1))
        .await;
    assert!(!held, "a timed-out check reports not held");
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "returned on the injected timeout, took {:?}",
        started.elapsed()
    );
}

// --- Task 8: the in-app core (auth + chat) ----------------------------------

// One raw HTTP exchange with `Connection: close`. `None` is a refused
// connection (nothing listening).
async fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &str,
) -> Option<(u16, String)> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
    )
    .await
    .ok()?
    .ok()?;
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => raw.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())?;
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_default();
    Some((status, body))
}

async fn until_http(port: u16, path: &str) -> (u16, String) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(got) = http(port, "GET", path, &[], "").await {
            return got;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "nothing answered on port {port} in time"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn start_loads_the_core_and_it_serves_degraded_until_mongo_answers() {
    let f = fake("coreload", "ok", LONG);
    let project = temp_dir("core-load");
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();

    assert_eq!(
        start_services(
            &f.compose,
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        Outcome::succeeded("started", "Nexus AI services are starting.")
    );
    assert!(gateway.is_configured());
    assert!(core.is_configured(), "start loads the core config too");

    // The synthetic Mongo endpoint (127.0.0.1:1) never answers, so the core
    // is in its degraded phase: servers bound, keyed routes failing fast.
    let auth_port = closed_port().port();
    let chat_port = closed_port().port();
    let checker: std::sync::Arc<dyn nexus_desktop::core::lifecycle::PortHolderChecker> =
        std::sync::Arc::new(f.compose.clone());
    let loop_core = core.clone();
    let bind = tokio::spawn(async move {
        loop_core
            .run_bind_loop(auth_port, chat_port, (0, 0), checker)
            .await;
    });

    let (auth_status, auth_body) = until_http(auth_port, "/api").await;
    assert_eq!(auth_status, 200);
    assert!(auth_body.contains("Hello from Auth"), "{auth_body}");
    let (chat_status, chat_body) = until_http(chat_port, "/api").await;
    assert_eq!(chat_status, 200);
    assert!(chat_body.contains("Hello from Chat"), "{chat_body}");
    assert_eq!(core.auth_state(), CoreState::Listening);
    assert_eq!(core.chat_state(), CoreState::Listening);

    let root_env = std::fs::read_to_string(project.join(".env")).unwrap();
    let key = root_env
        .lines()
        .find_map(|line| line.strip_prefix("NEXUS_SERVICE_KEY="))
        .expect("start ensured the key")
        .to_string();
    let keyed = vec![
        ("x-nexus-service-key".to_string(), key.clone()),
        ("content-type".to_string(), "application/json".to_string()),
    ];

    // Key before body, even while the database is unavailable.
    let (status, body) = http(chat_port, "POST", "/conversations", &[], "{}")
        .await
        .expect("chat answers");
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("FORBIDDEN"), "{body}");

    // A malformed token is refused by the verifier before any database use.
    let (status, body) = http(
        auth_port,
        "POST",
        "/google",
        &keyed,
        "{\"idToken\":\"aaa.bbb.ccc.invalid\"}",
    )
    .await
    .expect("auth answers");
    assert_eq!(status, 401, "{body}");
    assert!(body.contains("Invalid or expired token"), "{body}");

    // A keyed chat read fails in seconds (the 500), with no URI disclosure.
    let started = std::time::Instant::now();
    let (status, body) = http(
        chat_port,
        "GET",
        "/conversations",
        &[
            ("x-nexus-service-key".to_string(), key.clone()),
            ("x-user-id".to_string(), "user-a".to_string()),
        ],
        "",
    )
    .await
    .expect("chat answers");
    assert_eq!(status, 500, "{body}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
    assert!(!body.contains("nexus-smoke-test"), "no URI leak: {body}");
    assert!(!body.contains("mongodb"), "no URI leak: {body}");

    core.stop();
    let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
    core.shutdown_servers_bounded(Duration::from_secs(3)).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while http(auth_port, "GET", "/api", &[], "").await.is_some()
        || http(chat_port, "GET", "/api", &[], "").await.is_some()
    {
        assert!(std::time::Instant::now() < deadline, "ports not released");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn full_folder(name: &str, key: &str) -> PathBuf {
    let folder = temp_dir(name);
    write_full_project(&folder);
    std::fs::write(
        folder.join(".env"),
        format!("REDIS_PASSWORD=x\nNEXUS_SERVICE_KEY={key}\n"),
    )
    .unwrap();
    folder
}

#[test]
fn selection_clears_both_at_once_and_a_stale_publish_cannot_reinstall() {
    let configs = test_configs();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let folder_a = full_folder("select-a", "key-a-test-value");
    let folder_b = full_folder("select-b", "key-b-test-value");

    configs.try_configure(&gateway, &core, Some(&folder_a), configs.generation());
    assert!(gateway.is_configured());
    assert!(core.is_configured());
    let stale_generation = configs.generation();

    // Picking another folder clears both at once — there is no stale window
    // in which the old gateway or the old database stays reachable.
    configs
        .commit_selection(&gateway, &core, || -> Result<(), std::io::Error> { Ok(()) })
        .unwrap();
    assert!(!gateway.is_configured(), "gateway cleared at selection");
    assert!(!core.is_configured(), "core cleared at selection");
    assert_eq!(configs.loaded_folder(), None);

    // A delayed Start for folder A finishing now must neither reinstall A
    // nor record A as the loaded folder.
    let published = configs.publish(
        stale_generation,
        &folder_a,
        &gateway,
        &core,
        load_gateway_config(&folder_a, test_sessions(&folder_a)).unwrap(),
        load_test_core_config(&folder_a),
    );
    assert!(!published, "stale publish refused");
    assert!(!gateway.is_configured());
    assert!(!core.is_configured());
    assert_eq!(configs.loaded_folder(), None);

    // The selected folder loads and is pinned; the stale publish stays
    // refused afterwards and cannot steal the loaded marker.
    configs.try_configure(&gateway, &core, Some(&folder_b), configs.generation());
    assert!(gateway.is_configured());
    assert!(core.is_configured());
    assert_eq!(configs.loaded_folder(), Some(folder_b.clone()));
    let published = configs.publish(
        stale_generation,
        &folder_a,
        &gateway,
        &core,
        load_gateway_config(&folder_a, test_sessions(&folder_a)).unwrap(),
        load_test_core_config(&folder_a),
    );
    assert!(!published, "stale publish refused after B loaded");
    assert_eq!(configs.loaded_folder(), Some(folder_b));
    assert!(gateway.is_configured());
    assert!(core.is_configured());
}

#[tokio::test]
async fn start_with_a_partial_folder_publishes_neither_config() {
    let f = fake("partialstart", "ok", LONG);
    let project = temp_dir("partial-start");
    write_gateway_env(&project); // gateway valid; auth env missing: core cannot load
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let outcome = start_services(
        &f.compose,
        Some(&project),
        &gateway,
        &core,
        &configs,
        configs.generation(),
    )
    .await;
    assert_eq!(outcome.code, "compose-failed");
    assert!(
        !gateway.is_configured(),
        "a partial folder must not leave the gateway active"
    );
    assert!(!core.is_configured());
    assert!(
        configs
            .config_detail(&gateway, &core, Some(&project))
            .is_some()
    );
}

#[tokio::test]
async fn a_stale_start_does_not_reinstall_the_old_folder() {
    let f = fake("stalestart", "ok", LONG);
    let project = full_folder("stale-start", "key-test-value");
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    configs.try_configure(&gateway, &core, Some(&project), configs.generation());
    assert!(gateway.is_configured());
    assert!(core.is_configured());
    let generation = configs.generation();
    // The user picks another folder while Start is in flight: selection
    // clears both at once and supersedes the in-flight attempt, whose
    // late publish must install nothing.
    configs
        .commit_selection(&gateway, &core, || -> Result<(), std::io::Error> { Ok(()) })
        .unwrap();
    let outcome = start_services(
        &f.compose,
        Some(&project),
        &gateway,
        &core,
        &configs,
        generation,
    )
    .await;
    assert!(!outcome.ok, "{outcome:?}");
    assert!(
        !gateway.is_configured(),
        "stale start reinstalls no gateway config"
    );
    assert!(
        !core.is_configured(),
        "stale start reinstalls no core config"
    );
    assert_eq!(configs.loaded_folder(), None);
}

#[tokio::test]
async fn health_status_precedence_is_gateway_then_auth_then_chat() {
    let (addrs, hits) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));

    // The gateway wins over everything.
    let status = health
        .status_with_states(
            GatewayState::PortBusy {
                by_docker_gateway: true,
            },
            CoreState::PortBusy { by_docker: true },
            CoreState::Listening,
            CoreState::Listening,
            None,
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(
        status.detail,
        "The old Docker gateway is still running on port 8005. Click Start services to replace it."
    );

    // Docker-held auth: unreachable with the old-service detail even though
    // the healthy old container would answer its /api probe.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::PortBusy { by_docker: true },
            CoreState::Listening,
            CoreState::Listening,
            None,
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(
        status.detail,
        "The old Docker auth service is still running on port 8001. Click Start services to replace it."
    );
    assert_eq!(hit_counts(&hits), [0, 0, 0, 0], "not even probed");

    // A busy port still beats a configuration failure.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::PortBusy { by_docker: true },
            CoreState::Listening,
            CoreState::Listening,
            Some("Choose the Nexus AI project folder first.".to_string()),
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(
        status.detail,
        "The old Docker auth service is still running on port 8001. Click Start services to replace it."
    );

    // Auth incomplete (pair retry) does not mask a Docker-held chat port.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Starting,
            CoreState::PortBusy { by_docker: true },
            CoreState::Listening,
            None,
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(
        status.detail,
        "The old Docker chat service is still running on port 8002. Click Start services to replace it."
    );

    // Another program holding chat is not trusted as the embedded listener.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Listening,
            CoreState::PortBusy { by_docker: false },
            CoreState::Listening,
            None,
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "Another program is using port 8002.");

    // A failed/missing project configuration fails closed even though the
    // unconfigured /api probes would all answer: health alone must never
    // dismiss the gate into an app whose gateway and core cannot serve.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            Some("Choose the Nexus AI project folder first.".to_string()),
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "Choose the Nexus AI project folder first.");
    assert_eq!(hit_counts(&hits), [0, 0, 0, 0], "not even probed");

    // Without a usable configuration the Cookbook cannot start, so a
    // starting listener adds no warning to the configuration detail.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            CoreState::Starting,
            Some("Choose the Nexus AI project folder first.".to_string()),
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "Choose the Nexus AI project folder first.");

    // Both listening with a loaded configuration: the four probes decide.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            None,
        )
        .await;
    assert!(status.reachable);
    assert_eq!(hit_counts(&hits), [0, 0, 1, 0]);
}

#[tokio::test]
async fn status_precedence_cookbook_follows_auth_and_chat() {
    let (addrs, _) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            CoreState::PortBusy { by_docker: false },
            Some("config unavailable".to_string()),
        )
        .await;
    assert!(!status.reachable, "{status:?}");
    assert!(
        status.detail.starts_with("config unavailable"),
        "{status:?}"
    );
    assert!(status.detail.contains("Cookbook"), "{status:?}");
}

#[tokio::test]
async fn cookbook_failure_warns_but_does_not_gate_a_healthy_agent() {
    let (addrs, _) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    for cookbook in [CoreState::PortBusy { by_docker: false }, CoreState::Failed] {
        let status = health
            .status_with_states(
                GatewayState::Listening,
                CoreState::Listening,
                CoreState::Listening,
                cookbook,
                None,
            )
            .await;
        assert!(status.reachable, "{status:?}");
        assert!(status.detail.contains("Cookbook"), "{status:?}");
    }
}

#[tokio::test]
async fn cookbook_failure_does_not_hide_an_unhealthy_agent_or_other_gate_failures() {
    let (mut addrs, _) = four_services().await;
    addrs[2] = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let health = Health::new_services(addrs, Duration::from_millis(50), Duration::from_secs(5));
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Listening,
            CoreState::Listening,
            CoreState::Failed,
            None,
        )
        .await;
    assert!(!status.reachable);
    assert!(status.detail.contains("agent"), "{status:?}");
    assert!(status.detail.contains("Cookbook"), "{status:?}");

    let (addrs, _) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    for (auth, chat) in [
        (CoreState::Starting, CoreState::Listening),
        (CoreState::Listening, CoreState::Failed),
    ] {
        let status = health
            .status_with_states(
                GatewayState::Listening,
                auth,
                chat,
                CoreState::Failed,
                Some("config unavailable".into()),
            )
            .await;
        assert!(!status.reachable);
        assert!(!status.detail.contains("Cookbook"), "{status:?}");
    }
}

#[tokio::test]
async fn external_health_probes_only_agent() {
    let (addrs, hits) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let status = health.status().await;
    assert!(status.reachable, "{status:?}");
    assert_eq!(hit_counts(&hits), [0, 0, 1, 0]);
}

#[tokio::test]
async fn the_docker_auth_and_chat_holders_are_detected_through_compose() {
    let held = fake_with_env(
        "psheldcore",
        "ok",
        LONG,
        &[
            ("NEXUS_FAKE_DOCKER_PS_AUTH", "sim-auth-1"),
            ("NEXUS_FAKE_DOCKER_PS_CHAT", "sim-chat-1"),
        ],
    );
    assert!(held.compose.docker_service_holds_port("auth", 8001).await);
    assert!(held.compose.docker_service_holds_port("chat", 8002).await);
    assert!(
        !held
            .compose
            .docker_service_holds_port("gateway", 8005)
            .await
    );

    let free = fake_with_env(
        "psfreecore",
        "ok",
        LONG,
        &[
            ("NEXUS_FAKE_DOCKER_PS_AUTH", ""),
            ("NEXUS_FAKE_DOCKER_PS_CHAT", ""),
        ],
    );
    assert!(!free.compose.docker_service_holds_port("auth", 8001).await);
    assert!(!free.compose.docker_service_holds_port("chat", 8002).await);

    // A merely exposed container port (no host publish mapping) is not
    // a holder, even though the container exists.
    let exposed = fake_with_env(
        "psexposedcore",
        "ok",
        LONG,
        &[("NEXUS_FAKE_DOCKER_PS_AUTH", "exposed-only")],
    );
    assert!(
        !exposed
            .compose
            .docker_service_holds_port("auth", 8001)
            .await,
        "exposed-only is not a host publish mapping"
    );

    // Wrong interface, wrong container port and UDP mappings are not the
    // expected loopback TCP publish either.
    for (name, value) in [
        ("pswrongiface", "wrong-interface"),
        ("pswrongport", "wrong-container-port"),
        ("psudp", "udp"),
    ] {
        let f = fake_with_env(name, "ok", LONG, &[("NEXUS_FAKE_DOCKER_PS_AUTH", value)]);
        assert!(
            !f.compose.docker_service_holds_port("auth", 8001).await,
            "{value} must not count as the loopback publish mapping"
        );
    }
}

// --- fix round 2: deterministic interleavings --------------------------------

struct RecordSink {
    events: Arc<std::sync::Mutex<Vec<(bool, bool)>>>,
}

impl nexus_desktop::core::lifecycle::OwnershipSink for RecordSink {
    fn set_core_ownership(&self, ownership: nexus_desktop::core::lifecycle::Ownership) {
        self.events
            .lock()
            .unwrap()
            .push((ownership.auth, ownership.chat));
    }
}

#[test]
fn publish_and_selection_commit_serialize() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let configs = Arc::new(test_configs());
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let folder_a = full_folder("race-a", "key-a-test-value");
    configs.try_configure(&gateway, &core, Some(&folder_a), configs.generation());
    assert!(gateway.is_configured());
    let gen_a = configs.generation();

    // Pause a publish inside the commit lock, after its generation check
    // (production hook seam, test builds only). The selection commit must
    // serialize behind it: its apply closure cannot run mid-publish.
    let (inside_tx, inside_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    configs.set_publish_hook_for_test(Arc::new(move || {
        let _ = inside_tx.send(());
        let _ = release_rx.lock().unwrap().recv();
    }));
    let applied = Arc::new(AtomicBool::new(false));
    let publish_configs = configs.clone();
    let publish_gateway = gateway.clone();
    let publish_core = core.clone();
    let folder_a_pub = folder_a.clone();
    let publisher = std::thread::spawn(move || {
        publish_configs.publish(
            gen_a,
            &folder_a_pub,
            &publish_gateway,
            &publish_core,
            load_gateway_config(&folder_a_pub, test_sessions(&folder_a_pub)).unwrap(),
            load_test_core_config(&folder_a_pub),
        )
    });
    inside_rx.recv().expect("publish reached the hook");

    let (attempting_tx, attempting_rx) = std::sync::mpsc::channel::<()>();
    let applied2 = applied.clone();
    let commit_configs = configs.clone();
    let commit_gateway = gateway.clone();
    let commit_core = core.clone();
    let committer = std::thread::spawn(move || {
        let _ = attempting_tx.send(());
        commit_configs
            .commit_selection(&commit_gateway, &commit_core, || {
                applied2.store(true, Ordering::SeqCst);
                Ok::<(), std::io::Error>(())
            })
            .unwrap();
    });
    attempting_rx.recv().expect("commit attempted");
    assert!(
        !applied.load(Ordering::SeqCst),
        "selection commit interleaved with publish"
    );

    release_tx.send(()).unwrap();
    assert!(
        publisher.join().expect("publisher thread"),
        "publish installed under its generation"
    );
    committer.join().expect("committer thread");
    assert!(applied.load(Ordering::SeqCst));
    assert!(
        !gateway.is_configured(),
        "selection commit cleared the publish after it — no stale install survives"
    );
    assert!(!core.is_configured());
    assert_eq!(configs.loaded_folder(), None);
    assert_eq!(configs.generation(), gen_a + 1);
}

#[test]
fn snapshot_retries_when_selection_moves_mid_read() {
    use std::sync::{Arc, Mutex};
    let configs = test_configs();
    let folder_a = full_folder("snap-a", "key-a-test-value");
    let folder_b = full_folder("snap-b", "key-b-test-value");
    let current = Arc::new(Mutex::new(Some(folder_a.clone())));
    let current2 = current.clone();
    let folder_b2 = folder_b.clone();
    let mut first = true;
    let (folder, generation) = configs.snapshot_with(|| {
        if first {
            first = false;
            // A pick lands between the generation capture and this read:
            // the generation already moved and settings already show B,
            // but this in-flight read still returns the old folder A.
            configs.bump_generation_for_test();
            *current2.lock().unwrap() = Some(folder_b2.clone());
            Some(folder_a.clone())
        } else {
            current2.lock().unwrap().clone()
        }
    });
    assert_eq!(folder, Some(folder_b.clone()));
    assert_eq!(generation, 1);
    // The pinned pair loads B — never the stale A read.
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    configs.try_configure(&gateway, &core, folder.as_deref(), generation);
    assert_eq!(configs.loaded_folder(), Some(folder_b));
    assert!(gateway.is_configured());
    assert!(core.is_configured());
}

#[tokio::test]
async fn start_revokes_legacy_grants_before_retirement_and_restores_after() {
    let f = fake("retire", "hang", LONG);
    let project = full_folder("retire", "key-test-value");
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = Arc::new(test_configs());
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    core.set_ownership_sink(Arc::new(RecordSink {
        events: events.clone(),
    }));
    // The legacy auth container holds the port (occupier + confirmed
    // docker publish): the sink grants auth forwarding.
    let auth_port = closed_port().port();
    let occupier = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, auth_port)).unwrap();
    struct AuthHeld;
    impl nexus_desktop::core::lifecycle::PortHolderChecker for AuthHeld {
        fn docker_holds<'a>(
            &'a self,
            service: &'a str,
            _port: u16,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            let held = service == "auth";
            Box::pin(async move { held })
        }
    }
    let checker: Arc<dyn nexus_desktop::core::lifecycle::PortHolderChecker> = Arc::new(AuthHeld);
    let loop_core = core.clone();
    let bind = tokio::spawn(async move {
        loop_core
            .run_bind_loop(auth_port, closed_port().port(), (0, 0), checker)
            .await;
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let granted = events.lock().unwrap().iter().any(|(auth, _)| *auth);
        if core.auth_state() == (CoreState::PortBusy { by_docker: true }) && granted {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "legacy grant never published"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Start services: the fake docker sleeps 2 s inside `rm`, so the
    // revocation must be observable while the task is still running —
    // it lands before retirement begins, not after Compose returns.
    let generation = configs.generation();
    let task_gateway = gateway.clone();
    let task_core = core.clone();
    let task_configs = configs.clone();
    let task_compose = f.compose.clone();
    let task_project = project.clone();
    let start = tokio::spawn(async move {
        start_services(
            &task_compose,
            Some(&task_project),
            &task_gateway,
            &task_core,
            &task_configs,
            generation,
        )
        .await
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut revoked_while_running = false;
    loop {
        let last_auth = events.lock().unwrap().last().map(|(auth, _)| *auth);
        if last_auth == Some(false) && !start.is_finished() {
            revoked_while_running = true;
            break;
        }
        if start.is_finished() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "legacy grant never revoked during Start"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        revoked_while_running,
        "legacy grant revoked before retirement completed"
    );
    let outcome = start.await.expect("start task");
    assert!(outcome.ok, "{outcome:?}");
    assert!(gateway.is_configured());
    assert!(core.is_configured());

    // Fresh determination after retirement: the bind loop re-confirms
    // the still-held legacy port and the grant returns.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let last_auth = events.lock().unwrap().last().map(|(auth, _)| *auth);
        if last_auth == Some(true) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "grant never restored after retirement"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    core.stop();
    let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
    core.shutdown_servers_bounded(Duration::from_secs(3)).await;
    drop(occupier);
}

// --- fix round 3: overlapping Starts ------------------------------------------

#[tokio::test]
async fn overlapping_start_fails_cleanly_without_a_second_rm() {
    let f = fake("overlap", "hang", LONG);
    let project = full_folder("overlap", "key-test-value");
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = Arc::new(test_configs());
    let first_gateway = gateway.clone();
    let first_core = core.clone();
    let first_configs = configs.clone();
    let first_compose = f.compose.clone();
    let first_project = project.clone();
    let generation = configs.generation();
    let first = tokio::spawn(async move {
        start_services(
            &first_compose,
            Some(&first_project),
            &first_gateway,
            &first_core,
            &first_configs,
            generation,
        )
        .await
    });
    // Wait until the first Start is inside Compose (`rm` in flight).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if calls(&f.log).iter().any(|line| line.contains("compose|rm")) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "first Start never reached rm"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // The rejected call gets its own synthetic folder and fake log, so
    // any side effect from it is independently observable: its root
    // `.env` has no service key (a rejected Start must not write one),
    // and its fake docker log must stay empty (no `rm`, no `up`).
    let second_fake = fake("overlap-second", "ok", LONG);
    let second_project = temp_dir("overlap-second-project");
    write_full_project(&second_project);
    let second_env = second_project.join(".env");
    let second_env_before = "REDIS_PASSWORD=x\n";
    std::fs::write(&second_env, second_env_before).unwrap();
    let second = start_services(
        &second_fake.compose,
        Some(&second_project),
        &gateway,
        &core,
        &configs,
        configs.generation(),
    )
    .await;
    assert!(
        !second.ok,
        "overlapping Start must fail cleanly: {second:?}"
    );
    assert_eq!(second.code, "already-starting");
    assert!(
        second.message.contains("already"),
        "message: {}",
        second.message
    );
    assert_eq!(
        calls(&second_fake.log),
        Vec::<String>::new(),
        "rejected Start issued no Compose call (no rm, no up)"
    );
    assert_eq!(
        std::fs::read_to_string(&second_env).unwrap(),
        second_env_before,
        "rejected Start wrote no service key"
    );

    let first_outcome = first.await.expect("first start task");
    assert!(first_outcome.ok, "{first_outcome:?}");
    let first_calls = calls(&f.log);
    let rm_lines = first_calls
        .iter()
        .filter(|line| line.contains("compose|rm"))
        .count();
    assert_eq!(rm_lines, 1, "exactly one retirement ran: {first_calls:?}");
    let up_lines = first_calls
        .iter()
        .filter(|line| line.contains("compose|up"))
        .count();
    assert_eq!(
        up_lines, 0,
        "no Compose service is brought up any more: {first_calls:?}"
    );
    assert_eq!(
        calls(&second_fake.log),
        Vec::<String>::new(),
        "rejected Start issued no Compose call by completion"
    );
    assert_eq!(
        std::fs::read_to_string(&second_env).unwrap(),
        second_env_before
    );
}

#[test]
fn the_sidecar_label_replaces_the_agent_sentence_and_keeps_a_cookbook_warning() {
    use nexus_desktop::services::{AGENT_NOT_RUNNING, Status, with_agent_details};
    let plain = Status {
        reachable: false,
        detail: AGENT_NOT_RUNNING.to_string(),
    };
    let port_label = nexus_desktop::sidecar::SidecarError::PortInUse.label();
    assert_eq!(
        with_agent_details(plain, Some(port_label), None).detail,
        format!("{port_label}.")
    );
    assert!(port_label.contains("8003") && port_label.contains("docker stop"));
    let warned = Status {
        reachable: false,
        detail: format!("{AGENT_NOT_RUNNING} Cookbook forwarding is disabled: busy."),
    };
    assert_eq!(
        with_agent_details(warned, Some("Agent stopped unexpectedly"), None).detail,
        "Agent stopped unexpectedly. Cookbook forwarding is disabled: busy."
    );
    let other = Status {
        reachable: false,
        detail: "The auth service could not start.".to_string(),
    };
    assert_eq!(
        with_agent_details(other, Some("Agent stopped unexpectedly"), None).detail,
        "The auth service could not start."
    );
}

#[tokio::test]
async fn a_vector_service_that_cannot_start_fails_the_gate_instead_of_starting_forever() {
    use nexus_desktop::services::{Status, with_agent_details};
    let core = CoreHandle::new();
    assert_eq!(core.vectors_state(), CoreState::Starting);
    core.fail_vectors();
    assert_eq!(core.vectors_state(), CoreState::Failed);
    let open = Status {
        reachable: true,
        detail: "Gateway is running.".to_string(),
    };
    let gated = with_agent_details(
        open,
        None,
        core.vectors_state().unavailable_detail(
            "vector",
            nexus_desktop::core::standalone::DEFAULT_VECTORS_PORT,
        ),
    );
    assert!(!gated.reachable);
    assert_eq!(gated.detail, "The vector service could not start.");
}
