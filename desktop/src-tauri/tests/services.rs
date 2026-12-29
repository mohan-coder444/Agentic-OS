// Service controls: settings, the four-service health probe, the service
// key, the gateway config loader and Start.
//
// Every case works in its own temporary folders. Health probes run against
// stub loopback services.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nexus_desktop::core::lifecycle::{CoreHandle, CoreState};
use nexus_desktop::gateway::Gateway;
use nexus_desktop::services::{
    DesktopConfigs, GatewayState, Health, KeyOutcome, Outcome, Settings, ensure_service_key,
    load_gateway_config, start_services, start_without_folder,
};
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

fn write_agent_env(project: &Path) {
    let agent_dir = agent_env(project);
    std::fs::create_dir_all(agent_dir.parent().unwrap()).unwrap();
    std::fs::write(agent_dir, "").unwrap();
}

fn agent_env(project: &Path) -> PathBuf {
    project
        .join("backend")
        .join("services")
        .join("agent")
        .join(".env")
}

fn write_full_project(project: &Path) {
    write_gateway_env(project);
    write_core_env(project);
    write_agent_env(project);
}

#[test]
fn start_without_folder_asks_for_one() {
    let outcome = start_without_folder();
    assert_eq!(outcome.code, "no-project-folder");
    assert_eq!(outcome.message, "Choose the Nexus AI project folder first.");
    assert!(!outcome.ok);
}

// --- Start -----------------------------------------------------------------

struct Started {
    outcome: Outcome,
    gateway: Gateway,
    core: CoreHandle,
    configs: DesktopConfigs,
}

async fn start_once(folder: Option<&Path>) -> Started {
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let outcome = start_services(folder, &gateway, &core, &configs, configs.generation()).await;
    Started {
        outcome,
        gateway,
        core,
        configs,
    }
}

fn started() -> Outcome {
    Outcome::succeeded("started", "Nexus AI services are starting.")
}

fn stale_start() -> Outcome {
    Outcome::failed(
        "start-failed",
        "The project folder changed while services were starting. Start services again.",
    )
}

fn assert_nothing_published(run: &Started) {
    assert!(!run.gateway.is_configured());
    assert!(!run.core.is_configured());
    assert_eq!(run.configs.loaded_folder(), None);
}

// Every file under `root` with its bytes, to prove a refused Start wrote nothing.
fn snapshot_tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                files.insert(path, bytes);
            }
        }
    }
    files
}

async fn assert_invalid(project: &Path, message: &str) {
    let before = snapshot_tree(project);
    let run = start_once(Some(project)).await;
    assert_eq!(
        run.outcome,
        Outcome::failed("config-invalid", message),
        "{}",
        project.display()
    );
    assert_nothing_published(&run);
    assert_eq!(
        snapshot_tree(project),
        before,
        "a refused Start writes nothing"
    );
}

#[tokio::test]
async fn start_with_no_folder_asks_for_one() {
    let run = start_once(None).await;
    assert_eq!(
        run.outcome,
        Outcome::failed(
            "no-project-folder",
            "Choose the Nexus AI project folder first."
        )
    );
    assert_nothing_published(&run);
}

#[tokio::test]
async fn a_missing_folder_or_a_file_is_reported() {
    let gone = temp_dir("gone").join("moved away");
    let file = temp_dir("file").join("notes.txt");
    std::fs::write(&file, "not a folder\n").unwrap();
    for path in [gone, file] {
        let run = start_once(Some(&path)).await;
        assert_eq!(
            run.outcome,
            Outcome::failed(
                "project-folder-missing",
                "The project folder no longer exists. Choose it again."
            )
        );
        assert_nothing_published(&run);
    }
}

#[tokio::test]
async fn unrelated_folder_gets_an_error_and_no_env_write() {
    let empty = temp_dir("unrelated-empty");
    assert_invalid(&empty, "could not read backend/gateway/.env").await;
    assert!(!empty.join(".env").exists());

    let other = temp_dir("unrelated-project");
    std::fs::write(other.join(".env"), "SOMEONE_ELSES=1\n").unwrap();
    std::fs::write(other.join("README.md"), "another project\n").unwrap();
    assert_invalid(&other, "could not read backend/gateway/.env").await;
}

