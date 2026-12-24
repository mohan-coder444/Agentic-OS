// Task 12 lifecycle regressions for the persistent Cookbook worker.
//
// This file is a fragment, not a standalone module: include it inside
// the existing `core::lifecycle::tests` module with
// `include!("lifecycle/task12_tests.rs");`. Inclusion keeps the
// helpers defined there (`test_config`, `test_cookbook_config`,
// `spare_port`, `until`, `cookbook_get`, `verifier_factory`,
// `FakeChecker`) and the `super::*` imports in scope. Every item
// here is prefixed `task12` so it cannot collide with them.
//
// The tests exercise the real persistent worker over loopback ports
// with synthetic temporary roots only. Cookbook dependencies come
// from the injected `cookbook_deps_factory` seam: a blocking fake
// HubApi, a hardware probe that panics if it is ever called, and an
// Ollama port pointed at a local sentinel listener that counts
// connections. No real download, hardware probe, live service,
// Docker or profile state is touched, and every wait is bounded.

use std::sync::atomic::AtomicBool;

use super::super::cookbook::downloads::disk_free;
use super::super::cookbook::fit::System;
use super::super::cookbook::hardware::HardwareProbe;
use super::super::cookbook::hub::{Head, HubApi, HubBody, HubError, Listing};
use super::super::cookbook::paths::CookbookPaths;

// ---- fakes -----------------------------------------------------------------

#[derive(Default)]
struct Task12HubState {
    calls: AtomicUsize,
    gets: AtomicUsize,
    in_flight: AtomicUsize,
}

/// Marks one in-flight `get`: constructed on the future's first poll
/// and dropped when the future completes or is aborted, so
/// `in_flight` proves a blocked download worker is really gone.
struct Task12InFlight(Arc<Task12HubState>);

impl Task12InFlight {
    fn enter(state: Arc<Task12HubState>) -> Self {
        state.gets.fetch_add(1, AtomicOrdering::SeqCst);
        state.in_flight.fetch_add(1, AtomicOrdering::SeqCst);
        Self(state)
    }
}

impl Drop for Task12InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, AtomicOrdering::SeqCst);
    }
}

/// A HubApi whose `get` blocks forever, like a stalled transfer: only
/// cancellation plus the download manager's abort can end it.
struct Task12BlockingHub {
    state: Arc<Task12HubState>,
}

impl Task12BlockingHub {
    fn new() -> (Arc<Self>, Arc<Task12HubState>) {
        let state = Arc::new(Task12HubState::default());
        (
            Arc::new(Self {
                state: state.clone(),
            }),
            state,
        )
    }
}

impl HubApi for Task12BlockingHub {
    fn list(
        &self,
        _repo_id: &str,
        _token: Option<&str>,
    ) -> super::super::cookbook::BoxFut<'_, Result<Listing, HubError>> {
        self.state.calls.fetch_add(1, AtomicOrdering::SeqCst);
        Box::pin(async {
            Ok(Listing {
                revision: "task12rev".to_string(),
                files: vec!["model.gguf".to_string()],
            })
        })
    }

    fn head(
        &self,
        _repo_id: &str,
        _revision: &str,
        _file: &str,
        _token: Option<&str>,
    ) -> super::super::cookbook::BoxFut<'_, Result<Head, HubError>> {
        self.state.calls.fetch_add(1, AtomicOrdering::SeqCst);
        Box::pin(async {
            Ok(Head {
                length: Some(100),
                accepts_ranges: false,
                etag: None,
            })
        })
    }

    fn get(
        &self,
        _repo_id: &str,
        _revision: &str,
        _file: &str,
        _range: Option<(u64, u64)>,
        _token: Option<&str>,
    ) -> super::super::cookbook::BoxFut<'_, Result<HubBody, HubError>> {
        self.state.calls.fetch_add(1, AtomicOrdering::SeqCst);
        let state = self.state.clone();
        Box::pin(async move {
            let _in_flight = Task12InFlight::enter(state);
            std::future::pending::<Result<HubBody, HubError>>().await
        })
    }
}

