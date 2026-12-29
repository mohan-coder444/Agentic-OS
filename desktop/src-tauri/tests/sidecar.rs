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
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_desktop::sidecar::{
    AGENT_PORT, AgentEnv, HEALTH_TIMEOUT, LaunchSpec, Sidecar, SidecarError, SidecarPaths,
    StartOptions, agent_env, locate_for_build, locate_in, start_with,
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
    let env = agent_env(&root, &agent, lad, true);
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
    // Node's temp folder is the app's own, never the user's TEMP.
    for key in ["TEMP", "TMP"] {
        assert_eq!(
            env.get(key).map(PathBuf::from),
            Some(lad.join("Nexus AI").join("Agent").join("tmp")),
            "{key}"
        );
    }
    assert_eq!(
        env.get("NEXUS_AGENT_DESKTOP"),
        None,
        "the desktop flag is set by the spawn, not read from files"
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
    let env = agent_env(&root, &agent, Path::new(r"C:\synthetic"), true);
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
    let label = SidecarError::PortInUse.to_string();
    assert_eq!(
        label,
        "Agent port 8003 is already in use, probably by the old Nexus AI agent container. \
         Stop that container (for example with docker stop), then start again"
    );
    assert!(!label.ends_with('.'), "the gate appends the full stop");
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

#[test]
fn the_default_health_wait_covers_a_cold_node_start() {
    // A cold Node start (24,888 files, real-time scanning) took over 30 s.
    assert_eq!(HEALTH_TIMEOUT, Duration::from_secs(120));
    assert_eq!(StartOptions::default().health_timeout, HEALTH_TIMEOUT);
    assert_eq!(StartOptions::default().port, AGENT_PORT);
}

#[tokio::test]
async fn a_slow_listener_is_unhealthy_only_when_the_wait_is_shorter_than_its_start() {
    let slow = ("FAKE_NODE_MODE", "delay-ms=2500".to_string());
    let beacon = free_port();
    let port = free_port();
    let dir = temp_dir("slow-listen");
    let started = Instant::now();
    let short = start_with(
        &fake_paths("slow-listen-short"),
        &env(
            port,
            &[slow.clone(), ("FAKE_NODE_BEACON_PORT", beacon.to_string())],
        ),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(1)),
    )
    .await;
    assert_eq!(short.err(), Some(SidecarError::Unhealthy));
    // Generous for a loaded CI host; it only has to show the 1 s wait ended
    // instead of running on toward a long default.
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(
        wait_until_closed(beacon, Duration::from_secs(5)),
        "the slow child is killed when the wait runs out"
    );
    assert!(!answers(port), "nothing listens after the kill");

    let handle = start_with(
        &fake_paths("slow-listen-long"),
        &env(port, &[slow]),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(20)),
    )
    .await
    .expect("a longer wait lets the slow start finish");
    assert!(answers(port));
    handle.stop(Duration::from_secs(2)).await;
    assert!(wait_until_closed(port, Duration::from_secs(3)));
}