#[tokio::test]
async fn missing_settings_are_named_without_values() {
    let value = "synthetic-private-value";
    for (name, file, content, message) in [
        (
            "nojwt",
            "backend/gateway/.env",
            format!("OTHER={value}\n"),
            "JWT_SECRET is missing or empty in backend/gateway/.env",
        ),
        (
            "nomongo",
            "backend/services/auth/.env",
            format!("FIREBASE_PROJECT_ID={value}\nMONGO_URI=\n"),
            "MONGO_URI is missing or empty in backend/services/auth/.env",
        ),
        (
            "noproject",
            "backend/services/auth/.env",
            format!("MONGO_URI=mongodb://127.0.0.1:1/{value}\n"),
            "FIREBASE_PROJECT_ID is missing. Set it in backend/services/auth/.env or provide \
             backend/services/auth/serviceAccountKey.json with a project_id.",
        ),
    ] {
        let project = temp_dir(name);
        write_full_project(&project);
        std::fs::write(project.join(file), content).unwrap();
        assert_invalid(&project, message).await;
        assert!(!message.contains(value));
        assert!(!project.join(".env").exists(), "{name}: no key created");
    }
}

#[tokio::test]
async fn an_unreadable_settings_file_is_named_without_its_content() {
    for (name, file) in [
        ("badgateway", "backend/gateway/.env"),
        ("badauth", "backend/services/auth/.env"),
        ("badagent", "backend/services/agent/.env"),
        ("badroot", ".env"),
        ("badcookbook", "backend/services/cookbook/.env"),
    ] {
        let project = temp_dir(name);
        write_full_project(&project);
        let path = project.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert_invalid(&project, &format!("could not read {file}")).await;
    }
}

#[tokio::test]
async fn missing_agent_env_blocks_before_key_creation() {
    let project = temp_dir("no-agent-env");
    write_full_project(&project);
    std::fs::remove_file(agent_env(&project)).unwrap();
    std::fs::write(project.join(".env"), "REDIS_PASSWORD=x\n").unwrap();
    assert_invalid(&project, "could not read backend/services/agent/.env").await;
}

#[tokio::test]
async fn the_service_account_file_can_supply_the_project_id() {
    let project = temp_dir("service-account");
    write_full_project(&project);
    let auth = project.join("backend").join("services").join("auth");
    std::fs::write(
        auth.join(".env"),
        "MONGO_URI=mongodb://127.0.0.1:1/nexus-smoke-test\n",
    )
    .unwrap();
    std::fs::write(
        auth.join("serviceAccountKey.json"),
        r#"{"project_id":"nexus-test-project"}"#,
    )
    .unwrap();
    assert_eq!(start_once(Some(&project)).await.outcome, started());
}

#[tokio::test]
async fn start_needs_no_compose_file() {
    let project = temp_dir("no compose").join("Nexus AI project");
    std::fs::create_dir_all(&project).unwrap();
    write_full_project(&project);
    let run = start_once(Some(&project)).await;
    assert_eq!(run.outcome, started());
    assert!(
        run.gateway.is_configured(),
        "start loads the gateway config"
    );
    assert!(run.core.is_configured(), "start loads the core config");
    assert_eq!(run.configs.loaded_folder(), Some(project.clone()));
    assert!(!project.join("docker-compose.yml").exists());
}

#[tokio::test]
async fn valid_folder_without_key_gets_one_and_publishes() {
    for (name, original) in [
        ("nokey-file", None),
        ("nokey-line", Some("REDIS_PASSWORD=x\n")),
    ] {
        let project = temp_dir(name);
        write_full_project(&project);
        if let Some(original) = original {
            std::fs::write(project.join(".env"), original).unwrap();
        }
        let run = start_once(Some(&project)).await;
        assert_eq!(run.outcome, started(), "{name}");
        assert!(run.gateway.is_configured());
        assert!(run.core.is_configured());

        let after_first = std::fs::read(project.join(".env")).unwrap();
        let text = String::from_utf8_lossy(&after_first).into_owned();
        assert!(text.starts_with(original.unwrap_or_default()), "{name}");
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("NEXUS_SERVICE_KEY="))
                .count(),
            1,
            "{name}"
        );
        assert_valid_key(key_value(&text).expect("a generated key"));

        // A second start finds the key present and leaves the file alone.
        let second = start_services(
            Some(&project),
            &run.gateway,
            &run.core,
            &run.configs,
            run.configs.generation(),
        )
        .await;
        assert_eq!(second, started(), "{name}");
        assert_eq!(std::fs::read(project.join(".env")).unwrap(), after_first);
    }
}

