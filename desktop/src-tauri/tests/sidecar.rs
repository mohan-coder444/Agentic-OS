// The agent sidecar: locating the bundled Node, building its environment,
// and the process lifecycle (port check, Job Object, health, bounded stop,
// capped log).
//
// The real agent and Node are never run here. Each lifecycle case runs the
// fake node (examples/fake_node.rs) from temp paths on ephemeral loopback
// ports; nothing touches 8003 or any other fixed port.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nexus_desktop::sidecar::{
    AgentEnv, SidecarError, SidecarPaths, StartOptions, agent_env, locate_in, start_with,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nexus-sidecar-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fake_node() -> PathBuf {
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
        .join(format!("fake_node{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "missing {}", fake.display());
    fake
}

fn fake_paths(name: &str) -> SidecarPaths {
    let agent_dir = temp_dir(&format!("{name}-agent"));
    std::fs::write(agent_dir.join("index.js"), "// not run\n").unwrap();
    SidecarPaths {
        node: fake_node(),
        agent_dir,
    }
}

fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn answers(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        Duration::from_millis(300),
    )
    .is_ok()
}

fn wait_until_closed(port: u16, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if !answers(port) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !answers(port)
}

fn env(port: u16, pairs: &[(&str, String)]) -> AgentEnv {
    let mut map = BTreeMap::new();
    map.insert("PORT".to_string(), port.to_string());
    for (key, value) in pairs {
        map.insert((*key).to_string(), value.clone());
    }
    AgentEnv::from_map(map)
}

fn options(port: u16, health: Duration) -> StartOptions {
    StartOptions {
        port,
        health_timeout: health,
    }
}

#[test]
fn locate_ignores_path() {
    let exe_dir = temp_dir("locate-empty");
    assert_eq!(
        locate_in(&exe_dir, None).unwrap_err(),
        SidecarError::Missing
    );

    let exe_dir = temp_dir("locate-bundled");
    let node = exe_dir.join("sidecar").join("node").join("node.exe");
    let agent = exe_dir.join("sidecar").join("agent");
    std::fs::create_dir_all(node.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(&node, "").unwrap();
    // The agent folder without index.js is still missing.
    assert_eq!(
        locate_in(&exe_dir, None).unwrap_err(),
        SidecarError::Missing
    );
    std::fs::write(agent.join("index.js"), "").unwrap();
    let paths = locate_in(&exe_dir, None).unwrap();
    assert_eq!(paths.node, node);
    assert_eq!(paths.agent_dir, agent);

    // The dev override replaces the bundled folder; an empty one is ignored.
    let dev = temp_dir("locate-dev");
    assert_eq!(
        locate_in(&exe_dir, Some(dev.as_os_str())).unwrap_err(),
        SidecarError::Missing
    );
    assert_eq!(
        locate_in(&exe_dir, Some(std::ffi::OsStr::new(""))).unwrap(),
        paths
    );
}

#[test]
fn env_drops_redis_and_chroma_and_sets_loopback_urls() {
    let root = BTreeMap::from([
        ("REDIS_PASSWORD".to_string(), "root-redis".to_string()),
        ("NEXUS_SERVICE_KEY".to_string(), "synthetic-key".to_string()),
        ("UNRELATED_ROOT".to_string(), "x".to_string()),
    ]);
    let agent = BTreeMap::from([
        ("REDIS_URL".to_string(), "redis://x".to_string()),
        ("REDIS_PASSWORD".to_string(), "agent-redis".to_string()),
        ("CHROMA_URL".to_string(), "http://chromadb:8000".to_string()),
        (
            "NODE_EXTRA_CA_CERTS".to_string(),
            "/run/nexus/ca.pem".to_string(),
        ),
        ("PORT".to_string(), "9999".to_string()),
        ("HOST".to_string(), "0.0.0.0".to_string()),
        (
            "CHAT_SERVICE_URL".to_string(),
            "http://host.docker.internal:8002".to_string(),
        ),
        ("LOG_LEVEL".to_string(), "info".to_string()),
    ]);
    let lad = Path::new(r"C:\synthetic\LocalAppData");
    let env = agent_env(&root, &agent, lad);
    for key in [
        "REDIS_URL",
        "REDIS_PASSWORD",
        "CHROMA_URL",
        "NODE_EXTRA_CA_CERTS",
    ] {
        assert_eq!(env.get(key), None, "{key}");
    }
    assert_eq!(env.get("UNRELATED_ROOT"), None);
    assert_eq!(env.get("PATH"), None);
    assert_eq!(env.get("NEXUS_SERVICE_KEY"), Some("synthetic-key"));
    assert_eq!(env.get("LOG_LEVEL"), Some("info"));
    let expected = [
        ("PORT", "8003"),
        ("HOST", "127.0.0.1,::1"),
        ("CHAT_SERVICE_URL", "http://127.0.0.1:8002"),
        ("COOKBOOK_SERVICE_URL", "http://127.0.0.1:8004"),
        ("VECTOR_SERVICE_URL", "http://127.0.0.1:8007"),
        ("LOCAL_LLM_URL", "http://127.0.0.1:11434/v1"),
        ("OLLAMA_EMBED_URL", "http://127.0.0.1:11434/v1"),
    ];
    for (key, value) in expected {
        assert_eq!(env.get(key), Some(value), "{key}");
    }
    assert_eq!(
        env.get("AGENT_UPLOAD_DIR").map(PathBuf::from),
        Some(lad.join("Nexus AI").join("Agent").join("uploads"))
    );
}

#[test]
fn env_keeps_api_keys_unprinted() {
    let root = BTreeMap::from([(
        "NEXUS_SERVICE_KEY".to_string(),
        "synthetic-service-key-value".to_string(),
    )]);
    let agent = BTreeMap::from([(
        "OPENAI_API_KEY".to_string(),
        "sk-synthetic-api-key-value".to_string(),
    )]);
    let env = agent_env(&root, &agent, Path::new(r"C:\synthetic"));
    assert_eq!(
        env.get("OPENAI_API_KEY"),
        Some("sk-synthetic-api-key-value")
    );
    let printed = format!("{env:?} {env:#?}");
    assert!(printed.contains("OPENAI_API_KEY"), "{printed}");
    assert!(!printed.contains("sk-synthetic-api-key-value"), "{printed}");
    assert!(
        !printed.contains("synthetic-service-key-value"),
        "{printed}"
    );
}

#[tokio::test]
async fn port_in_use_refuses_start() {
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let dir = temp_dir("port-in-use");
    let record = dir.join("record.txt");
    let started = start_with(
        &fake_paths("port-in-use"),
        &env(port, &[("FAKE_NODE_RECORD", record.display().to_string())]),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(5)),
    )
    .await;
    assert_eq!(started.err(), Some(SidecarError::PortInUse));
    assert_eq!(
        SidecarError::PortInUse.to_string(),
        "Agent port 8003 is in use"
    );
    assert!(!record.exists(), "node must not be spawned");
}

#[tokio::test]
async fn health_timeout_is_unhealthy() {
    let port = free_port();
    let beacon = free_port();
    let dir = temp_dir("unhealthy");
    let started = Instant::now();
    let result = start_with(
        &fake_paths("unhealthy"),
        &env(
            port,
            &[
                ("FAKE_NODE_MODE", "never-healthy".to_string()),
                ("FAKE_NODE_BEACON_PORT", beacon.to_string()),
            ],
        ),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(2)),
    )
    .await;
    assert_eq!(result.err(), Some(SidecarError::Unhealthy));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(
        wait_until_closed(beacon, Duration::from_secs(5)),
        "the unhealthy child is killed"
    );
}