#[tokio::test]
async fn stop_ends_a_start_that_is_waiting_on_a_long_health_wait() {
    let port = free_port();
    let beacon = free_port();
    let folder = temp_dir("stop-long-wait-folder");
    let sidecar = Arc::new(Sidecar::new());
    let ticket = sidecar.ticket();
    let mut launch = spec(
        "stop-long-wait",
        &folder,
        port,
        &[
            ("FAKE_NODE_MODE", "never-healthy".to_string()),
            ("FAKE_NODE_BEACON_PORT", beacon.to_string()),
        ],
    );
    launch.options = options(port, Duration::from_secs(120));
    let task = tokio::spawn({
        let sidecar = sidecar.clone();
        async move { sidecar.launch(&ticket, launch).await }
    });
    assert!(
        wait_for(beacon, Duration::from_secs(10)).await,
        "child started"
    );
    // Stop lands well inside the 120 s wait and ends it at once.
    let started = Instant::now();
    sidecar.stop(Duration::from_secs(5)).await;
    assert!(started.elapsed() < Duration::from_secs(4));
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("the start ends with the stop")
        .unwrap();
    assert_eq!(result, Err(SidecarError::Cancelled));
    assert!(wait_until_closed(beacon, Duration::from_secs(3)));
    assert_eq!(sidecar.failure(), None);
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
        "NEXUS_AGENT_DESKTOP=1",
        // Checked as the child's first action: it was created suspended
        // and resumed only after joining the Job Object.
        "IN_JOB=yes",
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

fn spec(name: &str, folder: &Path, port: u16, pairs: &[(&str, String)]) -> LaunchSpec {
    LaunchSpec {
        folder: folder.to_path_buf(),
        paths: fake_paths(name),
        env: env(port, pairs),
        log: temp_dir(&format!("{name}-log")).join("agent.log"),
        options: options(port, Duration::from_secs(30)),
    }
}

// Async so a spawned start keeps running on the test's runtime.
async fn wait_for(port: u16, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if answers(port) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn starts(file: &Path) -> usize {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .count()
}

#[tokio::test]
async fn stop_during_start_cancels_the_health_wait_and_ends_the_child() {
    let port = free_port();
    let beacon = free_port();
    let folder = temp_dir("stop-during-start-folder");
    let sidecar = Arc::new(Sidecar::new());
    let ticket = sidecar.ticket();
    let launch = spec(
        "stop-during-start",
        &folder,
        port,
        &[
            ("FAKE_NODE_MODE", "never-healthy".to_string()),
            ("FAKE_NODE_BEACON_PORT", beacon.to_string()),
        ],
    );
    let task = tokio::spawn({
        let sidecar = sidecar.clone();
        async move { sidecar.launch(&ticket, launch).await }
    });
    assert!(
        wait_for(beacon, Duration::from_secs(10)).await,
        "child started"
    );

    let started = Instant::now();
    sidecar.stop(Duration::from_secs(5)).await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("the start ends with the stop")
        .unwrap();
    assert_eq!(result, Err(SidecarError::Cancelled));
    assert!(
        wait_until_closed(beacon, Duration::from_secs(3)),
        "child ended"
    );
    assert_eq!(sidecar.failure(), None, "a cancel is not a failure");

    // A later Start takes a fresh ticket and works.
    let again = spec("stop-during-start-again", &folder, port, &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), again).await, Ok(()));
    assert!(answers(port));
    sidecar.stop(Duration::from_secs(3)).await;
    assert!(wait_until_closed(port, Duration::from_secs(3)));
}

#[tokio::test]
async fn a_ticket_taken_before_stop_never_starts_a_child() {
    let port = free_port();
    let dir = temp_dir("stale-ticket");
    let record = dir.join("starts.txt");
    let sidecar = Sidecar::new();
    // The command took its ticket, then Stop (or exit, or a folder
    // switch) ran before the start reached the sidecar.
    let ticket = sidecar.ticket();
    sidecar.invalidate();
    let launch = spec(
        "stale-ticket",
        &dir,
        port,
        &[("FAKE_NODE_STARTS", record.display().to_string())],
    );
    assert_eq!(
        sidecar.launch(&ticket, launch).await,
        Err(SidecarError::Cancelled)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(starts(&record), 0);
    assert!(!answers(port));
    assert_eq!(sidecar.failure(), None);
}

#[tokio::test]
async fn running_agent_is_reused_only_for_the_same_folder_and_environment() {
    let port = free_port();
    let dir = temp_dir("reuse");
    let record = dir.join("starts.txt");
    let first = dir.join("first");
    let second = dir.join("second");
    let pairs = [("FAKE_NODE_STARTS", record.display().to_string())];
    let sidecar = Sidecar::new();

    let launch = spec("reuse", &first, port, &pairs);
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch.clone()).await,
        Ok(())
    );
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch.clone()).await,
        Ok(())
    );
    assert_eq!(starts(&record), 1, "same folder and env: reused");

    let mut changed = launch.clone();
    changed.env = env(
        port,
        &[
            ("FAKE_NODE_STARTS", record.display().to_string()),
            ("OPENAI_API_KEY", "sk-rotated".to_string()),
        ],
    );
    assert_eq!(sidecar.launch(&sidecar.ticket(), changed).await, Ok(()));
    assert_eq!(starts(&record), 2, "changed env: restarted");

    let mut moved = launch;
    moved.folder = second;
    assert_eq!(sidecar.launch(&sidecar.ticket(), moved).await, Ok(()));
    assert_eq!(starts(&record), 3, "other folder: restarted");
    sidecar.stop(Duration::from_secs(3)).await;
    assert!(wait_until_closed(port, Duration::from_secs(3)));
}