#[tokio::test]
async fn existing_key_is_left_byte_identical() {
    let project = temp_dir("existing-key");
    write_full_project(&project);
    let original = "# mine\r\nNEXUS_SERVICE_KEY=synthetic-existing-key\r\nREDIS_PASSWORD=x";
    std::fs::write(project.join(".env"), original).unwrap();
    assert_eq!(start_once(Some(&project)).await.outcome, started());
    assert_eq!(
        std::fs::read_to_string(project.join(".env")).unwrap(),
        original
    );
}

#[tokio::test]
async fn a_key_that_cannot_be_written_fails_the_start() {
    let project = temp_dir("readonly-env");
    write_full_project(&project);
    let env = project.join(".env");
    std::fs::write(&env, "REDIS_PASSWORD=x\n").unwrap();
    let writable = std::fs::metadata(&env).unwrap().permissions();
    let mut readonly = writable.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&env, readonly).unwrap();
    let run = start_once(Some(&project)).await;
    std::fs::set_permissions(&env, writable).unwrap();
    assert_eq!(
        run.outcome,
        Outcome::failed(
            "start-failed",
            "Could not prepare the service key in the project's .env file."
        )
    );
    assert_nothing_published(&run);
    assert_eq!(std::fs::read_to_string(&env).unwrap(), "REDIS_PASSWORD=x\n");
}

#[tokio::test]
async fn second_concurrent_start_is_refused() {
    let project = temp_dir("concurrent");
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let slot = core.try_begin_retirement().expect("the Start slot is free");
    let outcome = start_services(
        Some(&project),
        &gateway,
        &core,
        &configs,
        configs.generation(),
    )
    .await;
    assert_eq!(
        outcome,
        Outcome::failed("already-starting", "Services are already starting.")
    );
    assert!(
        !project.join(".env").exists(),
        "rejected Start writes no key"
    );
    assert!(!gateway.is_configured());
    assert!(!core.is_configured());

    drop(slot);
    assert_eq!(
        start_services(
            Some(&project),
            &gateway,
            &core,
            &configs,
            configs.generation()
        )
        .await,
        started()
    );
}

// Validation and key creation hold the selection commit lock, so a Start
// cannot write into a folder while another one is being selected.
#[test]
fn key_creation_waits_for_a_selection_commit_and_then_writes_nothing() {
    let project = temp_dir("serialized-start");
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let generation = configs.generation();
    let env = project.join(".env");
    std::thread::scope(|scope| {
        let mut starter = None;
        configs
            .commit_selection(&gateway, &core, || {
                starter = Some(scope.spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(start_services(
                            Some(&project),
                            &gateway,
                            &core,
                            &configs,
                            generation,
                        ))
                }));
                std::thread::sleep(Duration::from_millis(500));
                assert!(!env.exists(), "key written during a selection commit");
                Ok::<(), std::io::Error>(())
            })
            .unwrap();
        let outcome = starter.unwrap().join().expect("start thread");
        assert_eq!(outcome, stale_start());
    });
    assert!(!env.exists(), "a superseded Start writes no key");
    assert!(!gateway.is_configured());
    assert!(!core.is_configured());
}

#[test]
fn loading_a_folder_never_creates_a_key() {
    let project = temp_dir("load-only");
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    configs.try_configure(&gateway, &core, Some(&project), configs.generation());
    assert!(!project.join(".env").exists());
    assert!(!gateway.is_configured());
    assert!(!core.is_configured());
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
        .status_with_gateway_state(GatewayState::PortBusy)
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "Another program is using port 8005.");
    assert_eq!(hit_counts(&hits), [0, 0, 0, 0], "not even probed");
}

