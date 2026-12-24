// The standalone `nexus-core` binary's library surface (Task 7a):
// flag parsing, the config loader, Firebase project-id resolution,
// the replay database guard, the fake certificate source, and both
// listeners binding with fake stores. Nothing here needs Docker or
// Atlas: the auth state carries no client at all, sessions live in
// a temp-dir store, and every secret is synthetic.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use nexus_desktop::core::auth::{AuthState, InMemoryUserStore, auth_router};
use nexus_desktop::core::chat::{ChatState, FakeChatStore, chat_router};
use nexus_desktop::core::cookbook::fit::System;
use nexus_desktop::core::cookbook::hardware::{FixedProbe, HardwareProbe};
use nexus_desktop::core::cookbook::paths::CookbookPaths;
use nexus_desktop::core::cookbook::tls::{
    TlsMaterial, certificate_der, ensure_material, read_only_router,
};
use nexus_desktop::core::cookbook::{CookbookDeps, build_cookbook_context, cookbook_router};
use nexus_desktop::core::firebase::{GoogleVerifier, IdTokenVerifier, UnavailableCertSource};
use nexus_desktop::core::session_store::SessionStore;
use nexus_desktop::core::sessions::issue_session_token;
use nexus_desktop::core::standalone::{
    CookbookServe, CoreCommand, check_replay_database, cookbook_probe, default_vectors_dir,
    gateway_upstreams, load_core_config, mongo_uri_from_env, parse_core_args, parse_core_command,
    resolve_project_id, serve_core, serve_core_gateway, serve_core_with_cookbook, serve_vectors,
};
use nexus_desktop::core::vectors::VectorStore;
use nexus_desktop::core::vectors::routes::{COLLECTION, router as vectors_router};
use nexus_desktop::gateway::config::Secret;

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
        "NEXUS_SERVICE_KEY=synthetic-service-key\n",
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
    assert_eq!(parsed.gateway_port, None, "no gateway unless asked");
    assert_eq!(parsed.sessions_file, None);
    assert!(parsed.replay);
    assert_eq!(parsed.project_id.as_deref(), Some("proj-1"));
}

#[test]
fn gateway_agent_upstream_is_8003_normally_and_18103_in_replay() {
    let regular = parse_core_args(&valid_args()).unwrap();
    let upstreams = gateway_upstreams(&regular);
    assert_eq!(upstreams.agent.to_string(), "http://127.0.0.1:8003/");
    assert_eq!(upstreams.auth.to_string(), "http://127.0.0.1:18101/");
    assert_eq!(upstreams.chat.to_string(), "http://127.0.0.1:18102/");

    let mut args = valid_args();
    args.push("--replay".to_string());
    let replay = parse_core_args(&args).unwrap();
    let upstreams = gateway_upstreams(&replay);
    assert_eq!(upstreams.agent.to_string(), "http://127.0.0.1:18103/");
    assert_eq!(upstreams.auth.to_string(), "http://127.0.0.1:18101/");
    assert_eq!(upstreams.chat.to_string(), "http://127.0.0.1:18102/");
}

#[test]
fn replay_and_project_id_are_optional() {
    let parsed = parse_core_args(&valid_args()).expect("minimal flag set parses");
    assert!(!parsed.replay);
    assert_eq!(parsed.project_id, None);
}

#[test]
fn vector_flags_default_to_8007_and_the_profile_folder() {
    let parsed = parse_core_args(&valid_args()).expect("minimal flag set parses");
    assert_eq!(parsed.vectors_port, 8007);
    assert_eq!(parsed.vectors_dir, None);

    let mut args = valid_args();
    args.extend(args_of(&[
        "--vectors-port",
        "18107",
        "--vectors-dir",
        "some dir",
    ]));
    let parsed = parse_core_args(&args).expect("vector flags parse");
    assert_eq!(parsed.vectors_port, 18107);
    assert_eq!(parsed.vectors_dir, Some(PathBuf::from("some dir")));

    let local = std::ffi::OsString::from("C:\\Users\\x\\AppData\\Local");
    assert_eq!(
        default_vectors_dir(Some(local.as_os_str())),
        Some(
            PathBuf::from("C:\\Users\\x\\AppData\\Local")
                .join("Nexus AI")
                .join("Vectors")
        )
    );
    assert_eq!(default_vectors_dir(None), None);
    assert_eq!(default_vectors_dir(Some(std::ffi::OsStr::new(""))), None);
}