#[tokio::test]
async fn crash_after_start_is_reported_and_a_new_start_replaces_it() {
    let port = free_port();
    let dir = temp_dir("sidecar-crash");
    let sidecar = Sidecar::new();
    let crashing = spec(
        "sidecar-crash",
        &dir,
        port,
        &[("FAKE_NODE_MODE", "exit-after-ms=600".to_string())],
    );
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), crashing.clone()).await,
        Ok(())
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while sidecar.failure().is_none() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sidecar.failure(), Some(SidecarError::Exited));
    let mut healthy = crashing;
    healthy.env = env(port, &[]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), healthy).await, Ok(()));
    assert_eq!(sidecar.failure(), None);
    sidecar.stop(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn stop_asks_the_agent_to_exit_on_input_end_before_forcing() {
    let port = free_port();
    let dir = temp_dir("graceful");
    let marker = dir.join("graceful.txt");
    let handle = start_with(
        &fake_paths("graceful"),
        &env(
            port,
            &[("FAKE_NODE_GRACEFUL", marker.display().to_string())],
        ),
        &dir.join("agent.log"),
        options(port, Duration::from_secs(20)),
    )
    .await
    .expect("healthy");
    let started = Instant::now();
    handle.stop(Duration::from_secs(10)).await;
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "drained",
        "the agent exited on its own"
    );
}
// A folder change while A is still starting: A is cancelled and ended, B
// starts with its own environment, and the teardown issued for the change
// (which runs after B has started) leaves B running.
#[tokio::test]
async fn folder_change_during_start_ends_a_and_its_teardown_spares_b() {
    let port_a = free_port();
    let port_b = free_port();
    let beacon_a = free_port();
    let dir = temp_dir("folder-change");
    let record = dir.join("b-record.txt");
    let sidecar = Arc::new(Sidecar::new());

    let ticket_a = sidecar.ticket();
    let a = spec(
        "folder-change-a",
        &dir.join("A"),
        port_a,
        &[
            ("FAKE_NODE_MODE", "never-healthy".to_string()),
            ("FAKE_NODE_BEACON_PORT", beacon_a.to_string()),
            ("NEXUS_SERVICE_KEY", "key-of-a".to_string()),
        ],
    );
    let task_a = tokio::spawn({
        let sidecar = sidecar.clone();
        async move { sidecar.launch(&ticket_a, a).await }
    });
    assert!(
        wait_for(beacon_a, Duration::from_secs(10)).await,
        "A started"
    );

    // The pick commits B, then invalidates; Start(B) takes its ticket after.
    let changed = sidecar.invalidate();
    let b = spec(
        "folder-change-b",
        &dir.join("B"),
        port_b,
        &[
            ("FAKE_NODE_RECORD", record.display().to_string()),
            ("NEXUS_SERVICE_KEY", "key-of-b".to_string()),
        ],
    );
    assert_eq!(sidecar.launch(&sidecar.ticket(), b).await, Ok(()));
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), task_a)
            .await
            .expect("A ends")
            .unwrap(),
        Err(SidecarError::Cancelled),
        "A never reports a stale success"
    );
    assert!(
        wait_until_closed(beacon_a, Duration::from_secs(3)),
        "A ended"
    );

    // The change's teardown arrives late: it must not touch B.
    sidecar.stop_before(changed, Duration::from_secs(3)).await;
    assert!(answers(port_b), "B survives the stale teardown");
    assert_eq!(sidecar.failure(), None);

    sidecar.stop(Duration::from_secs(3)).await;
    assert!(wait_until_closed(port_b, Duration::from_secs(3)));
}

// ---- ownership: keyed traffic only for a child this app owns --------------