#[tokio::test]
async fn gateway_state_messages_cover_busy_and_failed() {
    let addrs = [closed_port(), closed_port(), closed_port(), closed_port()];
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let busy = health
        .status_with_gateway_state(GatewayState::PortBusy)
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
    let project = temp_dir("core-load");
    write_full_project(&project);
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();

    assert_eq!(
        start_services(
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
    let loop_core = core.clone();
    let bind = tokio::spawn(async move {
        loop_core.run_bind_loop(auth_port, chat_port, (0, 0)).await;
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
    let project = temp_dir("partial-start");
    write_gateway_env(&project); // gateway valid; auth env missing: core cannot load
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let configs = test_configs();
    let outcome = start_services(
        Some(&project),
        &gateway,
        &core,
        &configs,
        configs.generation(),
    )
    .await;
    assert_eq!(
        outcome,
        Outcome::failed(
            "config-invalid",
            "could not read backend/services/auth/.env"
        )
    );
    assert!(!project.join(".env").exists(), "no key in a partial folder");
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
    let outcome = start_services(Some(&project), &gateway, &core, &configs, generation).await;
    assert_eq!(outcome, stale_start(), "{outcome:?}");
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
            GatewayState::PortBusy,
            CoreState::PortBusy,
            CoreState::Listening,
            CoreState::Listening.into(),
            None,
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "Another program is using port 8005.");

    // Another program holding auth: unreachable even though it would
    // answer the /api probe.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::PortBusy,
            CoreState::Listening,
            CoreState::Listening.into(),
            None,
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "Another program is using port 8001.");
    assert_eq!(hit_counts(&hits), [0, 0, 0, 0], "not even probed");

    // A busy port still beats a configuration failure.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::PortBusy,
            CoreState::Listening,
            CoreState::Listening.into(),
            Some("Choose the Nexus AI project folder first.".to_string()),
        )
        .await;
    assert!(!status.reachable);
    assert_eq!(status.detail, "Another program is using port 8001.");

    // Auth incomplete (pair retry) does not mask a busy chat port.
    let status = health
        .status_with_states(
            GatewayState::Listening,
            CoreState::Starting,
            CoreState::PortBusy,
            CoreState::Listening.into(),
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
            CoreState::Listening.into(),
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
            CoreState::Starting.into(),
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
            CoreState::Listening.into(),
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
            CoreState::PortBusy.into(),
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
    for cookbook in [CoreState::PortBusy, CoreState::Failed] {
        let status = health
            .status_with_states(
                GatewayState::Listening,
                CoreState::Listening,
                CoreState::Listening,
                cookbook.into(),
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
            CoreState::Failed.into(),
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
                CoreState::Failed.into(),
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

// --- fix round 2: deterministic interleavings --------------------------------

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

// ---- keyed traffic reaches only listeners this app owns --------------------

use nexus_desktop::services::{
    AGENT_NOT_RUNNING, Status, agent_owned, change_selection, guard_agent, require_owned_agent,
    shutdown_for_exit, start_agent, stop_agent,
};
use nexus_desktop::sidecar::{
    AgentEnv, LaunchSpec, Sidecar, SidecarError, SidecarPaths, StartOptions,
};

fn free_port() -> u16 {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn answers(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        Duration::from_millis(300),
    )
    .is_ok()
}

async fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct FakeAgent {
    spec: LaunchSpec,
    // Listened on by the child for as long as it lives.
    beacon: u16,
}

fn fake_agent(folder: &Path, cookbook: Option<u16>, pairs: &[(&str, String)]) -> FakeAgent {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    let node = target
        .join("debug")
        .join("examples")
        .join(format!("fake_node{}", std::env::consts::EXE_SUFFIX));
    assert!(node.is_file(), "missing {}", node.display());
    let agent_dir = temp_dir(&format!("agent-{}", free_port()));
    std::fs::write(agent_dir.join("index.js"), "// not run\n").unwrap();
    let port = free_port();
    let beacon = free_port();
    let mut env = std::collections::BTreeMap::from([
        ("PORT".to_string(), port.to_string()),
        ("FAKE_NODE_BEACON_PORT".to_string(), beacon.to_string()),
        (
            "COOKBOOK_SERVICE_URL".to_string(),
            cookbook.map_or_else(String::new, |port| format!("http://127.0.0.1:{port}")),
        ),
    ]);
    for (key, value) in pairs {
        env.insert((*key).to_string(), value.clone());
    }
    let log = temp_dir(&format!("agent-log-{port}")).join("agent.log");
    FakeAgent {
        spec: LaunchSpec {
            folder: folder.to_path_buf(),
            paths: SidecarPaths { node, agent_dir },
            env: AgentEnv::from_map(env),
            log,
            options: StartOptions {
                port,
                health_timeout: Duration::from_secs(30),
            },
        },
        beacon,
    }
}

// A selected folder's core configuration that never reaches a database.
fn offline_core_config(folder: &Path, cookbook: bool) -> nexus_desktop::core::config::CoreConfig {
    let mut config = load_test_core_config(folder);
    config.mongo_uri = nexus_desktop::gateway::Secret::new("not-a-mongo-uri");
    if !cookbook {
        config.cookbook = None;
    }
    config
}

struct CorePorts {
    auth: u16,
    chat: u16,
    cookbook: (u16, u16),
    vectors: u16,
}

impl CorePorts {
    fn free() -> Self {
        Self {
            auth: free_port(),
            chat: free_port(),
            cookbook: (free_port(), free_port()),
            vectors: free_port(),
        }
    }
}

fn serve_core(core: &CoreHandle, ports: &CorePorts) -> tokio::task::JoinHandle<()> {
    let store = nexus_desktop::core::vectors::VectorStore::open(
        &temp_dir(&format!("vectors-{}", ports.vectors)),
        nexus_desktop::core::vectors::routes::COLLECTION,
    )
    .unwrap();
    core.start_vectors(ports.vectors, Arc::new(store));
    let (core, auth, chat, cookbook) = (core.clone(), ports.auth, ports.chat, ports.cookbook);
    tokio::spawn(async move { core.run_bind_loop(auth, chat, cookbook).await })
}

async fn end_core(core: &CoreHandle, bind: tokio::task::JoinHandle<()>) {
    core.stop();
    core.shutdown_servers_bounded(Duration::from_secs(5)).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
}

// Defect: another program answering 8003 with 200 makes the gate report the
// agent as running.
#[test]
fn healthy_foreign_agent_is_not_ready() {
    let healthy = Status {
        reachable: true,
        detail: "Gateway is running.".into(),
    };
    let refused = require_owned_agent(healthy.clone(), false);
    assert!(!refused.reachable);
    assert_eq!(refused.detail, AGENT_NOT_RUNNING);
    assert_eq!(require_owned_agent(healthy.clone(), true), healthy);

    let warned = require_owned_agent(
        Status {
            reachable: true,
            detail: "Gateway is running. Cookbook forwarding is disabled: busy.".into(),
        },
        false,
    );
    assert_eq!(
        warned.detail,
        format!("{AGENT_NOT_RUNNING} Cookbook forwarding is disabled: busy.")
    );
    let other = Status {
        reachable: false,
        detail: "Another program is using port 8002.".into(),
    };
    assert_eq!(require_owned_agent(other.clone(), false), other);
}

// Defect: the agent is started while chat or the vector store is not ours, and
// sends its key and the user's data to the program holding that port.
#[tokio::test]
async fn held_chat_or_vector_port_means_no_launch() {
    use std::io::Read as _;

    for held_chat in [true, false] {
        let ports = CorePorts::free();
        let port = if held_chat { ports.chat } else { ports.vectors };
        let held = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        held.set_nonblocking(true).unwrap();
        let folder = full_folder(&format!("held-{held_chat}"), "synthetic-held-key");
        let core = CoreHandle::new();
        core.apply_config(offline_core_config(&folder, false));
        let bind = serve_core(&core, &ports);
        eventually("the held port is reported", || {
            let state = if held_chat {
                core.chat_state()
            } else {
                core.vectors_state()
            };
            state == CoreState::PortBusy
        })
        .await;

        let launched = std::sync::atomic::AtomicBool::new(false);
        let refused = start_agent(&core, Duration::from_secs(5), |_| {
            launched.store(true, std::sync::atomic::Ordering::SeqCst);
            async { Ok(()) }
        })
        .await
        .unwrap_err();
        assert!(!launched.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!refused.ok);
        assert_eq!(refused.code, "agent-dependency");
        let named = if held_chat { 8002 } else { 8007 };
        assert_eq!(
            refused.message,
            format!("Another program is using port {named}.")
        );
        while let Ok((mut stream, _)) = held.accept() {
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut bytes = Vec::new();
            let _ = stream.read_to_end(&mut bytes);
            assert!(bytes.is_empty(), "nothing reaches the other program");
        }
        drop(held);

        eventually("the port is bound after release", || {
            core.chat_state() == CoreState::Listening
                && core.vectors_state() == CoreState::Listening
        })
        .await;
        let started = start_agent(&core, Duration::from_secs(5), |cookbook| {
            assert!(!cookbook, "this selection has no Cookbook");
            launched.store(true, std::sync::atomic::Ordering::SeqCst);
            async { Ok(()) }
        })
        .await;
        assert_eq!(started, Ok(()));
        assert!(launched.load(std::sync::atomic::Ordering::SeqCst));
        end_core(&core, bind).await;
    }
}

// Defect: the old folder's agent is still running while the new folder is
// committed, or one started during the change survives it.
#[tokio::test(flavor = "multi_thread")]
async fn change_selection_stops_agent_before_apply() {
    let configs = test_configs();
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    let sidecar = Arc::new(Sidecar::new());
    let folder = full_folder("change-selection", "synthetic-change-key");
    configs.try_configure(&gateway, &core, Some(&folder), configs.generation());
    let first = fake_agent(&folder, None, &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), first.spec).await, Ok(()));
    assert!(agent_owned(&sidecar, &configs));

    let during = fake_agent(&folder, None, &[]);
    let (during_spec, during_beacon) = (during.spec, during.beacon);
    let generation = configs.generation();
    let result: Result<(), std::io::Error> =
        change_selection(&sidecar, &configs, &gateway, &core, || {
            assert_eq!(sidecar.live_folder(), None);
            assert!(!answers(first.beacon), "the old agent has exited");
            // A Start for the old folder that lands during the change.
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current()
                    .block_on(sidecar.launch(&sidecar.ticket(), during_spec))
            })
            .unwrap();
            Ok(())
        })
        .await;
    result.unwrap();
    assert_eq!(configs.generation(), generation + 1);
    assert_eq!(sidecar.live_folder(), None);
    assert!(
        !answers(during_beacon),
        "started during the change: stopped"
    );
    assert!(!agent_owned(&sidecar, &configs));

    // Without proof that the agent exited, the selection stays as it was.
    let stuck = fake_agent(&folder, None, &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), stuck.spec).await, Ok(()));
    sidecar.set_exit_unprovable_for_test(true);
    let mut applied = false;
    let result: Result<(), std::io::Error> =
        change_selection(&sidecar, &configs, &gateway, &core, || {
            applied = true;
            Ok(())
        })
        .await;
    assert!(result.is_err());
    assert!(!applied);
    assert_eq!(configs.generation(), generation + 1);
    sidecar.set_exit_unprovable_for_test(false);
    assert!(sidecar.stop(Duration::from_secs(5)).await);
}

