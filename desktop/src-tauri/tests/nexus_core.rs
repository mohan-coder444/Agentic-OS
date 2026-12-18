// The standalone `nexus-core` binary's library surface (Task 7a):
// flag parsing, the config loader, Firebase project-id resolution,
// the replay database guard, the fake certificate source, and both
// listeners binding with fake stores. Nothing here needs Docker or
// Atlas: `Db::connect` is lazy, sessions never leave the stub Redis
// target, and every secret is synthetic.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use nexus_desktop::core::auth::{AuthState, InMemoryUserStore, auth_router};
use nexus_desktop::core::chat::{ChatState, FakeChatStore, chat_router};
use nexus_desktop::core::db::Db;
use nexus_desktop::core::firebase::{GoogleVerifier, IdTokenVerifier, UnavailableCertSource};
use nexus_desktop::core::standalone::{
    check_replay_database, load_core_config, mongo_uri_from_env, parse_core_args,
    resolve_project_id, serve_core,
};
use nexus_desktop::gateway::config::{RedisTarget, Secret};
use nexus_desktop::gateway::session::RedisClient;

const SERVICE_KEY: &str = "test-service-key-0123456789abcdef01";
const PROJECT_ID: &str = "nexus-test-project";

// ---- temp folders ------------------------------------------------------------

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_root(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("nexus-t7-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A project folder in a path with spaces, holding synthetic env files
/// and a synthetic service-account key. Returns (root, key_file).
fn project_folder(name: &str) -> (PathBuf, PathBuf) {
    let root = temp_root(name).join("root with spaces");
    let gateway_dir = root.join("backend").join("gateway");
    let auth_dir = root.join("backend").join("services").join("auth");
    std::fs::create_dir_all(&gateway_dir).unwrap();
    std::fs::create_dir_all(&auth_dir).unwrap();
    std::fs::write(
        gateway_dir.join(".env"),
        "JWT_SECRET=synthetic-jwt-secret\n",
    )
    .unwrap();
    std::fs::write(
        root.join(".env"),
        "NEXUS_SERVICE_KEY=synthetic-service-key\nREDIS_PASSWORD=synthetic-redis-password\n",
    )
    .unwrap();
    let key_file = auth_dir.join("serviceAccountKey.json");
    std::fs::write(
        &key_file,
        r#"{"project_id":"proj-from-file","private_key":"DO-NOT-LEAK-PRIVATE-KEY","client_email":"x@example.invalid"}"#,
    )
    .unwrap();
    (root, key_file)
}

// ---- flag parsing --------------------------------------------------------------

fn valid_args() -> Vec<String> {
    [
        "--port-auth",
        "18101",
        "--port-chat",
        "18102",
        "--root-env",
        "root.env",
        "--gateway-env",
        "gateway.env",
        "--redis",
        "127.0.0.1:16379",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn args_of(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

#[test]
fn parses_the_full_flag_set() {
    let mut args = valid_args();
    args.extend(args_of(&["--replay", "--project-id", "proj-1"]));
    let parsed = parse_core_args(&args).expect("full flag set parses");
    assert_eq!(parsed.port_auth, 18101);
    assert_eq!(parsed.port_chat, 18102);
    assert_eq!(parsed.root_env, PathBuf::from("root.env"));
    assert_eq!(parsed.gateway_env, PathBuf::from("gateway.env"));
    assert_eq!(parsed.redis_host, "127.0.0.1");
    assert_eq!(parsed.redis_port, 16379);
    assert!(parsed.replay);
    assert_eq!(parsed.project_id.as_deref(), Some("proj-1"));
}

#[test]
fn replay_and_project_id_are_optional() {
    let parsed = parse_core_args(&valid_args()).expect("minimal flag set parses");
    assert!(!parsed.replay);
    assert_eq!(parsed.project_id, None);
}

#[test]
fn every_missing_flag_is_named() {
    // Remove each required flag (and its value) in turn.
    let full = valid_args();
    for flag in [
        "--port-auth",
        "--port-chat",
        "--root-env",
        "--gateway-env",
        "--redis",
    ] {
        let at = full.iter().position(|arg| arg == flag).unwrap();
        let mut args = full.clone();
        args.drain(at..at + 2);
        let error = parse_core_args(&args).expect_err("missing flag must fail");
        assert!(error.contains(flag), "error {error:?} must name {flag}");
    }
    let error = parse_core_args(&[]).expect_err("no flags must fail");
    assert!(error.contains("--port-auth"), "{error}");
}

#[test]
fn missing_and_invalid_values_name_the_flag_never_the_value() {
    // Value missing at the end of the line: `--port-chat` is last
    // and has nothing after it.
    let args = args_of(&["--port-auth", "18101", "--port-chat"]);
    let error = parse_core_args(&args).expect_err("dangling flag must fail");
    assert!(error.contains("--port-chat"), "{error}");

    // A secret-shaped value where a port belongs: the error names the
    // flag and must not echo the value.
    let mut args = valid_args();
    let at = args.iter().position(|a| a == "--port-auth").unwrap();
    args[at + 1] = "TOPSECRET".into();
    let error = parse_core_args(&args).expect_err("non-numeric port must fail");
    assert!(error.contains("--port-auth"), "{error}");
    assert!(!error.contains("TOPSECRET"), "{error}");

    for bad in ["0x10", "99999", "-1", "18.5"] {
        let mut args = valid_args();
        let at = args.iter().position(|a| a == "--port-chat").unwrap();
        args[at + 1] = bad.into();
        let error = parse_core_args(&args).expect_err("bad port must fail");
        assert!(error.contains("--port-chat"), "{error}");
    }
}

#[test]
fn a_flag_given_twice_is_refused() {
    let mut args = valid_args();
    args.extend(args_of(&["--port-auth", "18109"]));
    let error = parse_core_args(&args).expect_err("repeated flag must fail");
    assert!(error.contains("--port-auth"), "{error}");

    let mut args = valid_args();
    args.extend(args_of(&["--replay", "--replay"]));
    let error = parse_core_args(&args).expect_err("repeated --replay must fail");
    assert!(error.contains("--replay"), "{error}");
}

#[test]
fn identical_auth_and_chat_ports_are_refused() {
    let mut args = valid_args();
    let at = args.iter().position(|a| a == "--port-chat").unwrap();
    args[at + 1] = "18101".into();
    let error = parse_core_args(&args).expect_err("the same port twice must fail");
    assert!(error.contains("--port-auth"), "{error}");
    assert!(error.contains("--port-chat"), "{error}");
}

#[test]
fn unknown_arguments_are_refused_without_echoing_their_value() {
    // The URI-shaped value after an unknown flag looks like a secret:
    // it must never reach the error text.
    let mut args = valid_args();
    args.extend(args_of(&[
        "--mongo-uri",
        "mongodb://user:TOPSECRET@db.example.invalid/test",
    ]));
    let error = parse_core_args(&args).expect_err("unknown flag must fail");
    assert!(!error.contains("TOPSECRET"), "{error}");
    assert!(!error.contains("mongodb"), "{error}");
    assert!(!error.contains("db.example.invalid"), "{error}");

    // A stray positional, and `--replay=true` spelling, are unknown too.
    let mut args = valid_args();
    args.push("TOPSECRET".into());
    let error = parse_core_args(&args).expect_err("positional must fail");
    assert!(!error.contains("TOPSECRET"), "{error}");

    let mut args = valid_args();
    args.push("--replay=true".into());
    assert!(parse_core_args(&args).is_err());
}

#[test]
fn malformed_redis_targets_name_the_flag() {
    for bad in [
        "127.0.0.1",
        ":16379",
        "127.0.0.1:notaport",
        "127.0.0.1:99999",
        "",
    ] {
        let mut args = valid_args();
        let at = args.iter().position(|a| a == "--redis").unwrap();
        args[at + 1] = bad.into();
        let error = parse_core_args(&args).expect_err("bad redis target must fail");
        assert!(error.contains("--redis"), "{error}");
        // The rejected value itself (host included) must never be
        // echoed back, for every row of the table.
        if !bad.is_empty() {
            assert!(!error.contains(bad), "{error} echoed {bad:?}");
        }
    }
}

// ---- config loader ---------------------------------------------------------------

#[test]
fn config_loads_jwt_key_redis_and_project_id_from_a_path_with_spaces() {
    let (root, _key_file) = project_folder("config-ok");
    let config = load_core_config(
        &root.join("backend").join("gateway").join(".env"),
        &root.join(".env"),
        ("127.0.0.1", 16379),
        None,
        None,
    )
    .expect("synthetic project folder loads");
    assert_eq!(config.jwt_secret.as_str(), "synthetic-jwt-secret");
    assert_eq!(config.service_key.as_str(), "synthetic-service-key");
    assert_eq!(config.redis.host, "127.0.0.1");
    assert_eq!(config.redis.port, 16379);
    assert_eq!(
        config.redis.password.as_ref().map(|p| p.as_str()),
        Some("synthetic-redis-password")
    );
    assert_eq!(config.project_id, "proj-from-file");

    // Neither the rest of the key file nor any secret may surface in
    // Debug/Display output.
    for text in [format!("{config:?}")] {
        for secret in [
            "synthetic-jwt-secret",
            "synthetic-service-key",
            "synthetic-redis-password",
            "DO-NOT-LEAK-PRIVATE-KEY",
        ] {
            assert!(!text.contains(secret), "debug leaked {secret}");
        }
    }
}

#[test]
fn an_empty_redis_password_means_no_auth() {
    let (root, _key_file) = project_folder("config-noredispw");
    std::fs::write(
        root.join(".env"),
        "NEXUS_SERVICE_KEY=synthetic-service-key\nREDIS_PASSWORD=\n",
    )
    .unwrap();
    let config = load_core_config(
        &root.join("backend").join("gateway").join(".env"),
        &root.join(".env"),
        ("127.0.0.1", 16379),
        Some("proj-flag"),
        None,
    )
    .expect("loads without a redis password");
    assert_eq!(config.redis.password, None);
}

#[test]
fn config_errors_name_file_and_variable_only() {
    let (root, _key_file) = project_folder("config-errors");
    let gateway_env = root.join("backend").join("gateway").join(".env");
    let root_env = root.join(".env");

    // Missing gateway file.
    let missing = root.join("backend").join("gateway").join("absent.env");
    let error = load_core_config(&missing, &root_env, ("127.0.0.1", 16379), Some("p"), None)
        .expect_err("missing gateway file must fail");
    let shown = format!("{error}");
    assert!(shown.contains("absent.env"), "{shown}");

    // Gateway file without JWT_SECRET.
    std::fs::write(&gateway_env, "OTHER=value\n").unwrap();
    let error = load_core_config(
        &gateway_env,
        &root_env,
        ("127.0.0.1", 16379),
        Some("p"),
        None,
    )
    .expect_err("missing JWT_SECRET must fail");
    let shown = format!("{error}");
    assert!(shown.contains("JWT_SECRET"), "{shown}");
    assert!(shown.contains("gateway"), "{shown}");
    assert!(!shown.contains("synthetic-service-key"), "{shown}");

    // Root file without NEXUS_SERVICE_KEY (JWT_SECRET restored).
    std::fs::write(&gateway_env, "JWT_SECRET=synthetic-jwt-secret\n").unwrap();
    std::fs::write(&root_env, "REDIS_PASSWORD=synthetic-redis-password\n").unwrap();
    let error = load_core_config(
        &gateway_env,
        &root_env,
        ("127.0.0.1", 16379),
        Some("p"),
        None,
    )
    .expect_err("missing service key must fail");
    let shown = format!("{error}");
    assert!(shown.contains("NEXUS_SERVICE_KEY"), "{shown}");
    assert!(!shown.contains("synthetic-jwt-secret"), "{shown}");
    assert!(!shown.contains("synthetic-redis-password"), "{shown}");

    // Missing root file.
    let error = load_core_config(
        &gateway_env,
        &root.join("absent-root.env"),
        ("127.0.0.1", 16379),
        Some("p"),
        None,
    )
    .expect_err("missing root file must fail");
    assert!(format!("{error}").contains("absent-root.env"), "{error}");
}

// ---- project-id resolution ---------------------------------------------------------

#[test]
fn project_id_order_is_flag_then_env_then_key_file() {
    let (root, _key_file) = project_folder("project-order");
    let root_env = root.join(".env");

    assert_eq!(
        resolve_project_id(Some("flag-proj"), Some("env-proj"), &root_env).unwrap(),
        "flag-proj"
    );
    assert_eq!(
        resolve_project_id(None, Some("env-proj"), &root_env).unwrap(),
        "env-proj"
    );
    assert_eq!(
        resolve_project_id(None, None, &root_env).unwrap(),
        "proj-from-file"
    );
    // Empty strings count as absent at each step.
    assert_eq!(
        resolve_project_id(Some(""), Some("env-proj"), &root_env).unwrap(),
        "env-proj"
    );
    assert_eq!(
        resolve_project_id(Some(""), Some(""), &root_env).unwrap(),
        "proj-from-file"
    );
}

#[test]
fn project_id_uses_the_auth_env_before_the_key_file() {
    let (root, key_file) = project_folder("project-auth-env");
    let root_env = root.join(".env");
    let auth_env = root
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env");

    // Decision 6 order with the standalone overrides preserved:
    // flag, then process env, then the selected project's
    // `backend/services/auth/.env`, then the key file. The auth env
    // disagrees with the key file (`proj-from-file`) here.
    std::fs::write(&auth_env, "FIREBASE_PROJECT_ID=proj-from-auth-env\n").unwrap();
    assert_eq!(
        resolve_project_id(None, None, &root_env).unwrap(),
        "proj-from-auth-env"
    );
    // Explicit standalone overrides still win over the auth env.
    assert_eq!(
        resolve_project_id(None, Some("env-proj"), &root_env).unwrap(),
        "env-proj"
    );
    assert_eq!(
        resolve_project_id(Some("flag-proj"), Some("env-proj"), &root_env).unwrap(),
        "flag-proj"
    );
    // The loader picks it up the same way.
    let config = load_core_config(
        &root.join("backend").join("gateway").join(".env"),
        &root_env,
        ("127.0.0.1", 16379),
        None,
        None,
    )
    .unwrap();
    assert_eq!(config.project_id, "proj-from-auth-env");

    // Blank or absent auth-env values fall through to the key file.
    std::fs::write(&auth_env, "FIREBASE_PROJECT_ID=\n").unwrap();
    assert_eq!(
        resolve_project_id(None, None, &root_env).unwrap(),
        "proj-from-file"
    );
    std::fs::write(&auth_env, "OTHER_VALUE=1\n").unwrap();
    assert_eq!(
        resolve_project_id(None, None, &root_env).unwrap(),
        "proj-from-file"
    );

    // With an auth-env ID set the key file is not read at all: it may
    // be absent without failing.
    std::fs::write(&auth_env, "FIREBASE_PROJECT_ID=proj-from-auth-env\n").unwrap();
    std::fs::remove_file(&key_file).unwrap();
    assert_eq!(
        resolve_project_id(None, None, &root_env).unwrap(),
        "proj-from-auth-env"
    );
}

#[test]
fn project_id_unreadable_auth_env_fails_safely_without_leaking() {
    let (root, _key_file) = project_folder("project-auth-env-unreadable");
    let root_env = root.join(".env");
    // An existing but unreadable auth env (a directory where the file
    // belongs) must fail closed rather than silently fall through to
    // a disagreeing key file, and the error must name the file and
    // the variable only.
    let auth_env = root
        .join("backend")
        .join("services")
        .join("auth")
        .join(".env");
    std::fs::create_dir_all(&auth_env).unwrap();
    let error = resolve_project_id(None, None, &root_env)
        .expect_err("an unreadable existing auth env must fail");
    let shown = format!("{error}");
    assert!(shown.contains("FIREBASE_PROJECT_ID"), "{shown}");
    assert!(shown.contains(".env"), "{shown}");
    assert!(!shown.contains("proj-from-file"), "{shown}");
    assert!(!shown.contains("DO-NOT-LEAK"), "{shown}");
}

#[test]
fn a_missing_or_projectless_key_file_errors_without_leaking_contents() {
    let root = temp_root("project-missing");
    let root_env = root.join(".env");
    std::fs::write(&root_env, "NEXUS_SERVICE_KEY=x\n").unwrap();

    let error = resolve_project_id(None, None, &root_env).expect_err("no source must fail");
    let shown = format!("{error}");
    assert!(shown.contains("serviceAccountKey.json"), "{shown}");
    assert!(shown.contains("project_id"), "{shown}");

    // A key file without project_id: the error names file and field,
    // and none of the other fields (a fake private key) may appear.
    let auth_dir = root.join("backend").join("services").join("auth");
    std::fs::create_dir_all(&auth_dir).unwrap();
    std::fs::write(
        auth_dir.join("serviceAccountKey.json"),
        r#"{"private_key":"DO-NOT-LEAK-PRIVATE-KEY"}"#,
    )
    .unwrap();
    let error = resolve_project_id(None, None, &root_env).expect_err("projectless file fails");
    let shown = format!("{error}");
    assert!(shown.contains("serviceAccountKey.json"), "{shown}");
    assert!(shown.contains("project_id"), "{shown}");
    assert!(!shown.contains("DO-NOT-LEAK-PRIVATE-KEY"), "{shown}");

    // Malformed JSON and an empty project_id fail the same safe way.
    std::fs::write(
        auth_dir.join("serviceAccountKey.json"),
        "{not json TOPSECRET",
    )
    .unwrap();
    let error = resolve_project_id(None, None, &root_env).expect_err("malformed file fails");
    assert!(!format!("{error}").contains("TOPSECRET"), "{error}");

    std::fs::write(
        auth_dir.join("serviceAccountKey.json"),
        r#"{"project_id":""}"#,
    )
    .unwrap();
    assert!(resolve_project_id(None, None, &root_env).is_err());
}

// ---- MONGO_URI from the environment ------------------------------------------------

#[test]
fn mongo_uri_comes_from_the_environment_only() {
    let uri = mongo_uri_from_env(Some(
        "mongodb://user:TOPSECRET@127.0.0.1:27017/nexus_rust_record",
    ))
    .expect("present URI is taken");
    assert_eq!(
        uri.as_str(),
        "mongodb://user:TOPSECRET@127.0.0.1:27017/nexus_rust_record"
    );
    for absent in [None, Some("")] {
        let error = mongo_uri_from_env(absent).expect_err("absent URI must fail");
        let shown = format!("{error}");
        assert!(shown.contains("MONGO_URI"), "{shown}");
        assert!(!shown.contains("TOPSECRET"), "{shown}");
    }
}

// ---- replay database guard ------------------------------------------------------------

#[test]
fn replay_refuses_any_database_but_the_record_one_before_network_use() {
    let good = "mongodb+srv://user:TOPSECRET@db.example.invalid/nexus_rust_record?retryWrites=true";
    check_replay_database(good, true).expect("record database is accepted in replay");

    // An unresolvable host proves no DNS or connection work happens
    // before the refusal.
    let started = Instant::now();
    let error = check_replay_database(
        "mongodb+srv://user:TOPSECRET@nonexistent.invalid/test",
        true,
    )
    .expect_err("replay against test must be refused");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "refusal took {:?}",
        started.elapsed()
    );
    let shown = format!("{error}");
    assert!(shown.contains("nexus_rust_record"), "{shown}");
    assert!(!shown.contains("TOPSECRET"), "{shown}");
    assert!(!shown.contains("nonexistent.invalid"), "{shown}");

    // No path defaults to Mongoose's `test`, which replay also refuses.
    assert!(check_replay_database("mongodb://127.0.0.1:27017", true).is_err());
    assert!(check_replay_database("mongodb://127.0.0.1:27017/", true).is_err());
    // Outside replay any database is accepted by the guard.
    check_replay_database("mongodb://127.0.0.1:27017/test", false).unwrap();
}

// ---- the replay certificate source -------------------------------------------------------

fn segment(json: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.as_bytes())
}

#[tokio::test]
async fn the_unavailable_cert_source_rejects_without_any_network_use() {
    let verifier = GoogleVerifier::new(PROJECT_ID, Arc::new(UnavailableCertSource));
    // A token whose claims pass but whose kid cannot be fetched: the
    // fake source fails at once, so this is both fast and offline.
    let token = format!(
        "{}.{}.{}",
        segment(r#"{"alg":"RS256","kid":"any-kid","typ":"JWT"}"#),
        segment(
            r#"{"aud":"nexus-test-project","iss":"https://securetoken.google.com/nexus-test-project","sub":"uid-1","exp":4102444800}"#,
        ),
        segment("signature")
    );
    let started = Instant::now();
    let result = verifier.verify(&token).await;
    assert!(matches!(
        result,
        Err(nexus_desktop::core::firebase::VerifyError::Rejected)
    ));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the fake certificate source must not wait on the network"
    );
    assert!(verifier.verify("not-a-token").await.is_err());
}

// ---- both listeners ------------------------------------------------------------------------

async fn lazy_db() -> Db {
    Db::connect(&Secret::new("mongodb://127.0.0.1:27017/test"), false)
        .await
        .expect("lazy db handle")
}

fn fake_routers(db: Db) -> (axum::Router, axum::Router) {
    let verifier: Arc<dyn IdTokenVerifier> = Arc::new(GoogleVerifier::new(
        PROJECT_ID,
        Arc::new(UnavailableCertSource),
    ));
    let auth_state = AuthState::new(
        db,
        Arc::new(InMemoryUserStore::new()),
        RedisClient::new(RedisTarget {
            host: "127.0.0.1".into(),
            port: 1,
            password: None,
        }),
        Secret::new("test-jwt-secret"),
        Secret::new(SERVICE_KEY),
        verifier,
        PROJECT_ID.to_string(),
    );
    let chat_state = ChatState {
        store: Arc::new(FakeChatStore::new()),
        service_key: Secret::new(SERVICE_KEY),
    };
    (auth_router(auth_state), chat_router(chat_state))
}

async fn get(host: &str, port: u16, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((host, port)))
        .await
        .expect("connect within timeout")
        .expect("connect");
    let mut request =
        format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => raw.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) => break,
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, text)
}

