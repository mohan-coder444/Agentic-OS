// ---- what a child process may depend on -------------------------------------

fn dependency_guard(
    allow: Arc<std::sync::atomic::AtomicBool>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    port: u16,
    seen: Arc<Mutex<Vec<(bool, bool)>>>,
    sink: Arc<OwnershipTripleSink>,
) -> ReleaseGuard {
    Arc::new(move || {
        use std::sync::atomic::Ordering;
        calls.fetch_add(1, Ordering::SeqCst);
        // The listener still exists, and the gateway has been told to stop.
        let listening = std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
        let announced = sink.ownership_last().cookbook;
        seen.lock().unwrap().push((listening, announced));
        let allow = allow.load(Ordering::SeqCst);
        Box::pin(async move { allow })
    })
}

// Defect: the Cookbook listeners are dropped while the process that holds
// their address may still run; or the gateway hears of it only afterwards.
#[tokio::test]
async fn cookbook_listeners_outlive_an_unconfirmed_release() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    for reconfigure in [false, true] {
        let (http, tls) = (spare_port(), spare_port());
        let handle = ownership_handle();
        handle.fail_vectors();
        let sink = Arc::new(OwnershipTripleSink::default());
        handle.set_ownership_sink(sink.clone());
        let allow = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        handle.set_release_guard(dependency_guard(
            allow.clone(),
            calls.clone(),
            http,
            seen.clone(),
            sink.clone(),
        ));
        handle.apply_config(ownership_cookbook_config("release", "release-key"));
        let bind = ownership_spawn_bind_loop(&handle, spare_port(), spare_port(), (http, tls));
        until("Cookbook listening", || {
            handle.cookbook_state() == CoreState::Listening
        })
        .await;

        if reconfigure {
            handle.apply_config(ownership_cookbook_config("release", "release-key"));
        } else {
            handle.clear();
        }
        until("the guard is asked again", || {
            calls.load(Ordering::SeqCst) >= 3
        })
        .await;
        assert!(
            seen.lock().unwrap().iter().all(|seen| *seen == (true, false)),
            "{:?}",
            seen.lock().unwrap()
        );
        assert!(std::net::TcpListener::bind(("127.0.0.1", http)).is_err());
        assert!(!handle.cookbook_owned());

        allow.store(true, Ordering::SeqCst);
        until("the listeners are released", || {
            if reconfigure {
                handle.cookbook_state() == CoreState::Listening && handle.cookbook_owned()
            } else {
                std::net::TcpListener::bind(("127.0.0.1", http)).is_ok()
            }
        })
        .await;
        ownership_finish(&handle, bind).await;
    }
}

// Defect: an earlier selection's state says the Cookbook is ours while the
// new selection's listeners are not decided yet.
#[tokio::test]
async fn agent_dependencies_wait_for_this_generation() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    let (http, tls) = (spare_port(), spare_port());
    let chat = spare_port();
    let handle = ownership_handle();
    handle.fail_vectors();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    let allow = Arc::new(AtomicBool::new(false));
    handle.set_release_guard(dependency_guard(
        allow.clone(),
        Arc::new(AtomicUsize::new(0)),
        http,
        Arc::new(Mutex::new(Vec::new())),
        sink.clone(),
    ));
    handle.apply_config(ownership_cookbook_config("deps", "deps-key"));
    let bind = ownership_spawn_bind_loop(&handle, spare_port(), chat, (http, tls));
    let ready = handle.agent_dependencies(Duration::from_secs(10)).await;
    assert_eq!((ready.chat, ready.cookbook), (CoreState::Listening, true));

    // The old listeners cannot be released yet, so the new selection has no
    // verdict.
    handle.apply_config(ownership_cookbook_config("deps", "deps-key"));
    let pending = handle.agent_dependencies(Duration::from_millis(400)).await;
    assert!(!pending.cookbook, "no verdict for this generation");
    allow.store(true, std::sync::atomic::Ordering::SeqCst);
    let ready = handle.agent_dependencies(Duration::from_secs(10)).await;
    assert!(ready.cookbook);

    let mut without = ownership_cookbook_config("deps", "deps-key");
    without.cookbook = None;
    handle.apply_config(without);
    let started = std::time::Instant::now();
    let none = handle.agent_dependencies(Duration::from_secs(10)).await;
    assert_eq!((none.chat, none.cookbook), (CoreState::Listening, false));
    assert!(started.elapsed() < Duration::from_secs(5), "settled at once");
    ownership_finish(&handle, bind).await;
}

// Defect: the agent is told the Cookbook is ours although another program
// holds one of its two ports.
#[tokio::test]
async fn a_held_cookbook_port_is_not_an_agent_dependency() {
    for hold_tls in [false, true] {
        let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let held_port = held.local_addr().unwrap().port();
        let ports = if hold_tls {
            (spare_port(), held_port)
        } else {
            (held_port, spare_port())
        };
        let handle = ownership_handle();
        handle.fail_vectors();
        handle.apply_config(ownership_cookbook_config("held", "held-key"));
        let bind = ownership_spawn_bind_loop(&handle, spare_port(), spare_port(), ports);
        let found = handle.agent_dependencies(Duration::from_secs(10)).await;
        assert_eq!(
            (found.chat, found.cookbook),
            (CoreState::Listening, false),
            "tls={hold_tls}"
        );
        ownership_finish(&handle, bind).await;
    }
}