// Defect: exit gives up the listeners the agent still calls, so its last
// requests reach whoever binds them next.
#[tokio::test]
async fn exit_stops_agent_before_releasing_listeners() {
    let ports = CorePorts::free();
    let folder = full_folder("exit-order", "synthetic-exit-key");
    let core = CoreHandle::new();
    core.apply_config(offline_core_config(&folder, false));
    let bind = serve_core(&core, &ports);
    eventually("chat listens", || core.chat_state() == CoreState::Listening).await;
    let sidecar = Arc::new(Sidecar::new());
    // It ignores the request to exit, so the stop takes its grace period.
    let agent = fake_agent(&folder, None, &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), agent.spec).await, Ok(()));

    let chat = ports.chat;
    let beacon = agent.beacon;
    let watch = std::thread::spawn(move || {
        while answers(chat) {
            std::thread::sleep(Duration::from_millis(20));
        }
        answers(beacon)
    });
    assert!(
        shutdown_for_exit(
            &sidecar,
            &core,
            Duration::from_secs(5),
            Duration::from_secs(5)
        )
        .await
    );
    assert!(
        !watch.join().unwrap(),
        "the agent had exited when chat first refused a connection"
    );
    let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
}

#[tokio::test]
async fn exit_keeps_listeners_while_the_agent_may_still_run() {
    let ports = CorePorts::free();
    let folder = full_folder("exit-stuck", "synthetic-exit-key");
    let core = CoreHandle::new();
    core.apply_config(offline_core_config(&folder, false));
    let bind = serve_core(&core, &ports);
    eventually("chat listens", || core.chat_state() == CoreState::Listening).await;
    let sidecar = Arc::new(Sidecar::new());
    let agent = fake_agent(&folder, None, &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), agent.spec).await, Ok(()));
    sidecar.set_exit_unprovable_for_test(true);
    assert!(
        !shutdown_for_exit(
            &sidecar,
            &core,
            Duration::from_secs(2),
            Duration::from_secs(2)
        )
        .await
    );
    assert!(answers(ports.chat));
    assert!(answers(ports.vectors));
    sidecar.set_exit_unprovable_for_test(false);
    assert!(sidecar.stop(Duration::from_secs(5)).await);
    end_core(&core, bind).await;
}