// Defect: a stopped, superseded or crashed agent still counts as ours, so the
// gateway keeps sending the key to whatever answers 8003 next.
#[tokio::test]
async fn live_folder_clears_on_stop_invalidate_and_crash() {
    let port = free_port();
    let folder = temp_dir("live-folder");
    let sidecar = Sidecar::new();
    assert_eq!(sidecar.live_folder(), None);

    let launch = spec("live-folder", &folder, port, &[]);
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch.clone()).await,
        Ok(())
    );
    assert_eq!(sidecar.live_folder(), Some(folder.clone()));
    let before = sidecar.identity();

    sidecar.invalidate();
    assert_eq!(sidecar.live_folder(), None, "revoked before any teardown");
    assert_ne!(sidecar.identity(), before);
    assert!(sidecar.stop(Duration::from_secs(5)).await);
    assert!(wait_until_closed(port, Duration::from_secs(3)));

    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch.clone()).await,
        Ok(())
    );
    assert_eq!(sidecar.live_folder(), Some(folder.clone()));
    assert!(sidecar.stop(Duration::from_secs(5)).await);
    assert_eq!(sidecar.live_folder(), None);

    let mut crashing = launch;
    crashing.env = env(port, &[("FAKE_NODE_MODE", "exit-after-ms=600".to_string())]);
    assert_eq!(sidecar.launch(&sidecar.ticket(), crashing).await, Ok(()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while sidecar.live_folder().is_some() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sidecar.live_folder(), None, "a crashed child is not ours");
    assert!(sidecar.stop(Duration::from_secs(5)).await);
}

// Defect: a 200 alone is taken as proof that our child owns the port, although
// another program may have answered.
#[tokio::test]
async fn health_without_the_start_line_is_not_ownership() {
    let port = free_port();
    let folder = temp_dir("no-marker");
    let sidecar = Sidecar::new();
    let mut launch = spec(
        "no-marker",
        &folder,
        port,
        &[("FAKE_NODE_MODE", "no-marker".to_string())],
    );
    launch.options = options(port, Duration::from_secs(2));
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch).await,
        Err(SidecarError::Unhealthy)
    );
    assert_eq!(sidecar.live_folder(), None);
    assert!(wait_until_closed(port, Duration::from_secs(3)));
}

// Defect: the app probes or keys a program that already holds the agent port.
#[tokio::test]
async fn foreign_listener_on_8003_role_gets_nothing() {
    use std::io::Read as _;

    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    held.set_nonblocking(true).unwrap();
    let folder = temp_dir("foreign-agent");
    let starts_file = folder.join("starts.txt");
    let sidecar = Sidecar::new();
    let launch = spec(
        "foreign-agent",
        &folder,
        port,
        &[
            ("FAKE_NODE_STARTS", starts_file.display().to_string()),
            ("NEXUS_SERVICE_KEY", "synthetic-key".to_string()),
        ],
    );
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch).await,
        Err(SidecarError::PortInUse)
    );
    assert_eq!(starts(&starts_file), 0);
    assert_eq!(sidecar.live_folder(), None);

    let mut received = 0;
    while let Ok((mut stream, _)) = held.accept() {
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        received += buf.len();
    }
    assert_eq!(received, 0, "nothing is sent to a listener we do not own");
    assert!(answers(port), "the other program is left running");
}

// Defect: the agent is told where the Cookbook is although the app does not
// own the Cookbook ports, so it sends the key to their holder.
#[test]
fn cookbook_url_is_empty_unless_owned() {
    let root = BTreeMap::from([("NEXUS_SERVICE_KEY".to_string(), "synthetic".to_string())]);
    let agent = BTreeMap::from([
        (
            "COOKBOOK_SERVICE_URL".to_string(),
            "http://127.0.0.1:9999".to_string(),
        ),
        (
            "Cookbook_Service_Url".to_string(),
            "http://127.0.0.1:9998".to_string(),
        ),
    ]);
    let lad = Path::new(r"C:\synthetic");
    let closed = agent_env(&root, &agent, lad, false);
    assert_eq!(closed.get("COOKBOOK_SERVICE_URL"), Some(""));
    assert_eq!(closed.get("Cookbook_Service_Url"), None);
    let open = agent_env(&root, &agent, lad, true);
    assert_eq!(
        open.get("COOKBOOK_SERVICE_URL"),
        Some("http://127.0.0.1:8004")
    );
}