#[tokio::test]
async fn both_services_answer_on_both_loopbacks_and_lock_every_other_route() {
    let (auth, chat) = fake_routers(lazy_db().await);
    let servers = serve_core(auth, chat, 0, 0).await.expect("both bind");
    let auth_port = servers.auth_port();
    let chat_port = servers.chat_port();
    assert_ne!(auth_port, 0);
    assert_ne!(chat_port, 0);
    assert_ne!(auth_port, chat_port);

    // Each service's own GET /api is open without the key.
    let (status, body) = get("127.0.0.1", auth_port, "/api", &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Hello from Auth"), "{body}");
    let (status, body) = get("127.0.0.1", chat_port, "/api", &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Hello from Chat"), "{body}");

    // The IPv6 loopback answers too (both loopbacks or neither).
    let (status, body) = get("::1", auth_port, "/api", &[]).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = get("::1", chat_port, "/api", &[]).await;
    assert_eq!(status, 200, "{body}");

    // Every other route without the service key is refused, even with
    // an identity header attached.
    let (status, _) = get("127.0.0.1", auth_port, "/me", &[]).await;
    assert_eq!(status, 403);
    let (status, _) = get(
        "127.0.0.1",
        chat_port,
        "/conversations",
        &[("x-user-id", "user-1")],
    )
    .await;
    assert_eq!(status, 403);

    servers.shutdown().await;
}

#[tokio::test]
async fn a_port_collision_leaves_neither_service_bound() {
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let (auth, chat) = fake_routers(lazy_db().await);
    let error = serve_core(auth, chat, port, port)
        .await
        .expect_err("the second bind on one port must fail");
    assert!(format!("{error}").contains(&port.to_string()), "{error}");

    // The first service was rolled back: the port is free again.
    let rebound = TcpListener::bind(("127.0.0.1", port))
        .expect("port must be free after the rolled-back bind");
    drop(rebound);
}

// ---- the built binary's process contract -----------------------------------------
//
// These spawn the real `nexus-core` binary. Every case exits before
// any connection attempt (flag parse, config load, `MONGO_URI`
// presence, replay guard), so none of them touches the network: the
// contract is exit code 2, empty stdout (never `ready`), and a
// one-line stderr that carries no URI, password or host.

fn run_binary(args: &[String], mongo_uri: Option<&str>) -> (i32, String, String) {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_nexus-core"));
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    match mongo_uri {
        Some(uri) => {
            command.env("MONGO_URI", uri);
        }
        None => {
            command.env_remove("MONGO_URI");
        }
    }
    let output = command.output().expect("spawn nexus-core");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn binary_flags(root: &std::path::Path) -> Vec<String> {
    args_of(&[
        "--port-auth",
        "18101",
        "--port-chat",
        "18102",
        "--root-env",
        root.join(".env").to_str().unwrap(),
        "--gateway-env",
        root.join("backend")
            .join("gateway")
            .join(".env")
            .to_str()
            .unwrap(),
        "--redis",
        "127.0.0.1:16379",
        "--replay",
    ])
}

#[test]
fn binary_rejects_bad_flags_with_exit_2_and_empty_stdout() {
    let (code, stdout, stderr) = run_binary(&[], None);
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout:?}");
    assert!(stderr.contains("--port-auth"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "one-line error: {stderr:?}");

    // An unknown flag carrying a URI-shaped secret: nothing of the
    // value may reach stderr either.
    let (code, stdout, stderr) = run_binary(
        &args_of(&[
            "--port-auth",
            "18101",
            "--mongo-uri",
            "mongodb://user:TOPSECRET@h.invalid/other",
        ]),
        None,
    );
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout:?}");
    assert!(!stderr.contains("TOPSECRET"), "{stderr}");
    assert!(!stderr.contains("h.invalid"), "{stderr}");
    assert!(!stderr.contains("mongodb"), "{stderr}");
}

#[test]
fn binary_replay_refuses_a_non_record_database_before_connecting() {
    let (root, _key_file) = project_folder("binary-replay-refused");
    let (code, stdout, stderr) = run_binary(
        &binary_flags(&root),
        Some("mongodb://user:TOPSECRET@h.invalid/other"),
    );
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout:?}");
    assert!(stderr.contains("nexus_rust_record"), "{stderr}");
    assert!(!stderr.contains("TOPSECRET"), "{stderr}");
    assert!(!stderr.contains("h.invalid"), "{stderr}");
    assert!(!stderr.contains("mongodb"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "one-line error: {stderr:?}");
}

#[test]
fn binary_replay_without_mongo_uri_exits_2_and_empty_stdout() {
    let (root, _key_file) = project_folder("binary-no-uri");
    let (code, stdout, stderr) = run_binary(&binary_flags(&root), None);
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout:?}");
    assert!(stderr.contains("MONGO_URI"), "{stderr}");
    assert!(!stderr.contains("mongodb"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "one-line error: {stderr:?}");
}