// Defect: a repeated Start or a failed publication frees the Cookbook ports
// while the agent that sends the key there is still alive.
#[tokio::test]
async fn republishing_ends_the_cookbook_agent_before_its_ports_are_free() {
    let ports = CorePorts::free();
    let folder = full_folder("republish", "synthetic-republish-key");
    let core = CoreHandle::new();
    let sidecar = Arc::new(Sidecar::new());
    guard_agent(&sidecar, &core);
    core.apply_config(offline_core_config(&folder, true));
    let bind = serve_core(&core, &ports);
    eventually("the Cookbook listens", || {
        core.cookbook_state() == CoreState::Listening
    })
    .await;

    // A repeated Start publishes the same folder again.
    let agent = fake_agent(&folder, Some(ports.cookbook.0), &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), agent.spec).await, Ok(()));
    core.apply_config(offline_core_config(&folder, true));
    eventually("the old agent is gone", || !answers(agent.beacon)).await;
    assert_eq!(sidecar.live_folder(), None);
    eventually("the Cookbook listens again", || {
        core.cookbook_state() == CoreState::Listening
    })
    .await;

    // A failed publication clears; another program then takes the port.
    let agent = fake_agent(&folder, Some(ports.cookbook.0), &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), agent.spec).await, Ok(()));
    core.clear();
    let port = ports.cookbook.0;
    let mut foreign = None;
    eventually("the port is free", || {
        foreign = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok();
        foreign.is_some()
    })
    .await;
    assert!(!answers(agent.beacon), "no agent is left to call the port");
    end_core(&core, bind).await;
}