#[tokio::test]
async fn stop_is_bounded_when_child_ignores_signal() {
    let port = free_port();
    let dir = temp_dir("bounded-stop");
    let handle = start_with(
        &fake_paths("bounded-stop"),
        &env(port, &[]),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(20)),
    )
    .await
    .expect("healthy");
    assert!(!handle.exited());
    let started = Instant::now();
    handle.stop(Duration::from_secs(2)).await;
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
    assert!(wait_until_closed(port, Duration::from_secs(3)));
}

#[tokio::test]
async fn job_object_kills_child_when_handle_drops() {
    let port = free_port();
    let grandchild = free_port();
    let dir = temp_dir("job-drop");
    let handle = start_with(
        &fake_paths("job-drop"),
        &env(
            port,
            &[
                ("FAKE_NODE_MODE", "grandchild".to_string()),
                ("FAKE_NODE_GRANDCHILD_BEACON_PORT", grandchild.to_string()),
            ],
        ),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(20)),
    )
    .await
    .expect("healthy");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !answers(grandchild) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(answers(grandchild), "grandchild started");
    drop(handle);
    assert!(
        wait_until_closed(port, Duration::from_secs(5)),
        "child killed"
    );
    assert!(
        wait_until_closed(grandchild, Duration::from_secs(5)),
        "grandchild killed through the Job Object"
    );
}