// Defect: Windows ignores the case of environment names and the maps do not,
// so an agent .env entry replaces the key or an address, or routes the
// agent's requests through a proxy.
#[test]
fn agent_settings_cannot_redirect_or_override_reserved_names() {
    let root = BTreeMap::from([("NEXUS_SERVICE_KEY".to_string(), "root-key".to_string())]);
    let lad = Path::new(r"C:\synthetic");
    let reserved: Vec<String> = agent_env(&root, &BTreeMap::new(), lad, true)
        .keys()
        .map(str::to_string)
        .collect();
    let refused = [
        "NODE_OPTIONS",
        "Node_Options",
        "node_use_env_proxy",
        "NODE_USE_ENV_PROXY",
        "Redis_Url",
        "node_extra_ca_certs",
        "nexus_agent_desktop",
        "systemroot",
        "nexus_service_Key",
    ];
    let ordinary = ["HTTPS_PROXY", "http_proxy", "NO_PROXY", "OPENAI_API_KEY"];
    let mut agent: BTreeMap<String, String> = reserved
        .iter()
        .map(|key| (key.to_ascii_lowercase(), "from-agent".to_string()))
        .collect();
    for key in refused.iter().chain(&ordinary) {
        agent.insert((*key).to_string(), "from-agent".to_string());
    }
    let env = agent_env(&root, &agent, lad, true);
    let mut expected = reserved.clone();
    expected.extend(ordinary.iter().map(|key| (*key).to_string()));
    expected.sort();
    let actual: Vec<String> = env.keys().map(str::to_string).collect();
    assert_eq!(actual, expected);
    assert_eq!(env.get("NEXUS_SERVICE_KEY"), Some("root-key"));
    assert_eq!(env.get("PORT"), Some("8003"));
}

// Defect: an installed app runs whatever NEXUS_SIDECAR_DIR names, handing it
// the service key.
#[test]
fn release_lookup_ignores_the_development_override() {
    let tree = |name: &str| {
        let base = temp_dir(name);
        std::fs::create_dir_all(base.join("node")).unwrap();
        std::fs::create_dir_all(base.join("agent")).unwrap();
        std::fs::write(base.join("node").join("node.exe"), "").unwrap();
        std::fs::write(base.join("agent").join("index.js"), "").unwrap();
        base
    };
    let exe_dir = temp_dir("release-lookup");
    let other = tree("release-lookup-other");
    assert_eq!(
        locate_for_build(&exe_dir, false, Some(other.as_os_str())).unwrap_err(),
        SidecarError::Missing
    );
    let bundled = exe_dir.join("sidecar");
    std::fs::create_dir_all(bundled.join("node")).unwrap();
    std::fs::create_dir_all(bundled.join("agent")).unwrap();
    std::fs::write(bundled.join("node").join("node.exe"), "").unwrap();
    std::fs::write(bundled.join("agent").join("index.js"), "").unwrap();
    let release = locate_for_build(&exe_dir, false, Some(other.as_os_str())).unwrap();
    assert_eq!(release.agent_dir, bundled.join("agent"));
    let development = locate_for_build(&exe_dir, true, Some(other.as_os_str())).unwrap();
    assert_eq!(development.agent_dir, other.join("agent"));
}

// Defect: a start that was told the Cookbook is ours spawns after the
// listeners were given up.
#[tokio::test]
async fn a_cookbook_agent_is_refused_without_an_owned_cookbook() {
    let port = free_port();
    let folder = temp_dir("refused-cookbook");
    let starts_file = folder.join("starts.txt");
    let sidecar = Sidecar::new();
    sidecar.set_cookbook_owner_check(Arc::new(|| false));
    let launch = spec(
        "refused-cookbook",
        &folder,
        port,
        &[
            ("FAKE_NODE_STARTS", starts_file.display().to_string()),
            ("COOKBOOK_SERVICE_URL", "http://127.0.0.1:1".to_string()),
        ],
    );
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch).await,
        Err(SidecarError::Dependency)
    );
    assert_eq!(starts(&starts_file), 0);
    assert_eq!(sidecar.live_folder(), None);
}