// Defect: a Cookbook port conflict either blocks chat, or hands the agent the
// other program's address.
#[tokio::test]
async fn a_cookbook_conflict_leaves_chat_working_and_the_holder_untouched() {
    use std::io::Read as _;

    let ports = CorePorts::free();
    let held = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, ports.cookbook.0)).unwrap();
    held.set_nonblocking(true).unwrap();
    let folder = full_folder("conflict", "synthetic-conflict-key");
    let core = CoreHandle::new();
    let gateway = Gateway::new();
    let configs = Arc::new(test_configs());
    let sidecar = Arc::new(Sidecar::new());
    guard_agent(&sidecar, &core);
    nexus_desktop::services::guard_gateway(&gateway, &sidecar, &configs);
    configs.try_configure(&gateway, &core, Some(&folder), configs.generation());
    core.apply_config(offline_core_config(&folder, true));
    let bind = serve_core(&core, &ports);
    eventually("chat listens and the Cookbook is busy", || {
        core.chat_state() == CoreState::Listening && core.cookbook_state() == CoreState::PortBusy
    })
    .await;

    let agent = fake_agent(&folder, None, &[]);
    let started = start_agent(&core, Duration::from_secs(10), |cookbook| {
        assert!(!cookbook);
        let sidecar = sidecar.clone();
        async move { sidecar.launch(&sidecar.ticket(), agent.spec).await }
    })
    .await;
    assert_eq!(started, Ok(()));
    assert!(agent_owned(&sidecar, &configs));
    let (status, body) = until_http(ports.chat, "/api").await;
    assert_eq!(status, 200, "{body}");
    assert!(held.accept().is_err(), "nothing connected to the holder");

    assert!(sidecar.stop(Duration::from_secs(5)).await);
    end_core(&core, bind).await;
    let _ = held.accept().map(|(mut stream, _)| {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        assert!(bytes.is_empty());
    });
}