#[test]
fn bad_vector_flags_are_refused() {
    for (flag, value) in [
        ("--vectors-port", "nope"),
        ("--vectors-port", "70000"),
        ("--vectors-dir", "--replay"),
    ] {
        let mut args = valid_args();
        args.extend(args_of(&[flag, value]));
        let error = parse_core_args(&args).expect_err("bad value must fail");
        assert!(error.contains(flag), "{error}");
        assert!(!error.contains(value), "the value is never echoed: {error}");
    }
    let mut args = valid_args();
    args.extend(args_of(&[
        "--vectors-port",
        "18107",
        "--vectors-port",
        "18108",
    ]));
    assert!(parse_core_args(&args).is_err());
    let mut args = valid_args();
    args.extend(args_of(&["--vectors-port", "18101"]));
    let error = parse_core_args(&args).expect_err("the same port twice must fail");
    assert!(
        error.contains("--vectors-port") && error.contains("--port-auth"),
        "{error}"
    );
}

#[tokio::test]
async fn serve_vectors_answers_with_the_key_on_both_loopbacks() {
    let dir = temp_root("vectors");
    let store = Arc::new(VectorStore::open(&dir, COLLECTION).expect("open store"));
    let port = {
        let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        probe.local_addr().unwrap().port()
    };
    let server = serve_vectors(vectors_router(store, Secret::new(SERVICE_KEY)), port)
        .await
        .expect("serve vectors");
    for host in ["127.0.0.1", "::1"] {
        let mut stream = TcpStream::connect((host, port)).await.expect("connect");
        let request = format!(
            "GET /vectors/cortex_docs/count?userId=u1 HTTP/1.1\r\nHost: x\r\nx-nexus-service-key: {SERVICE_KEY}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HTTP/1.1 200"), "{host}: {text}");
        assert!(text.ends_with(r#"{"count":0}"#), "{host}: {text}");
    }
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_missing_flag_is_named() {
    // Remove each required flag (and its value) in turn.
    let full = valid_args();
    for flag in ["--port-auth", "--port-chat", "--root-env", "--gateway-env"] {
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
fn redis_flag_is_gone() {
    let mut args = valid_args();
    args.extend(args_of(&["--redis", "127.0.0.1:16379"]));
    let error = parse_core_args(&args).expect_err("--redis is no longer a flag");
    assert_eq!(error, "unknown argument");
}

#[test]
fn gateway_port_and_sessions_file_flags() {
    let mut args = valid_args();
    args.extend(args_of(&[
        "--gateway-port",
        "18100",
        "--sessions-file",
        "some dir/sessions.json",
    ]));
    let parsed = parse_core_args(&args).expect("gateway flags parse");
    assert_eq!(parsed.gateway_port, Some(18100));
    assert_eq!(
        parsed.sessions_file,
        Some(PathBuf::from("some dir/sessions.json"))
    );

    for bad in ["TOPSECRET", "99999", "-1", ""] {
        let mut args = valid_args();
        args.extend(args_of(&["--gateway-port", bad]));
        let error = parse_core_args(&args).expect_err("bad gateway port must fail");
        assert!(error.contains("--gateway-port"), "{error}");
        assert!(!error.contains("TOPSECRET"), "{error}");
    }
    for bad in ["", "--replay"] {
        let mut args = valid_args();
        args.extend(args_of(&["--sessions-file", bad]));
        let error = parse_core_args(&args).expect_err("bad sessions file must fail");
        assert!(error.contains("--sessions-file"), "{error}");
    }
    let mut args = valid_args();
    args.extend(args_of(&[
        "--gateway-port",
        "18100",
        "--gateway-port",
        "18101",
    ]));
    let error = parse_core_args(&args).expect_err("repeated flag must fail");
    assert!(error.contains("--gateway-port"), "{error}");
    let mut args = valid_args();
    args.extend(args_of(&["--sessions-file", "a", "--sessions-file", "b"]));
    let error = parse_core_args(&args).expect_err("repeated flag must fail");
    assert!(error.contains("--sessions-file"), "{error}");
}

#[test]
fn the_gateway_port_must_differ_from_every_other_port() {
    for (flag, other) in [
        ("--port-auth", "18101"),
        ("--port-chat", "18102"),
        ("--vectors-port", "8007"),
    ] {
        let mut args = valid_args();
        args.extend(args_of(&["--gateway-port", other]));
        let error = parse_core_args(&args).expect_err("a shared port must fail");
        assert!(error.contains("--gateway-port"), "{error}");
        assert!(error.contains(flag), "{error} must name {flag}");
    }
}

fn free_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    probe.local_addr().unwrap().port()
}

/// The production serving path behind `--gateway-port`, with fixtures in
/// place of Atlas and Google: the real auth and chat routers over an
/// in-memory user store, one `Arc<SessionStore>` seeded by writing the
/// documented file before open (as the replay starter does), and the same
/// `serve_core_gateway` the binary calls. Loopback only.
#[tokio::test]
async fn nexus_core_gateway_flag_serves_8005_shape() {
    let root = temp_root("gateway-flag");
    let sessions_file = root.join("sessions.json");
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    std::fs::write(
        &sessions_file,
        serde_json::json!({
            "version": 1,
            "entries": {
                "session:seeded-sid": {
                    "value": r#"{"userId":"user-1","createdAt":"2026-01-01T00:00:00.000Z"}"#,
                    "expires_at": expires,
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let (auth_port, chat_port, gateway_port) = (free_port(), free_port(), free_port());
    let mut flags = args_of(&[
        "--port-auth",
        &auth_port.to_string(),
        "--port-chat",
        &chat_port.to_string(),
        "--root-env",
        "root.env",
        "--gateway-env",
        "gateway.env",
        "--sessions-file",
    ]);
    flags.push(sessions_file.to_string_lossy().into_owned());
    flags.extend(args_of(&["--gateway-port", &gateway_port.to_string()]));
    let args = parse_core_args(&flags).expect("flags parse");
    assert_eq!(args.gateway_port, Some(gateway_port));
    assert_eq!(args.sessions_file.as_deref(), Some(sessions_file.as_path()));

    let sessions = Arc::new(SessionStore::open(
        args.sessions_file.clone().expect("sessions file"),
    ));
    let (auth, chat) = fake_routers_over(sessions.clone());
    let servers = serve_core(auth, chat, auth_port, chat_port)
        .await
        .expect("core listeners");
    let jwt = Secret::new("test-jwt-secret");
    let gateway = serve_core_gateway(
        &args,
        gateway_port,
        jwt.clone(),
        Secret::new(SERVICE_KEY),
        sessions.clone(),
    )
    .await
    .expect("gateway serves in-process");
    assert_eq!(gateway.port(), gateway_port);

    // Public probes reach the real auth and chat services through it.
    let (status, body) = get("127.0.0.1", gateway_port, "/auth/api", &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Hello from Auth"), "{body}");
    let (status, body) = get("127.0.0.1", gateway_port, "/chat/api", &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Hello from Chat"), "{body}");

    // A seeded session is honoured; the same cookie is refused once the
    // record is deleted, and a stranger's cookie never was.
    let token = issue_session_token("user-1", "", "", "", "seeded-sid", &jwt);
    let cookie = format!("sessionId={token}");
    let (status, body) = get(
        "127.0.0.1",
        gateway_port,
        "/chat/conversations",
        &[("cookie", cookie.as_str())],
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, _) = get("127.0.0.1", gateway_port, "/chat/conversations", &[]).await;
    assert_eq!(status, 401);
    sessions
        .del("session:seeded-sid")
        .await
        .expect("record removed");
    let (status, _) = get(
        "127.0.0.1",
        gateway_port,
        "/chat/conversations",
        &[("cookie", cookie.as_str())],
    )
    .await;
    assert_eq!(status, 401, "logout takes effect on the shared store");

    gateway.shutdown().await;
    servers.shutdown().await;
    // Both ports are free again.
    TcpListener::bind(("127.0.0.1", gateway_port)).expect("gateway port released");
}

#[test]
fn the_gateway_port_must_differ_from_the_cookbook_ports() {
    for (value, other) in [
        ("18104", "--port-cookbook"),
        ("18106", "--port-cookbook-tls"),
    ] {
        let mut args = valid_args();
        args.extend(cookbook_flags());
        args.extend(args_of(&["--gateway-port", value]));
        let error = parse_core_args(&args).expect_err("a shared port must fail");
        assert!(error.contains("--gateway-port"), "{error}");
        assert!(error.contains(other), "{error} must name {other}");
        assert!(!error.contains(value), "{error} must not echo the port");
    }
}
// ---- config loader ---------------------------------------------------------------

#[test]
fn config_loads_jwt_key_and_project_id_from_a_path_with_spaces() {
    let (root, _key_file) = project_folder("config-ok");
    let config = load_core_config(
        &root.join("backend").join("gateway").join(".env"),
        &root.join(".env"),
        None,
        None,
    )
    .expect("synthetic project folder loads");
    assert_eq!(config.jwt_secret.as_str(), "synthetic-jwt-secret");
    assert_eq!(config.service_key.as_str(), "synthetic-service-key");
    assert_eq!(config.project_id, "proj-from-file");

    // Neither the rest of the key file nor any secret may surface in
    // Debug/Display output.
    for text in [format!("{config:?}")] {
        for secret in [
            "synthetic-jwt-secret",
            "synthetic-service-key",
            "DO-NOT-LEAK-PRIVATE-KEY",
        ] {
            assert!(!text.contains(secret), "debug leaked {secret}");
        }
    }
}

#[test]
fn config_errors_name_file_and_variable_only() {
    let (root, _key_file) = project_folder("config-errors");
    let gateway_env = root.join("backend").join("gateway").join(".env");
    let root_env = root.join(".env");

    // Missing gateway file.
    let missing = root.join("backend").join("gateway").join("absent.env");
    let error = load_core_config(&missing, &root_env, Some("p"), None)
        .expect_err("missing gateway file must fail");
    let shown = format!("{error}");
    assert!(shown.contains("absent.env"), "{shown}");

    // Gateway file without JWT_SECRET.
    std::fs::write(&gateway_env, "OTHER=value\n").unwrap();
    let error = load_core_config(&gateway_env, &root_env, Some("p"), None)
        .expect_err("missing JWT_SECRET must fail");
    let shown = format!("{error}");
    assert!(shown.contains("JWT_SECRET"), "{shown}");
    assert!(shown.contains("gateway"), "{shown}");
    assert!(!shown.contains("synthetic-service-key"), "{shown}");

    // Root file without NEXUS_SERVICE_KEY (JWT_SECRET restored).
    std::fs::write(&gateway_env, "JWT_SECRET=synthetic-jwt-secret\n").unwrap();
    std::fs::write(&root_env, "OTHER_VALUE=1\n").unwrap();
    let error = load_core_config(&gateway_env, &root_env, Some("p"), None)
        .expect_err("missing service key must fail");
    let shown = format!("{error}");
    assert!(shown.contains("NEXUS_SERVICE_KEY"), "{shown}");
    assert!(!shown.contains("synthetic-jwt-secret"), "{shown}");

    // Missing root file.
    let error = load_core_config(&gateway_env, &root.join("absent-root.env"), Some("p"), None)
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

fn fake_routers() -> (axum::Router, axum::Router) {
    fake_routers_over(Arc::new(SessionStore::open(
        temp_root("fake-routers-sessions").join("sessions.json"),
    )))
}

fn fake_routers_over(sessions: Arc<SessionStore>) -> (axum::Router, axum::Router) {
    let verifier: Arc<dyn IdTokenVerifier> = Arc::new(GoogleVerifier::new(
        PROJECT_ID,
        Arc::new(UnavailableCertSource),
    ));
    let auth_state = AuthState::new(
        Arc::new(InMemoryUserStore::new()),
        sessions,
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
    let (auth, chat) = fake_routers();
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

    let (auth, chat) = fake_routers();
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
        "--sessions-file",
        root.join("sessions.json").to_str().unwrap(),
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

// ---- the Cookbook quartet (Stage 4, Task 8) -----------------------------------------

fn cookbook_flags() -> Vec<String> {
    args_of(&[
        "--port-cookbook",
        "18104",
        "--port-cookbook-tls",
        "18106",
        "--cookbook-state-dir",
        "cookbook-state",
        "--ollama-port",
        "18434",
    ])
}

#[test]
fn parses_cookbook_flags() {
    let mut args = valid_args();
    args.extend(cookbook_flags());
    args.extend(args_of(&["--replay", "--hardware-profile", "profile.json"]));
    let parsed = parse_core_args(&args).expect("the Cookbook quartet parses");
    let cookbook = parsed.cookbook.expect("the quartet is kept together");
    assert_eq!(cookbook.port, 18104);
    assert_eq!(cookbook.port_tls, 18106);
    assert_eq!(cookbook.state_dir, PathBuf::from("cookbook-state"));
    assert_eq!(cookbook.ollama_port, 18434);
    assert!(parsed.replay);
    assert_eq!(parsed.hardware_profile, Some(PathBuf::from("profile.json")));

    // Absent quartet: no Cookbook and no replay-only profile.
    let plain = parse_core_args(&valid_args()).expect("the base flags still parse");
    assert_eq!(plain.cookbook, None);
    assert_eq!(plain.hardware_profile, None);
}

#[test]
fn cookbook_flags_are_all_or_nothing() {
    for flag in [
        "--port-cookbook",
        "--port-cookbook-tls",
        "--cookbook-state-dir",
        "--ollama-port",
    ] {
        let mut args = valid_args();
        let mut quartet = cookbook_flags();
        let at = quartet.iter().position(|arg| arg == flag).unwrap();
        quartet.drain(at..at + 2);
        args.extend(quartet);
        let error = parse_core_args(&args).expect_err("a partial quartet must fail");
        assert!(error.contains(flag), "error {error:?} must name {flag}");
    }

    // A lone state dir whose value looks like a secret is refused without
    // echoing the value.
    let mut args = valid_args();
    args.extend(args_of(&["--cookbook-state-dir", "TOPSECRET-STATE"]));
    let error = parse_core_args(&args).expect_err("one of four must fail");
    assert!(error.contains("--port-cookbook"), "{error}");
    assert!(!error.contains("TOPSECRET"), "{error}");
}

#[test]
fn cookbook_ports_must_be_distinct_from_auth_and_chat() {
    for (flag, value, other) in [
        ("--port-cookbook", "18101", "--port-auth"),
        ("--port-cookbook", "18102", "--port-chat"),
        ("--port-cookbook-tls", "18101", "--port-auth"),
        ("--port-cookbook-tls", "18102", "--port-chat"),
    ] {
        let mut args = valid_args();
        args.extend(cookbook_flags());
        let at = args.iter().position(|arg| arg == flag).unwrap();
        args[at + 1] = value.into();
        let error = parse_core_args(&args).expect_err("a shared port must fail");
        assert!(error.contains(flag), "error {error:?} must name {flag}");
        assert!(error.contains(other), "error {error:?} must name {other}");
        assert!(
            !error.contains(value),
            "error {error:?} must not echo {value}"
        );
    }

    // The Cookbook's two ports must differ from each other too.
    let mut args = valid_args();
    args.extend(cookbook_flags());
    let at = args
        .iter()
        .position(|arg| arg == "--port-cookbook-tls")
        .unwrap();
    args[at + 1] = "18104".into();
    let error = parse_core_args(&args).expect_err("one Cookbook port twice must fail");
    assert!(error.contains("--port-cookbook"), "{error}");
    assert!(error.contains("--port-cookbook-tls"), "{error}");
    assert!(!error.contains("18104"), "{error}");
}

#[test]
fn hardware_profile_requires_replay() {
    let mut args = valid_args();
    args.extend(cookbook_flags());
    args.extend(args_of(&["--hardware-profile", "TOPSECRET-PROFILE.json"]));
    let error = parse_core_args(&args).expect_err("a profile without --replay must fail");
    assert!(error.contains("--hardware-profile"), "{error}");
    assert!(error.contains("--replay"), "{error}");
    assert!(!error.contains("TOPSECRET"), "{error}");

    args.push("--replay".into());
    let parsed = parse_core_args(&args).expect("a profile with --replay parses");
    assert_eq!(
        parsed.hardware_profile,
        Some(PathBuf::from("TOPSECRET-PROFILE.json"))
    );
}

#[test]
fn replay_needs_a_hardware_profile() {
    // In replay the probe comes from the pinned profile, so a missing one
    // fails before anything is built.
    let error = match cookbook_probe(true, None) {
        Ok(_) => panic!("replay without a profile must fail"),
        Err(error) => error,
    };
    assert!(error.contains("--hardware-profile"), "{error}");

    let probe = cookbook_probe(
        true,
        Some(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../rust/stage4/profiles/case-103.json"
        ))),
    )
    .expect("the pinned case-103 profile loads");
    let system = probe.probe().expect("the fixed probe always answers");
    assert_eq!(
        system
            .get("available_ram_gb")
            .and_then(|value| value.as_f64()),
        Some(6.2)
    );
    // Outside replay the Windows probe is chosen; it is never called here.
    assert!(cookbook_probe(false, None).is_ok());
}

#[test]
fn init_tls_accepts_only_the_state_dir_flag() {
    let command = parse_core_command(&args_of(&[
        "--init-tls",
        "--cookbook-state-dir",
        "state dir",
    ]))
    .expect("init-tls with the state dir parses");
    match command {
        CoreCommand::InitTls { state_dir } => assert_eq!(state_dir, PathBuf::from("state dir")),
        other => panic!("expected the init-tls mode, got {other:?}"),
    }

    // Every other flag is refused by name, and no value is echoed.
    for extra in [
        args_of(&["--port-auth", "18101"]),
        args_of(&["--port-cookbook", "18104"]),
        args_of(&["--ollama-port", "18434"]),
        args_of(&["--replay"]),
        args_of(&["--hardware-profile", "TOPSECRET-PROFILE"]),
    ] {
        let mut args = args_of(&["--init-tls", "--cookbook-state-dir", "state"]);
        args.extend(extra.clone());
        let error = parse_core_command(&args).expect_err("init-tls takes no other flag");
        assert!(
            error.contains(extra[0].as_str()),
            "error {error:?} must name {}",
            extra[0]
        );
        assert!(!error.contains("TOPSECRET"), "{error}");
    }

    // A secret-shaped positional is not echoed either.
    let error = parse_core_command(&args_of(&[
        "--init-tls",
        "--cookbook-state-dir",
        "state",
        "TOPSECRET",
    ]))
    .expect_err("positionals are refused");
    assert!(!error.contains("TOPSECRET"), "{error}");

    // The state dir is still required, and the serving mode is the default.
    let error =
        parse_core_command(&args_of(&["--init-tls"])).expect_err("the state dir is required");
    assert!(error.contains("--cookbook-state-dir"), "{error}");
    assert!(matches!(
        parse_core_command(&valid_args()).expect("the serving flags parse"),
        CoreCommand::Serve(_)
    ));
}

#[test]
fn init_tls_as_a_flag_value_is_refused() {
    // A token in a value position is a value, not a mode switch: this must
    // not enter the early mode and must not create `./--init-tls/tls`.
    let error = parse_core_command(&args_of(&["--cookbook-state-dir", "--init-tls"]))
        .expect_err("a value is not a mode switch");
    assert!(
        !error.contains("--init-tls"),
        "the value must not be echoed: {error}"
    );
    assert!(
        !Path::new("--init-tls").exists(),
        "no init-tls directory may be created"
    );

    // Full serving flags with `--init-tls` as the state dir value stay in
    // the serving mode: the quartet is complete, so it parses as Serve with
    // that literal path, never as an init run.
    let mut args = valid_args();
    args.extend(cookbook_flags());
    let at = args
        .iter()
        .position(|arg| arg == "--cookbook-state-dir")
        .unwrap();
    args[at + 1] = "--init-tls".into();
    let parsed = parse_core_args(&args).expect("a literal value still parses");
    assert_eq!(
        parsed.cookbook.expect("the quartet").state_dir,
        PathBuf::from("--init-tls")
    );
    assert!(matches!(
        parse_core_command(&args).expect("the serving command parses"),
        CoreCommand::Serve(_)
    ));

    // In the early mode itself, the flag cannot stand in for the state dir.
    let error = parse_core_command(&args_of(&[
        "--init-tls",
        "--cookbook-state-dir",
        "--init-tls",
    ]))
    .expect_err("the flag is not a path");
    assert!(
        error.contains("--cookbook-state-dir"),
        "the error must name the state dir flag: {error}"
    );
    assert!(!error.contains("--init-tls"), "{error}");
}

#[test]
fn unknown_tokens_are_not_echoed() {
    // Early mode: a bare positional is refused without echoing it.
    let error = parse_core_command(&args_of(&[
        "--init-tls",
        "--cookbook-state-dir",
        "state",
        "TOPSECRET",
    ]))
    .expect_err("a positional is refused");
    assert!(error.contains("unknown argument"), "{error}");
    assert!(!error.contains("TOPSECRET"), "{error}");

    // Early mode: an unknown flag is named, its value never is.
    let error = parse_core_command(&args_of(&[
        "--init-tls",
        "--cookbook-state-dir",
        "state",
        "--token",
        "TOPSECRET-VALUE",
    ]))
    .expect_err("an unknown flag is refused");
    assert!(error.contains("--token"), "{error}");
    assert!(!error.contains("TOPSECRET-VALUE"), "{error}");

    // Serving mode: an unknown flag and its secret-shaped value are not
    // echoed either.
    let mut args = valid_args();
    args.extend(args_of(&["--token", "TOPSECRET-VALUE"]));
    let error = parse_core_args(&args).expect_err("an unknown flag is refused");
    assert!(error.contains("unknown argument"), "{error}");
    assert!(!error.contains("TOPSECRET-VALUE"), "{error}");
    assert!(!error.contains("--token"), "{error}");
}

// ---- the built binary: --init-tls -----------------------------------------------------

#[test]
fn init_tls_creates_material_and_exits_without_binding_ports() {
    let state = temp_root("init-tls");
    // Hold the replay ports: init-tls neither needs nor binds them.
    let mut held = Vec::new();
    for port in [18101u16, 18102, 18104, 18106] {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            held.push(listener);
        }
    }
    let flags = args_of(&[
        "--init-tls",
        "--cookbook-state-dir",
        state.to_str().unwrap(),
    ]);
    let (code, stdout, stderr) = run_binary(&flags, None);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.is_empty(), "init-tls must print nothing: {stdout:?}");
    assert!(stderr.is_empty(), "init-tls must print nothing: {stderr:?}");

    let cert_path = state.join("tls").join("cert.pem");
    let key_path = state.join("tls").join("key.pem");
    let cert = std::fs::read_to_string(&cert_path).expect("cert.pem is created");
    let key = std::fs::read_to_string(&key_path).expect("key.pem is created");
    assert!(cert.contains("BEGIN CERTIFICATE"), "{cert}");
    assert!(key.contains("PRIVATE KEY"), "key.pem is not PEM");
    certificate_der(&cert).expect("the certificate parses");
    drop(held);

    // A second run reuses the material instead of replacing it.
    let (code, _stdout, stderr) = run_binary(&flags, None);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(std::fs::read_to_string(&cert_path).unwrap(), cert);
}

#[test]
fn init_tls_refuses_any_other_flag() {
    let state = temp_root("init-tls-refused");
    let state_arg = state.to_str().unwrap();
    let (code, stdout, stderr) = run_binary(
        &args_of(&[
            "--init-tls",
            "--cookbook-state-dir",
            state_arg,
            "--port-auth",
            "18101",
        ]),
        None,
    );
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "{stdout:?}");
    assert!(stderr.contains("--port-auth"), "{stderr}");
    assert!(!stderr.contains("18101"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "one-line error: {stderr:?}");
    assert!(
        !state.join("tls").join("cert.pem").exists(),
        "a refused mode creates nothing"
    );

    let (code, stdout, stderr) = run_binary(
        &args_of(&["--init-tls", "--cookbook-state-dir", state_arg, "--replay"]),
        None,
    );
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "{stdout:?}");
    assert!(stderr.contains("--replay"), "{stderr}");
}

// ---- the Cookbook pair served beside auth and chat ------------------------------------

/// The real Cookbook routers over a temp state root with the pinned case-103
/// profile and an Ollama client pointed at a closed port.
async fn cookbook_serve(state: &Path, port: u16, tls_port: u16) -> CookbookServe {
    let paths = CookbookPaths::new(state.join("state")).expect("state paths");
    let material = ensure_material(&paths.tls_dir()).expect("TLS material");
    let profile: System =
        serde_json::from_str(include_str!("../../../rust/stage4/profiles/case-103.json"))
            .expect("the case-103 profile parses");
    let probe: Arc<dyn HardwareProbe> = Arc::new(FixedProbe(profile));
    let context = build_cookbook_context(CookbookDeps {
        hub: Arc::new(nexus_desktop::core::cookbook::hub::HttpHub::offline()),
        paths,
        probe,
        ollama_port: 1,
        hf_token: None,
    })
    .await
    .expect("the context builds");
    let keyed = cookbook_router(context, &Secret::new(SERVICE_KEY));
    CookbookServe {
        http: keyed.clone(),
        tls: read_only_router(keyed),
        port,
        tls_port,
        material,
    }
}

fn tls_roots(material: &TlsMaterial) -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(
            certificate_der(&material.cert_pem).expect("the generated certificate is PEM"),
        ))
        .expect("the generated certificate is a trust anchor");
    roots
}

/// One GET over TLS, trusting only the generated leaf, as the agent's
/// `NODE_EXTRA_CA_CERTS` does.
async fn tls_get(
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
    roots: &rustls::RootCertStore,
) -> (u16, String) {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2 and 1.3 are available")
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let name = rustls::pki_types::ServerName::try_from("localhost")
        .expect("localhost is a server name")
        .to_owned();
    let stream = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .expect("connect within timeout")
    .expect("connect");
    let mut stream = connector
        .connect(name, stream)
        .await
        .expect("the listener presents the trusted certificate");
    let mut request =
        format!("GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n");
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
async fn cookbook_pair_answers_over_http_and_read_only_tls_with_the_key_inside() {
    let state = temp_root("cookbook-serve");
    let (auth, chat) = fake_routers();
    let serve = cookbook_serve(&state, 0, 0).await;
    let material = serve.material.clone();
    let servers = serve_core_with_cookbook(auth, chat, 0, 0, Some(serve))
        .await
        .expect("all four listeners bind");
    let http_port = servers.cookbook_port().expect("the Cookbook HTTP port");
    let tls_port = servers.cookbook_tls_port().expect("the Cookbook TLS port");
    assert_ne!(http_port, 0);
    assert_ne!(tls_port, 0);
    assert_ne!(http_port, tls_port);
    assert_ne!(http_port, servers.auth_port());
    assert_ne!(http_port, servers.chat_port());
    assert_ne!(tls_port, servers.auth_port());
    assert_ne!(tls_port, servers.chat_port());

    // The HTTP listener keeps the key layer: only GET /api is open.
    let (status, body) = get("127.0.0.1", http_port, "/api", &[]).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("cookbook"), "{body}");
    let (status, _) = get("127.0.0.1", http_port, "/serve/models", &[]).await;
    assert_eq!(status, 403);
    let (status, _) = get(
        "127.0.0.1",
        http_port,
        "/serve/models",
        &[("x-nexus-service-key", SERVICE_KEY)],
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = get("::1", http_port, "/api", &[]).await;
    assert_eq!(status, 200);

    // The TLS listener is the read-only gate around the same keyed router:
    // only the three agent reads reach it, and those still need the key.
    let roots = tls_roots(&material);
    let (status, body) = tls_get(tls_port, "/api", &[], &roots).await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = tls_get(tls_port, "/serve/models", &[], &roots).await;
    assert_eq!(status, 403);
    let (status, _) = tls_get(
        tls_port,
        "/serve/models",
        &[("x-nexus-service-key", SERVICE_KEY)],
        &roots,
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = tls_get(
        tls_port,
        "/system",
        &[("x-nexus-service-key", SERVICE_KEY)],
        &roots,
    )
    .await;
    assert_eq!(status, 404);

    servers.shutdown().await;
}

#[tokio::test]
async fn unkeyed_direct_cookbook_request_is_refused() {
    let state = temp_root("cookbook-direct-unkeyed");
    let serve = cookbook_serve(&state, 0, 0).await;
    let (auth, chat) = fake_routers();
    let server = serve_core_with_cookbook(auth, chat, 0, 0, Some(serve))
        .await
        .expect("serve direct Cookbook router");
    let port = server.cookbook_port().unwrap();
    let (status, _) = get("127.0.0.1", port, "/serve/models", &[]).await;
    assert_eq!(status, 403);
    server.shutdown().await;
}

#[tokio::test]
async fn a_failed_cookbook_tls_bind_releases_the_http_port() {
    let state = temp_root("cookbook-bind");
    // A held socket on the TLS port makes that bind fail; the HTTP port is
    // free until the Cookbook pair binds it.
    let occupied = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let tls_port = occupied.local_addr().unwrap().port();
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let http_port = probe.local_addr().unwrap().port();
    drop(probe);

    let (auth, chat) = fake_routers();
    let serve = cookbook_serve(&state, http_port, tls_port).await;
    let error = serve_core_with_cookbook(auth, chat, 0, 0, Some(serve))
        .await
        .expect_err("a taken Cookbook TLS port must fail the whole start");
    assert!(
        format!("{error}").contains(&tls_port.to_string()),
        "{error}"
    );

    // The Cookbook HTTP port was released again, so nothing of the failed
    // start is left holding a port.
    TcpListener::bind(("127.0.0.1", http_port))
        .expect("the Cookbook HTTP port must be free after the rolled-back bind");
    drop(occupied);
}

// ---- the built binary's Cookbook wiring ------------------------------------------------

fn cookbook_binary_flags(root: &Path, state: &Path) -> Vec<String> {
    let mut flags = binary_flags(root);
    flags.extend(args_of(&[
        "--port-cookbook",
        "18104",
        "--port-cookbook-tls",
        "18106",
        "--cookbook-state-dir",
        state.to_str().unwrap(),
        "--ollama-port",
        "18434",
    ]));
    flags
}

#[test]
fn binary_replay_with_the_quartet_needs_a_hardware_profile() {
    let (root, _key_file) = project_folder("binary-cookbook-profile");
    let state = temp_root("binary-cookbook-state");
    let (code, stdout, stderr) = run_binary(
        &cookbook_binary_flags(&root, &state),
        Some("mongodb://user:TOPSECRET@h.invalid/nexus_rust_record"),
    );
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout:?}");
    assert!(stderr.contains("--hardware-profile"), "{stderr}");
    assert!(!stderr.contains("TOPSECRET"), "{stderr}");
    assert!(!stderr.contains("h.invalid"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "one-line error: {stderr:?}");
    assert!(
        !state.join("tls").join("cert.pem").exists(),
        "the profile is checked before any material is written"
    );
}

#[test]
fn binary_replay_with_an_absent_profile_exits_before_connecting() {
    let (root, _key_file) = project_folder("binary-cookbook-absent-profile");
    let state = temp_root("binary-cookbook-absent-state");
    let mut flags = cookbook_binary_flags(&root, &state);
    flags.extend(args_of(&[
        "--hardware-profile",
        state.join("absent-profile.json").to_str().unwrap(),
    ]));
    let (code, stdout, stderr) = run_binary(
        &flags,
        Some("mongodb://user:TOPSECRET@h.invalid/nexus_rust_record"),
    );
    assert_eq!(code, 2);
    assert!(stdout.is_empty(), "stdout must stay empty: {stdout:?}");
    assert!(stderr.contains("--hardware-profile"), "{stderr}");
    assert!(!stderr.contains("TOPSECRET"), "{stderr}");
    assert!(!stderr.contains("h.invalid"), "{stderr}");
}