// Defect: the Cookbook listeners are released while an agent that holds their
// address, running or still starting, is alive.
#[tokio::test]
async fn releasing_the_cookbook_ends_only_the_agents_that_use_it() {
    let port = free_port();
    let beacon = free_port();
    let folder = temp_dir("release-cookbook");
    let cookbook = ("COOKBOOK_SERVICE_URL", "http://127.0.0.1:1".to_string());
    let alive = ("FAKE_NODE_BEACON_PORT", beacon.to_string());

    // Running without the Cookbook: kept.
    let sidecar = Arc::new(Sidecar::new());
    let without = spec(
        "release-without",
        &folder,
        port,
        &[("COOKBOOK_SERVICE_URL", String::new())],
    );
    assert_eq!(sidecar.launch(&sidecar.ticket(), without).await, Ok(()));
    assert!(sidecar.release_cookbook(Duration::from_secs(5)).await);
    assert_eq!(sidecar.live_folder(), Some(folder.clone()));
    assert!(sidecar.stop(Duration::from_secs(5)).await);

    // Running with it: proven gone when the release returns.
    let with = spec(
        "release-with",
        &folder,
        port,
        &[cookbook.clone(), alive.clone()],
    );
    assert_eq!(sidecar.launch(&sidecar.ticket(), with).await, Ok(()));
    assert!(sidecar.release_cookbook(Duration::from_secs(5)).await);
    assert!(!answers(beacon), "the child has exited");
    assert_eq!(sidecar.live_folder(), None);
    assert_eq!(sidecar.failure(), Some(SidecarError::Dependency));

    // Still starting: ended, and it never publishes.
    let ticket = sidecar.ticket();
    let starting = spec(
        "release-starting",
        &folder,
        port,
        &[
            cookbook,
            alive,
            ("FAKE_NODE_MODE", "never-healthy".to_string()),
        ],
    );
    let task = tokio::spawn({
        let sidecar = sidecar.clone();
        async move { sidecar.launch(&ticket, starting).await }
    });
    assert!(wait_for(beacon, Duration::from_secs(10)).await);
    assert!(sidecar.release_cookbook(Duration::from_secs(5)).await);
    assert!(!answers(beacon));
    let result = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("the start ends")
        .unwrap();
    assert_eq!(result, Err(SidecarError::Dependency));
    assert_eq!(sidecar.live_folder(), None);
}

// Defect: a wait error or an ignored wait result counts as exit, and the
// listeners the child uses are released under it.
#[tokio::test]
async fn an_unproven_exit_is_never_reported_as_stopped() {
    let port = free_port();
    let folder = temp_dir("unproven");
    let starts_file = folder.join("starts.txt");
    let sidecar = Sidecar::new();
    let pairs = [
        ("COOKBOOK_SERVICE_URL", "http://127.0.0.1:1".to_string()),
        ("FAKE_NODE_STARTS", starts_file.display().to_string()),
    ];
    let launch = spec("unproven", &folder, port, &pairs);
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch.clone()).await,
        Ok(())
    );
    sidecar.set_exit_unprovable_for_test(true);

    assert!(!sidecar.release_cookbook(Duration::from_secs(2)).await);
    assert_eq!(sidecar.live_folder(), None, "forwarding is refused anyway");
    assert!(!sidecar.stop(Duration::from_secs(2)).await);
    assert_eq!(
        sidecar.launch(&sidecar.ticket(), launch.clone()).await,
        Err(SidecarError::NotStopped),
        "no second agent beside one that may still run"
    );
    assert_eq!(starts(&starts_file), 1);

    sidecar.set_exit_unprovable_for_test(false);
    assert!(sidecar.stop(Duration::from_secs(2)).await);
    assert!(sidecar.release_cookbook(Duration::from_secs(2)).await);
}