// Defect: a quoted empty key counts as present, so loading fails afterwards
// with a message that holds the .env file's absolute path.
#[tokio::test]
async fn a_quoted_empty_service_key_is_replaced_at_start() {
    for quoted in ["\"\"", "''", " \"\" "] {
        let project = temp_dir("quoted-empty-key");
        write_full_project(&project);
        std::fs::write(
            project.join(".env"),
            format!("NEXUS_SERVICE_KEY={quoted}\r\n"),
        )
        .unwrap();
        let run = start_once(Some(&project)).await;
        assert_eq!(run.outcome, started(), "{quoted}");
        let text = std::fs::read_to_string(project.join(".env")).unwrap();
        assert_valid_key(key_value(&text).unwrap());
        assert!(text.ends_with("\r\n"));
    }
}

// Defect: with only the Cookbook TLS port held, the warning names 8004, which
// is free.
#[tokio::test]
async fn a_tls_only_cookbook_conflict_names_the_tls_port_until_it_is_freed() {
    let ports = CorePorts::free();
    let held = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, ports.cookbook.1)).unwrap();
    held.set_nonblocking(true).unwrap();
    let folder = full_folder("tls-conflict", "synthetic-tls-conflict-key");
    let core = CoreHandle::new();
    core.apply_config(offline_core_config(&folder, true));
    let bind = serve_core(&core, &ports);
    eventually("chat listens and the Cookbook is busy", || {
        core.chat_state() == CoreState::Listening && core.cookbook_state() == CoreState::PortBusy
    })
    .await;

    let (addrs, _) = four_services().await;
    let health = Health::new_services(addrs, Duration::from_secs(3), Duration::from_secs(5));
    let gate = async |config_detail: Option<&str>| {
        health
            .status_with_states(
                GatewayState::Listening,
                core.auth_state(),
                core.chat_state(),
                core.cookbook_listener(),
                config_detail.map(str::to_string),
            )
            .await
    };
    let busy = format!(
        " Cookbook forwarding is disabled: Another program is using port {}.",
        ports.cookbook.1
    );
    let status = gate(None).await;
    assert!(status.reachable, "the warning does not close the gate");
    assert_eq!(status.detail, format!("Gateway is running.{busy}"));
    let status = gate(Some("config unavailable")).await;
    assert!(!status.reachable);
    assert_eq!(status.detail, format!("config unavailable{busy}"));
    assert!(!core.cookbook_owned());
    eventually("the free HTTP port is not served alone", || {
        !answers(ports.cookbook.0)
    })
    .await;
    assert!(held.accept().is_err(), "nothing connected to the holder");

    drop(held);
    eventually("both Cookbook listeners are ours", || core.cookbook_owned()).await;
    assert!(answers(ports.cookbook.0));
    assert!(answers(ports.cookbook.1));
    assert_eq!(gate(None).await.detail, "Gateway is running.");
    end_core(&core, bind).await;
}

// Defect: Stop reports success while the agent's exit is unproven, so the
// screen says it stopped while it may still run.
#[tokio::test]
async fn stop_reports_an_unproven_exit_and_succeeds_on_retry() {
    let folder = full_folder("stop-outcome", "synthetic-stop-key");
    let sidecar = Sidecar::new();
    let agent = fake_agent(&folder, None, &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), agent.spec).await, Ok(()));

    sidecar.set_exit_unprovable_for_test(true);
    assert_eq!(
        stop_agent(&sidecar, Duration::from_secs(2)).await,
        Outcome::failed(
            SidecarError::NotStopped.code(),
            SidecarError::NotStopped.label()
        )
    );

    sidecar.set_exit_unprovable_for_test(false);
    assert_eq!(
        stop_agent(&sidecar, Duration::from_secs(5)).await,
        Outcome::succeeded("stopped", "Nexus AI services stopped.")
    );
    assert!(!answers(agent.beacon));
}
