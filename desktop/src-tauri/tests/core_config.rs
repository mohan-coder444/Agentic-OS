// The desktop core config loader (Task 8): `core::config::load` reads the
// Mongo URI from the auth service's `.env`, the JWT secret from the gateway's
// `.env`, the service key from the root `.env` (the shared session store is passed in), and
// the Firebase project id (auth env first, then the service-account file's
// `project_id` only). Errors and `Debug` name the file and variable only —
// never a value.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nexus_desktop::core::config::{CoreConfig, load_with_local_app_data};
use nexus_desktop::core::session_store::SessionStore;

const MONGO: &str =
    "mongodb+srv://user:MONGO-SENTINEL-PASS@cluster.example/nexus-test-db?retryWrites=true";
const JWT: &str = "JWT-SENTINEL-VALUE";
const KEY: &str = "SERVICEKEY-SENTINEL-VALUE";
const REDIS_PW: &str = "REDIS-SENTINEL-VALUE";
const PRIVATE_KEY: &str = "PRIVATE-KEY-SENTINEL-VALUE";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nexus-t8-cfg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

struct Fixture {
    auth_env: String,
    gateway_env: String,
    root_env: String,
    key_file: Option<String>,
}

fn full(mongo: bool, jwt: bool, key: bool, project_in_env: bool) -> Fixture {
    let mut auth_env = String::new();
    if mongo {
        auth_env.push_str(&format!("MONGO_URI={MONGO}\n"));
    }
    if project_in_env {
        auth_env.push_str("FIREBASE_PROJECT_ID=env-project\n");
    }
    let gateway_env = if jwt {
        format!("JWT_SECRET={JWT}\n")
    } else {
        String::new()
    };
    let mut root_env = format!("REDIS_PASSWORD={REDIS_PW}\n");
    if key {
        root_env.push_str(&format!("NEXUS_SERVICE_KEY={KEY}\n"));
    }
    Fixture {
        auth_env,
        gateway_env,
        root_env,
        key_file: None,
    }
}

fn project(name: &str, fixture: &Fixture) -> PathBuf {
    // Spaces in the folder name, as the owner's real folder may have.
    let root = temp_dir(name).join("Nexus AI project");
    std::fs::create_dir_all(&root).unwrap();
    write(&root.join(".env"), &fixture.root_env);
    write(
        &root.join("backend").join("gateway").join(".env"),
        &fixture.gateway_env,
    );
    write(
        &root
            .join("backend")
            .join("services")
            .join("auth")
            .join(".env"),
        &fixture.auth_env,
    );
    if let Some(key_file) = &fixture.key_file {
        write(
            &root
                .join("backend")
                .join("services")
                .join("auth")
                .join("serviceAccountKey.json"),
            key_file,
        );
    }
    root
}

// Never written: no test here signs in.
fn fixture_sessions(root: &Path) -> Arc<SessionStore> {
    Arc::new(SessionStore::open(
        root.parent()
            .unwrap()
            .join("fixture-sessions")
            .join("sessions.json"),
    ))
}

fn load_fixture(root: &Path) -> Result<CoreConfig, nexus_desktop::core::config::ConfigError> {
    let local_app_data = root.parent().unwrap().join("fixture-local-app-data");
    load_with_local_app_data(root, &local_app_data, fixture_sessions(root))
}

fn assert_no_secrets(text: &str) {
    for sentinel in [
        MONGO,
        JWT,
        KEY,
        REDIS_PW,
        PRIVATE_KEY,
        "MONGO-SENTINEL-PASS",
    ] {
        assert!(!text.contains(sentinel), "secret leaked in: {text}");
    }
}

#[test]
fn unreadable_optional_cookbook_env_fails_before_provisioning_state() {
    let root = project("cookbook-env-unreadable", &full(true, true, true, true));
    let cookbook_env = root.join("backend/services/cookbook/.env");
    std::fs::create_dir_all(&cookbook_env).unwrap();
    let local_app_data = root.parent().unwrap().join("must-not-be-created");

    let error =
        load_with_local_app_data(&root, &local_app_data, fixture_sessions(&root)).unwrap_err();
    assert!(error.to_string().contains(".env"));
    assert!(
        !local_app_data.exists(),
        "failure must precede state/TLS provisioning"
    );
}
#[test]
fn loads_from_a_folder_with_spaces() {
    let root = project("ok", &full(true, true, true, true));
    let sessions = fixture_sessions(&root);
    let local_app_data = root.parent().unwrap().join("fixture-local-app-data");
    let config = load_with_local_app_data(&root, &local_app_data, sessions.clone())
        .expect("full fixture loads");
    assert_eq!(config.mongo_uri.as_str(), MONGO);
    assert_eq!(config.jwt_secret.as_str(), JWT);
    assert_eq!(config.service_key.as_str(), KEY);
    assert!(
        Arc::ptr_eq(&config.sessions, &sessions),
        "the config carries the shared session store it was given"
    );
    assert_eq!(config.project_id, "env-project");
}