/// A probe that records the call and then panics: binding the
/// Cookbook must never run a hardware probe.
struct Task12PanicProbe {
    called: Arc<AtomicBool>,
}

impl HardwareProbe for Task12PanicProbe {
    fn probe(&self) -> Result<System, String> {
        self.called.store(true, Ordering::SeqCst);
        panic!("hardware probe must not run while Cookbook binds");
    }
}

// ---- helpers ---------------------------------------------------------------

fn task12_root(name: &str) -> std::path::PathBuf {
    let root =
        std::env::temp_dir().join(format!("nexus-task12-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("synthetic Cookbook root");
    root
}

fn task12_paths(root: &std::path::Path) -> CookbookPaths {
    CookbookPaths::new(root.to_path_buf()).expect("synthetic Cookbook paths")
}

/// The production download manager reserves 8 GiB before fetching;
/// the isolated runner guarantees that much free space on the build
/// volume. Say so plainly instead of timing out in `get`.
fn task12_assert_disk_reserve(root: &std::path::Path) {
    let free = disk_free(root);
    assert!(
        free >= 8 * 1024 * 1024 * 1024,
        "synthetic root {} has only {free} free bytes for the 8 GiB download reserve",
        root.display()
    );
}

fn task12_factory(
    hub: Arc<Task12BlockingHub>,
    probe: Arc<dyn HardwareProbe>,
    ollama_port: u16,
    builds: Arc<Mutex<Vec<std::path::PathBuf>>>,
) -> CookbookDepsFactory {
    Arc::new(move |paths, hf_token| {
        builds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(paths.root().to_path_buf());
        CookbookDeps {
            paths,
            probe: probe.clone(),
            ollama_port,
            hf_token,
            hub: hub.clone() as Arc<dyn HubApi>,
        }
    })
}

fn task12_handle(factory: CookbookDepsFactory) -> CoreHandle {
    let mut handle = CoreHandle::with_seams(
        Arc::new(|_, _| Box::pin(async { Err(()) })),
        verifier_factory(),
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    Arc::get_mut(&mut handle.inner)
        .expect("a freshly constructed handle is uniquely owned")
        .cookbook_deps_factory = factory;
    handle
}

async fn task12_post_download(port: u16, key: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("Cookbook listener answers");
    let body = "{\"repo_id\":\"org/name\"}";
    stream
        .write_all(
            format!(
                "POST /download HTTP/1.1\r\nHost: localhost\r\nx-nexus-service-key: {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .expect("download request writes");
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .await
        .expect("download response reads");
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("download response shape");
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .expect("download status")
        .parse()
        .expect("download status number");
    assert_eq!(status, 200, "download start failed: {body}");
    let parsed: serde_json::Value =
        serde_json::from_str(body).expect("download response is JSON");
    parsed["job_id"]
        .as_str()
        .expect("download response carries job_id")
        .to_string()
}

fn task12_history(root: &std::path::Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(task12_paths(root).jobs_file())
        .expect("jobs history exists in the synthetic root");
    serde_json::from_str(&text).expect("jobs history is JSON")
}

fn task12_history_row(root: &std::path::Path, job_id: &str) -> serde_json::Value {
    task12_history(root)
        .into_iter()
        .find(|row| row["job_id"] == job_id)
        .expect("the job was recorded in history")
}

fn task12_final_file(root: &std::path::Path) -> std::path::PathBuf {
    task12_paths(root)
        .repo_dir("org/name")
        .expect("synthetic repo dir")
        .join("model.gguf")
}

fn task12_worker_finished(handle: &CoreHandle) -> bool {
    handle
        .inner
        .cookbook_worker
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(tokio::task::JoinHandle::is_finished)
}

async fn task12_start_blocked_download(
    handle: &CoreHandle,
    config: CoreConfig,
    key: &str,
    http_port: u16,
    hub_state: &Arc<Task12HubState>,
) -> String {
    handle.apply_config(config);
    handle
        .clone()
        .run_bind_loop(
            spare_port(),
            spare_port(),
            (http_port, 0),
            Arc::new(FakeChecker {
                auth: false,
                chat: false,
            }),
        )
        .await;
    until("blocked-download Cookbook listener", || {
        handle.cookbook_state() == CoreState::Listening
    })
    .await;
    let job_id = task12_post_download(http_port, key).await;
    until("download worker blocked inside the fake hub", || {
        hub_state.in_flight.load(Ordering::SeqCst) == 1
    })
    .await;
    job_id
}

// ---- tests -----------------------------------------------------------------

#[tokio::test]
async fn folder_switch_cancels_cookbook_workers_and_closes_the_old_store() {
    let root_a = task12_root("switch-a");
    let root_b = task12_root("switch-b");
    task12_assert_disk_reserve(&root_a);
    let http_port = spare_port();
    let (hub_a, state_a) = Task12BlockingHub::new();
    let (hub_b, state_b) = Task12BlockingHub::new();
    let builds: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let factory_builds = builds.clone();
    let root_a_for_factory = root_a.clone();
    let factory: CookbookDepsFactory = Arc::new(move |paths, hf_token| {
        factory_builds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(paths.root().to_path_buf());
        let hub: Arc<dyn HubApi> = if paths.root() == root_a_for_factory.as_path() {
            hub_a.clone()
        } else {
            hub_b.clone()
        };
        CookbookDeps {
            paths,
            probe: Arc::new(Task12PanicProbe {
                called: Arc::new(AtomicBool::new(false)),
            }),
            ollama_port: 1,
            hf_token,
            hub,
        }
    });
    let handle = task12_handle(factory);

    let mut config_a = test_config(spare_port(), "task12-switch-key");
    test_cookbook_config(&mut config_a, &root_a);
    let job_id = task12_start_blocked_download(
        &handle,
        config_a,
        "task12-switch-key",
        http_port,
        &state_a,
    )
    .await;

    let mut config_b = test_config(spare_port(), "task12-switch-key");
    test_cookbook_config(&mut config_b, &root_b);
    let switched_at = std::time::Instant::now();
    handle.apply_config(config_b);
    until("replacement Cookbook listener", || {
        handle.cookbook_state() == CoreState::Listening
    })
    .await;
    let switch_elapsed = switched_at.elapsed();

    // The blocked worker was cancelled and its future dropped, the
    // cancellation was saved into the old store's history before the
    // store closed, and no final file ever landed in the old folder.
    assert_eq!(
        state_a.in_flight.load(Ordering::SeqCst),
        0,
        "the old download worker is still inside the hub after the switch"
    );
    let row = task12_history_row(&root_a, &job_id);
    assert_eq!(row["repo_id"], "org/name", "{row}");
    assert_eq!(row["status"], "cancelled", "{row}");
    assert!(
        !task12_final_file(&root_a).exists(),
        "a cancelled worker never lands a final file in the old folder"
    );

    // The replacement folder serves, with its own empty history.
    assert_eq!(
        builds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        2,
        "one context build per folder"
    );
    let (status, _) = cookbook_get(http_port, "/api", "task12-switch-key")
        .await
        .expect("replacement Cookbook listener answers");
    assert_eq!(status, 200);
    let (status, body) = cookbook_get(http_port, "/downloads", "task12-switch-key")
        .await
        .expect("replacement downloads route answers");
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains(&job_id),
        "the new folder must not inherit the old folder's job: {body}"
    );
    assert_eq!(state_b.calls.load(Ordering::SeqCst), 0);
    assert!(
        switch_elapsed < Duration::from_secs(9),
        "folder switch outlived its bounded shutdown: {switch_elapsed:?}"
    );

    handle.stop();
    handle
        .shutdown_servers_bounded(Duration::from_secs(3))
        .await;
}

#[tokio::test]
async fn stop_cancels_running_downloads_within_the_bounded_shutdown() {
    let root = task12_root("stop");
    task12_assert_disk_reserve(&root);
    let http_port = spare_port();
    let (hub, state) = Task12BlockingHub::new();
    let probe_called = Arc::new(AtomicBool::new(false));
    let handle = task12_handle(task12_factory(
        hub,
        Arc::new(Task12PanicProbe {
            called: probe_called.clone(),
        }),
        1,
        Arc::new(Mutex::new(Vec::new())),
    ));

    let mut config = test_config(spare_port(), "task12-stop-key");
    test_cookbook_config(&mut config, &root);
    let job_id =
        task12_start_blocked_download(&handle, config, "task12-stop-key", http_port, &state)
            .await;

    let stopped_at = std::time::Instant::now();
    handle.stop();
    tokio::time::timeout(
        Duration::from_secs(10),
        handle.shutdown_servers_bounded(Duration::from_secs(3)),
    )
    .await
    .expect("bounded shutdown returns");
    let shutdown_elapsed = stopped_at.elapsed();

    assert_eq!(
        state.in_flight.load(Ordering::SeqCst),
        0,
        "the blocked download worker survived stop"
    );
    let row = task12_history_row(&root, &job_id);
    assert_eq!(row["status"], "cancelled", "{row}");
    assert!(
        !task12_final_file(&root).exists(),
        "a stopped worker never lands a final file"
    );
    assert!(
        shutdown_elapsed < Duration::from_secs(4),
        "stop outlived the 3 s bounded shutdown: {shutdown_elapsed:?}"
    );
    assert!(!probe_called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cookbook_binds_without_ollama_or_hardware_probe_or_atlas() {
    let root = task12_root("binds");
    let http_port = spare_port();
    let (hub, state) = Task12BlockingHub::new();
    let probe_called = Arc::new(AtomicBool::new(false));

    // A loopback sentinel on the port handed to the Ollama client:
    // binding must not dial it.
    let sentinel = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ollama_port = sentinel.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let sentinel_connections = connections.clone();
    let sentinel_task = tokio::spawn(async move {
        while sentinel.accept().await.is_ok() {
            sentinel_connections.fetch_add(1, AtomicOrdering::SeqCst);
        }
    });

    // The connector always fails, so no MongoDB/Atlas is involved in
    // the Cookbook bind at all.
    let handle = task12_handle(task12_factory(
        hub,
        Arc::new(Task12PanicProbe {
            called: probe_called.clone(),
        }),
        ollama_port,
        Arc::new(Mutex::new(Vec::new())),
    ));
    let mut config = test_config(spare_port(), "task12-binds-key");
    test_cookbook_config(&mut config, &root);
    handle.apply_config(config);
    handle
        .clone()
        .run_bind_loop(
            spare_port(),
            spare_port(),
            (http_port, 0),
            Arc::new(FakeChecker {
                auth: false,
                chat: false,
            }),
        )
        .await;
    until("Cookbook listener without Ollama, probe or Atlas", || {
        handle.cookbook_state() == CoreState::Listening
    })
    .await;
    let (status, body) = cookbook_get(http_port, "/api", "task12-binds-key")
        .await
        .expect("Cookbook listener answers");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"msg\":\"cookbook\""), "{body}");

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !probe_called.load(Ordering::SeqCst),
        "binding ran the hardware probe"
    );
    assert_eq!(
        state.calls.load(Ordering::SeqCst),
        0,
        "binding called the hub"
    );
    assert_eq!(
        connections.load(Ordering::SeqCst),
        0,
        "binding dialled the Ollama port"
    );

    sentinel_task.abort();
    handle.stop();
    handle
        .shutdown_servers_bounded(Duration::from_secs(3))
        .await;
}

#[tokio::test]
async fn injected_shutdown_false_prevents_replacement() {
    let root_a = task12_root("shutdown-false-a");
    let root_b = task12_root("shutdown-false-b");
    task12_assert_disk_reserve(&root_a);
    let http_port = spare_port();
    let (hub_a, state_a) = Task12BlockingHub::new();
    let (hub_b, state_b) = Task12BlockingHub::new();
    let builds: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let factory_builds = builds.clone();
    let root_a_for_factory = root_a.clone();
    let factory: CookbookDepsFactory = Arc::new(move |paths, hf_token| {
        factory_builds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(paths.root().to_path_buf());
        let hub: Arc<dyn HubApi> = if paths.root() == root_a_for_factory.as_path() {
            hub_a.clone()
        } else {
            hub_b.clone()
        };
        CookbookDeps {
            paths,
            probe: Arc::new(Task12PanicProbe {
                called: Arc::new(AtomicBool::new(false)),
            }),
            ollama_port: 1,
            hf_token,
            hub,
        }
    });
    let handle = task12_handle(factory);

    let mut config_a = test_config(spare_port(), "task12-false-key");
    test_cookbook_config(&mut config_a, &root_a);
    let job_id = task12_start_blocked_download(
        &handle,
        config_a,
        "task12-false-key",
        http_port,
        &state_a,
    )
    .await;

    // With the download blocked inside `get`, hold one partial HTTP
    // request open on the old bound's port. The old bound's graceful
    // server shutdown cannot finish while that head is incomplete,
    // so `stop_cookbook_bound` exceeds its rollback bound and
    // reports false even though the context shutdown still runs.
    // The worker must fail closed instead of binding the
    // replacement folder.
    use tokio::io::AsyncWriteExt as _;
    let mut held = tokio::net::TcpStream::connect(("127.0.0.1", http_port))
        .await
        .expect("the old bound's http listener accepts the held connection");
    held.write_all(b"POST /download HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n")
        .await
        .expect("the partial head is sent and then held");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let mut config_b = test_config(spare_port(), "task12-false-key");
    test_cookbook_config(&mut config_b, &root_b);
    handle.apply_config(config_b);
    until("Cookbook worker exit after failed shutdown", || {
        task12_worker_finished(&handle)
    })
    .await;
    drop(held);

    assert_eq!(
        handle.cookbook_state(),
        CoreState::Failed,
        "a failed old-bound shutdown publishes Failed for the new folder"
    );
    assert_eq!(
        builds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        1,
        "the replacement folder's context was built despite the failed shutdown"
    );
    assert_eq!(state_a.in_flight.load(Ordering::SeqCst), 0, "{job_id}");
    assert_eq!(
        state_b.calls.load(Ordering::SeqCst),
        0,
        "the replacement folder's hub was used"
    );
    assert!(
        cookbook_get(http_port, "/api", "task12-false-key").await.is_none(),
        "no replacement listener may serve after a failed shutdown"
    );
    let row = task12_history_row(&root_a, &job_id);
    assert_eq!(
        row["status"], "cancelled",
        "the context shutdown still ran and saved the cancellation: {row}"
    );

    handle.stop();
    handle
        .shutdown_servers_bounded(Duration::from_secs(3))
        .await;
}

// ---- integrated round 1 regressions ------------------------------------------

#[tokio::test]
async fn cookbook_generation_never_lags_slots_during_config_changes() {
    let root_a = task12_root("gen-a");
    let root_b = task12_root("gen-b");
    let (hub_a, _state_a) = Task12BlockingHub::new();
    let (hub_b, _state_b) = Task12BlockingHub::new();
    let builds: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let factory_builds = builds.clone();
    let root_a_for_factory = root_a.clone();
    let factory: CookbookDepsFactory = Arc::new(move |paths, hf_token| {
        factory_builds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(paths.root().to_path_buf());
        let hub: Arc<dyn HubApi> = if paths.root() == root_a_for_factory.as_path() {
            hub_a.clone()
        } else {
            hub_b.clone()
        };
        CookbookDeps {
            paths,
            probe: Arc::new(Task12PanicProbe {
                called: Arc::new(AtomicBool::new(false)),
            }),
            ollama_port: 1,
            hf_token,
            hub,
        }
    });
    let handle = task12_handle(factory);

    // A reader thread continuously observes (slots.generation,
    // cookbook_generation) under the slots lock. The router-facing
    // atomic must never lag the slots generation: a request in that
    // gap would pass the old router's gate into the old context
    // after the new config has begun applying.
    let stop_reader = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let mismatches = Arc::new(AtomicUsize::new(0));
    let reader = {
        let inner = handle.inner.clone();
        let stop_reader = Arc::clone(&stop_reader);
        let reads = Arc::clone(&reads);
        let mismatches = Arc::clone(&mismatches);
        std::thread::spawn(move || {
            while !stop_reader.load(Ordering::SeqCst) {
                let slots = inner
                    .slots
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if slots.generation != inner.cookbook_generation.load(Ordering::SeqCst) {
                    mismatches.fetch_add(1, Ordering::SeqCst);
                }
                reads.fetch_add(1, Ordering::SeqCst);
            }
        })
    };

    for i in 0..60 {
        match i % 3 {
            0 => {
                let mut config = test_config(spare_port(), "task12-gen-key");
                test_cookbook_config(&mut config, &root_a);
                handle.apply_config(config);
            }
            1 => {
                let mut config = test_config(spare_port(), "task12-gen-key");
                test_cookbook_config(&mut config, &root_b);
                handle.apply_config(config);
            }
            _ => handle.clear(),
        }
    }
    stop_reader.store(true, Ordering::SeqCst);
    reader.join().expect("reader thread finished");

    assert!(
        reads.load(Ordering::SeqCst) > 1000,
        "the reader actually observed the transitions"
    );
    assert_eq!(
        mismatches.load(Ordering::SeqCst),
        0,
        "cookbook_generation lagged slots.generation across a config change"
    );
    handle.stop();
}

#[tokio::test]
async fn cookbook_pair_binds_both_or_neither_when_http_port_held() {
    let root = task12_root("pair-held-http");
    let http_port = spare_port();
    let tls_port = spare_port();
    // A stranger holds the HTTP port; the TLS port stays free. The
    // pair must fail without the TLS listener ever accepting.
    let _holder =
        std::net::TcpListener::bind(("127.0.0.1", http_port)).expect("stranger holds http port");

    let tls_accepts = Arc::new(AtomicUsize::new(0));
    let hammer_stop = Arc::new(AtomicBool::new(false));
    let hammer = {
        let tls_accepts = Arc::clone(&tls_accepts);
        let hammer_stop = Arc::clone(&hammer_stop);
        tokio::spawn(async move {
            while !hammer_stop.load(Ordering::SeqCst) {
                if tokio::net::TcpStream::connect(("127.0.0.1", tls_port))
                    .await
                    .is_ok()
                {
                    tls_accepts.fetch_add(1, Ordering::SeqCst);
                }
            }
        })
    };

    let (hub, _hub_state) = Task12BlockingHub::new();
    let builds: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let handle = task12_handle(task12_factory(
        hub,
        Arc::new(Task12PanicProbe {
            called: Arc::new(AtomicBool::new(false)),
        }),
        1,
        builds,
    ));
    let mut config = test_config(spare_port(), "task12-pair-key");
    test_cookbook_config(&mut config, &root);
    handle.apply_config(config);
    handle
        .clone()
        .run_bind_loop(
            spare_port(),
            spare_port(),
            (http_port, tls_port),
            Arc::new(FakeChecker {
                auth: false,
                chat: false,
            }),
        )
        .await;
    until("cookbook pair conflict state", || {
        handle.cookbook_state() == CoreState::PortBusy { by_docker: false }
    })
    .await;
    // Cover several worker retries (50ms bind retry) while hammering.
    tokio::time::sleep(Duration::from_millis(300)).await;
    hammer_stop.store(true, Ordering::SeqCst);
    hammer.abort();

    assert_eq!(
        tls_accepts.load(Ordering::SeqCst),
        0,
        "the TLS listener accepted connections although the HTTP bind failed"
    );
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", tls_port))
            .await
            .is_err(),
        "nothing may listen on the TLS port after a failed pair bind"
    );

    drop(_holder);
    handle.stop();
    handle
        .shutdown_servers_bounded(Duration::from_secs(3))
        .await;
}

#[tokio::test]
async fn stop_with_held_connection_still_persists_download_cancellation() {
    let root = task12_root("stop-held");
    task12_assert_disk_reserve(&root);
    let http_port = spare_port();
    let (hub, hub_state) = Task12BlockingHub::new();
    let builds: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let handle = task12_handle(task12_factory(
        hub,
        Arc::new(Task12PanicProbe {
            called: Arc::new(AtomicBool::new(false)),
        }),
        1,
        builds,
    ));
    let mut config = test_config(spare_port(), "task12-stopheld-key");
    test_cookbook_config(&mut config, &root);
    let job_id = task12_start_blocked_download(
        &handle,
        config,
        "task12-stopheld-key",
        http_port,
        &hub_state,
    )
    .await;

    // Hold one partial HTTP request open on the Cookbook port: the
    // graceful listener shutdown cannot finish quickly, and must
    // not be allowed to eat the budget for download cancellation.
    use tokio::io::AsyncWriteExt as _;
    let mut held = tokio::net::TcpStream::connect(("127.0.0.1", http_port))
        .await
        .expect("the Cookbook listener accepts the held connection");
    held.write_all(b"POST /download HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n")
        .await
        .expect("the partial head is sent and then held");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let started = std::time::Instant::now();
    handle.stop();
    handle
        .shutdown_servers_bounded(Duration::from_secs(3))
        .await;
    let elapsed = started.elapsed();
    drop(held);

    let row = task12_history_row(&root, &job_id);
    assert_eq!(
        row["status"], "cancelled",
        "the cancellation persisted despite the held connection: {row}"
    );
    assert_eq!(
        hub_state.in_flight.load(Ordering::SeqCst),
        0,
        "the blocked download worker is gone"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "bounded shutdown overran grossly: {elapsed:?}"
    );
}

// ---- integrated round 2 regression -------------------------------------------

#[tokio::test]
async fn bounded_shutdown_signals_both_servers_and_returns_at_deadline() {
    let auth_port = spare_port();
    let chat_port = spare_port();
    let release = Arc::new(tokio::sync::Notify::new());
    let entered = Arc::new(AtomicUsize::new(0));
    let auth_router = axum::Router::new().route(
        "/hold",
        axum::routing::get({
            let release = Arc::clone(&release);
            let entered = Arc::clone(&entered);
            move || {
                let release = Arc::clone(&release);
                let entered = Arc::clone(&entered);
                async move {
                    entered.fetch_add(1, Ordering::SeqCst);
                    release.notified().await;
                    "released"
                }
            }
        }),
    );
    let chat_router =
        axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
    let auth = crate::server::serve_router(auth_router, auth_port)
        .await
        .expect("auth listener binds");
    let chat = crate::server::serve_router(chat_router, chat_port)
        .await
        .expect("chat listener binds");
    assert_eq!(auth.port(), auth_port);
    assert_eq!(chat.port(), chat_port);

    let (hub, _hub_state) = Task12BlockingHub::new();
    let builds: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let handle = task12_handle(task12_factory(
        hub,
        Arc::new(Task12PanicProbe {
            called: Arc::new(AtomicBool::new(false)),
        }),
        1,
        builds,
    ));
    *handle
        .inner
        .servers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(BoundServers { auth, chat });

    // Hold one auth request in its handler across the deadline.
    use tokio::io::AsyncWriteExt as _;
    let mut held = tokio::net::TcpStream::connect(("127.0.0.1", auth_port))
        .await
        .expect("the auth listener accepts the held connection");
    held.write_all(b"GET /hold HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("the held request is sent");
    until("auth handler entered", || {
        entered.load(Ordering::SeqCst) > 0
    })
    .await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", chat_port))
            .await
            .is_ok(),
        "chat is listening before shutdown"
    );

    let started = std::time::Instant::now();
    handle
        .shutdown_servers_bounded(Duration::from_secs(1))
        .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "bounded shutdown overran grossly: {elapsed:?}"
    );

    // While the auth request is still held, BOTH listeners must be
    // unavailable: chat was signalled concurrently (not stranded
    // behind auth's stuck drain in a detached task), and auth's
    // listener stopped accepting even though its connection drains.
    let mut both_closed = false;
    for _ in 0..100 {
        let auth_refused = tokio::net::TcpStream::connect(("127.0.0.1", auth_port))
            .await
            .is_err();
        let chat_refused = tokio::net::TcpStream::connect(("127.0.0.1", chat_port))
            .await
            .is_err();
        if auth_refused && chat_refused {
            both_closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        both_closed,
        "both listeners must close within the bounded shutdown even with auth held"
    );
    drop(held);
}