#[tokio::test]
async fn crash_reports_exited_and_start_again_works() {
    let port = free_port();
    let dir = temp_dir("crash");
    let paths = fake_paths("crash");
    let handle = start_with(
        &paths,
        &env(port, &[("FAKE_NODE_MODE", "exit-after-ms=800".to_string())]),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(20)),
    )
    .await
    .expect("healthy");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !handle.exited() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(handle.exited());
    assert_eq!(
        SidecarError::Exited.to_string(),
        "Agent stopped unexpectedly"
    );
    handle.stop(Duration::from_secs(2)).await;

    let again = start_with(
        &paths,
        &env(port, &[]),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(20)),
    )
    .await
    .expect("second start");
    assert!(!again.exited());
    again.stop(Duration::from_secs(2)).await;
}

#[tokio::test]
async fn child_gets_only_the_given_environment() {
    let port = free_port();
    let dir = temp_dir("env-clear");
    let record = dir.join("record.txt");
    let handle = start_with(
        &fake_paths("env-clear"),
        &env(
            port,
            &[
                ("FAKE_NODE_RECORD", record.display().to_string()),
                ("OPENAI_API_KEY", "sk-synthetic".to_string()),
            ],
        ),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(20)),
    )
    .await
    .expect("healthy");
    handle.stop(Duration::from_secs(2)).await;
    let text = std::fs::read_to_string(&record).unwrap();
    assert!(
        std::env::var_os("PATH").is_some(),
        "the test process has PATH"
    );
    for line in [
        "PATH=absent",
        "USERPROFILE=absent",
        "PORT=present",
        "OPENAI_API_KEY=present",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}: {text}");
    }
}

#[tokio::test]
async fn log_is_capped_with_one_rotation() {
    let port = free_port();
    let dir = temp_dir("log-cap");
    let log = dir.join("Agent").join("agent.log");
    let handle = start_with(
        &fake_paths("log-cap"),
        &env(
            port,
            &[
                ("FAKE_NODE_MODE", "flood".to_string()),
                ("FAKE_NODE_FLOOD_MIB", "12".to_string()),
            ],
        ),
        &log,
        options(port, Duration::from_secs(30)),
    )
    .await
    .expect("healthy");
    handle.stop(Duration::from_secs(3)).await;
    let cap = 5 * 1024 * 1024;
    let current = std::fs::metadata(&log).unwrap().len();
    let rotated = std::fs::metadata(dir.join("Agent").join("agent.log.1"))
        .unwrap()
        .len();
    assert!(current <= cap, "{current}");
    assert!(rotated <= cap && rotated > 0, "{rotated}");
    let files: Vec<_> = std::fs::read_dir(dir.join("Agent")).unwrap().collect();
    assert_eq!(files.len(), 2, "one rotation only");
}