#[test]
fn project_id_falls_back_to_the_key_file_and_env_wins() {
    let mut fixture = full(true, true, true, false);
    fixture.key_file = Some(format!(
        "{{\"project_id\":\"file-project\",\"private_key\":\"{PRIVATE_KEY}\",\"type\":\"service_account\"}}"
    ));
    let root = project("fileproj", &fixture);
    let config = load_fixture(&root).expect("key-file project id loads");
    assert_eq!(config.project_id, "file-project");
    assert_no_secrets(&format!("{config:?}"));

    // The auth env variable wins over the key file.
    let mut fixture = full(true, true, true, true);
    fixture.key_file = Some("{\"project_id\":\"file-project\"}".to_string());
    let root = project("envwins", &fixture);
    assert_eq!(load_fixture(&root).unwrap().project_id, "env-project");

    // An empty env value counts as absent and falls through.
    let mut fixture = full(true, true, true, false);
    fixture.auth_env.push_str("FIREBASE_PROJECT_ID=\n");
    fixture.key_file = Some("{\"project_id\":\"file-project\"}".to_string());
    let root = project("emptyenv", &fixture);
    assert_eq!(load_fixture(&root).unwrap().project_id, "file-project");
}

#[test]
fn missing_mongo_names_the_auth_file_and_variable_only() {
    let root = project("nomongo", &full(false, true, true, true));
    let error = load_fixture(&root).unwrap_err();
    let message = error.to_string();
    let auth_env = root
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env")
        .display()
        .to_string();
    assert!(message.contains("MONGO_URI"), "{message}");
    assert!(message.contains(&auth_env), "names the file: {message}");
    assert_no_secrets(&message);
    assert_no_secrets(&format!("{error:?}"));
}

#[test]
fn missing_jwt_names_the_gateway_file_and_variable_only() {
    let root = project("nojwt", &full(true, false, true, true));
    let error = load_fixture(&root).unwrap_err();
    let message = error.to_string();
    let gateway_env = root
        .join("backend")
        .join("gateway")
        .join(".env")
        .display()
        .to_string();
    assert!(message.contains("JWT_SECRET"), "{message}");
    assert!(message.contains(&gateway_env), "names the file: {message}");
    assert_no_secrets(&message);
}

#[test]
fn missing_key_and_missing_files_name_file_and_variable_only() {
    let root = project("nokey", &full(true, true, false, true));
    let error = load_fixture(&root).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("NEXUS_SERVICE_KEY"), "{message}");
    assert!(
        message.contains(&root.join(".env").display().to_string()),
        "names the root file: {message}"
    );
    assert_no_secrets(&message);

    // No auth env file at all.
    let root = temp_dir("noauthfile").join("Nexus AI project");
    std::fs::create_dir_all(&root).unwrap();
    write(&root.join(".env"), &format!("NEXUS_SERVICE_KEY={KEY}\n"));
    write(
        &root.join("backend").join("gateway").join(".env"),
        &format!("JWT_SECRET={JWT}\n"),
    );
    let error = load_fixture(&root).unwrap_err();
    let message = error.to_string();
    let auth_env = root
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env")
        .display()
        .to_string();
    assert!(
        message.contains(&auth_env),
        "names the missing file: {message}"
    );
    assert_no_secrets(&message);
}

#[test]
fn missing_project_id_names_the_key_file_without_other_fields() {
    let mut fixture = full(true, true, true, false);
    fixture.key_file = Some(format!(
        "{{\"private_key\":\"{PRIVATE_KEY}\",\"type\":\"service_account\"}}"
    ));
    let root = project("noproj", &fixture);
    let error = load_fixture(&root).unwrap_err();
    let message = error.to_string();
    let key_file = root
        .join("backend")
        .join("services")
        .join("auth")
        .join("serviceAccountKey.json")
        .display()
        .to_string();
    assert!(message.contains(&key_file), "names the key file: {message}");
    assert!(message.contains("project_id"), "{message}");
    assert_no_secrets(&message);
}

#[test]
fn debug_redacts_every_secret() {
    let root = project("debug", &full(true, true, true, true));
    let config = load_fixture(&root).unwrap();
    let debug = format!("{config:?}");
    assert!(
        debug.contains("env-project"),
        "project id is not a secret: {debug}"
    );
    assert_no_secrets(&debug);
}
