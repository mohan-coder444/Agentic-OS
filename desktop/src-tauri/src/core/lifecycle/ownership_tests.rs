// Ownership tests for the third (Cookbook) core service.
//
// This file is a fragment, not a standalone module: include it inside
// the existing `core::lifecycle::tests` module with
// `include!("lifecycle/ownership_tests.rs");` placed before that
// module's closing brace. Inclusion (rather than a child `mod`) keeps
// the helpers defined there — `test_config`, `test_cookbook_config`,
// `spare_port`, `until`, `tcp_get`, `request`, `verifier_factory` —
// and the `super::*` imports in scope. Every item defined here is
// prefixed with `ownership`/`Ownership` so it cannot collide with the
// helpers or sinks already in that module.
//
// The real Cookbook worker is exercised over ephemeral loopback
// ports (`run_bind_loop` spawns it beside the auth/chat bind loop).
// Port holders are plain TCP listeners and the Docker checker is a
// fake: no Docker, live service or network beyond loopback is used.
// Every wait is bounded (`until` and the sink waits time out in 10 s;
// shutdown joins are wrapped in timeouts).

// ---- fakes and helpers -----------------------------------------------------

#[derive(Default)]
struct OwnershipTripleSink {
    events: Mutex<Vec<Ownership>>,
    changed: tokio::sync::Notify,
}

impl OwnershipSink for OwnershipTripleSink {
    fn set_core_ownership(&self, ownership: Ownership) {
        self.events.lock().unwrap().push(ownership);
        self.changed.notify_waiters();
    }
}

impl OwnershipTripleSink {
    fn ownership_snapshot(&self) -> Vec<Ownership> {
        self.events.lock().unwrap().clone()
    }

    fn ownership_last(&self) -> Ownership {
        *self
            .events
            .lock()
            .unwrap()
            .last()
            .expect("an ownership event")
    }

    /// Waits until a real sink delivery satisfies `pred` — the sink
    /// event itself is the observation, never a port state read ahead
    /// of the notify that publishes it.
    async fn ownership_wait_for<F: FnMut(&[Ownership]) -> bool>(
        &self,
        mut pred: F,
    ) -> Vec<Ownership> {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            let snap = self.ownership_snapshot();
            if pred(&snap) {
                return snap;
            }
            notified.await;
        }
    }
}

struct OwnershipChecker {
    auth: bool,
    chat: bool,
    cookbook: bool,
}

impl PortHolderChecker for OwnershipChecker {
    fn docker_holds<'a>(
        &'a self,
        service: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let held = match service {
            "auth" => self.auth,
            "chat" => self.chat,
            "cookbook" => self.cookbook,
            _ => false,
        };
        Box::pin(async move { held })
    }
}

/// One-shot gate on the first Cookbook docker check: signals that the
/// bind cycle is inside the check (its observation was captured
/// before the binds), then waits for the test to release it. Later
/// checks answer immediately.
struct OwnershipGateChecker {
    entered: Arc<AtomicBool>,
    release: Arc<tokio::sync::Notify>,
    armed: AtomicBool,
    cookbook_held: bool,
}

impl PortHolderChecker for OwnershipGateChecker {
    fn docker_holds<'a>(
        &'a self,
        service: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let entered = self.entered.clone();
        let release = self.release.clone();
        let held = self.cookbook_held;
        let gated = service == "cookbook" && self.armed.swap(false, AtomicOrdering::SeqCst);
        Box::pin(async move {
            if gated {
                entered.store(true, AtomicOrdering::SeqCst);
                release.notified().await;
            }
            held
        })
    }
}

fn ownership_handle_with_bind_retry(bind_retry: Duration) -> CoreHandle {
    CoreHandle::with_seams(
        Arc::new(|_, _| Box::pin(async { Err(()) })),
        verifier_factory(),
        Duration::from_millis(50),
        bind_retry,
    )
}

fn ownership_handle() -> CoreHandle {
    ownership_handle_with_bind_retry(Duration::from_millis(50))
}

fn ownership_cookbook_config(label: &str, service_key: &str) -> CoreConfig {
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "nexus-ownership-{label}-{}-{nanos}",
        std::process::id()
    ));
    let mut config = test_config(spare_port(), service_key);
    test_cookbook_config(&mut config, &root);
    config
}

fn ownership_spawn_bind_loop(
    handle: &CoreHandle,
    auth_port: u16,
    chat_port: u16,
    cookbook_ports: (u16, u16),
    checker: Arc<dyn PortHolderChecker>,
) -> tokio::task::JoinHandle<()> {
    let loop_handle = handle.clone();
    tokio::spawn(async move {
        loop_handle
            .run_bind_loop(auth_port, chat_port, cookbook_ports, checker)
            .await;
    })
}

async fn ownership_finish(handle: &CoreHandle, bind: tokio::task::JoinHandle<()>) {
    handle.stop();
    let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
    handle
        .shutdown_servers_bounded(Duration::from_secs(3))
        .await;
}

// ---- real-worker pair conflicts --------------------------------------------

#[tokio::test]
async fn cookbook_pair_conflict_does_not_stop_auth_or_chat() {
    // A stranger holds only the Cookbook HTTP port; the TLS leg gets
    // an ephemeral port. The Cookbook pair fails, but auth and chat —
    // a separate bind loop — bind, serve and keep their grants.
    let held_http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cookbook_http_port = held_http.local_addr().unwrap().port();
    let auth_port = spare_port();
    let chat_port = spare_port();

    let handle = ownership_handle();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    handle.apply_config(ownership_cookbook_config(
        "pair-conflict",
        "ownership-pair-key",
    ));
    let bind = ownership_spawn_bind_loop(
        &handle,
        auth_port,
        chat_port,
        (cookbook_http_port, 0),
        Arc::new(OwnershipChecker {
            auth: false,
            chat: false,
            cookbook: false,
        }),
    );

    until("cookbook HTTP port busy by a stranger", || {
        handle.cookbook_state() == CoreState::PortBusy { by_docker: false }
    })
    .await;
    let events = tokio::time::timeout(
        Duration::from_secs(10),
        sink.ownership_wait_for(|events| {
            events
                .last()
                .is_some_and(|ownership| ownership.auth && ownership.chat && !ownership.cookbook)
        }),
    )
    .await
    .expect("liveness: auth/chat grant never reached the sink");
    assert_eq!(
        events.last(),
        Some(&Ownership {
            auth: true,
            chat: true,
            cookbook: false,
        })
    );

    // Auth and chat genuinely serve; only the Cookbook grant is absent.
    let (status, body) = tcp_get(auth_port, "/api").await.expect("auth answers");
    assert_eq!(status, 200);
    assert!(body.contains("Hello from Auth"), "{body}");
    let (status, body) = tcp_get(chat_port, "/api").await.expect("chat answers");
    assert_eq!(status, 200);
    assert!(body.contains("Hello from Chat"), "{body}");
    assert_eq!(
        handle.cookbook_state(),
        CoreState::PortBusy { by_docker: false }
    );
    assert!(!sink.ownership_last().cookbook);

    ownership_finish(&handle, bind).await;
    drop(held_http);
}

#[tokio::test]
async fn cookbook_tls_port_held_by_stranger_is_foreign_and_never_forwarded() {
    // Both Cookbook ports are held at once. The checker would confirm
    // the HTTP holder as Docker's cookbook, but any holder of the TLS
    // port is foreign by construction (no legacy container ever
    // published it), and that verdict wins over the HTTP result: the
    // pair is PortBusy{by_docker:false} and never forwarded to.
    let held_http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cookbook_http_port = held_http.local_addr().unwrap().port();
    let held_tls = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cookbook_tls_port = held_tls.local_addr().unwrap().port();

    let handle = ownership_handle();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    handle.apply_config(ownership_cookbook_config(
        "tls-foreign",
        "ownership-tls-key",
    ));
    let bind = ownership_spawn_bind_loop(
        &handle,
        spare_port(),
        spare_port(),
        (cookbook_http_port, cookbook_tls_port),
        Arc::new(OwnershipChecker {
            auth: false,
            chat: false,
            cookbook: true,
        }),
    );

    until("cookbook pair foreign on the TLS holder", || {
        handle.cookbook_state() == CoreState::PortBusy { by_docker: false }
    })
    .await;
    let events = tokio::time::timeout(
        Duration::from_secs(10),
        sink.ownership_wait_for(|events| {
            events
                .last()
                .is_some_and(|ownership| ownership.auth && ownership.chat && !ownership.cookbook)
        }),
    )
    .await
    .expect("liveness: auth/chat grant never reached the sink");
    assert_eq!(
        events.last(),
        Some(&Ownership {
            auth: true,
            chat: true,
            cookbook: false,
        }),
        "the TLS foreign verdict overrides the Docker-confirmed HTTP holder"
    );
    assert_eq!(
        handle.cookbook_state(),
        CoreState::PortBusy { by_docker: false }
    );

    ownership_finish(&handle, bind).await;
    drop(held_http);
    drop(held_tls);
}

#[tokio::test]
async fn cookbook_docker_holder_gets_forwarding_only_after_fresh_observation() {
    // The legacy path: Docker's cookbook holds the HTTP port and the
    // checker confirms it in the same cycle that captured its
    // observation (the worker stamps the cycle before binding). That
    // fresh observation grants forwarding even though we do not own
    // the HTTP listener ourselves.
    let held_http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cookbook_http_port = held_http.local_addr().unwrap().port();

    let handle = ownership_handle();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    handle.apply_config(ownership_cookbook_config(
        "docker-fresh",
        "ownership-fresh-key",
    ));
    let bind = ownership_spawn_bind_loop(
        &handle,
        spare_port(),
        spare_port(),
        (cookbook_http_port, 0),
        Arc::new(OwnershipChecker {
            auth: false,
            chat: false,
            cookbook: true,
        }),
    );

    until("cookbook HTTP port busy by Docker", || {
        handle.cookbook_state() == CoreState::PortBusy { by_docker: true }
    })
    .await;
    let events = tokio::time::timeout(
        Duration::from_secs(10),
        sink.ownership_wait_for(|events| {
            events
                .last()
                .is_some_and(|ownership| ownership.auth && ownership.chat && ownership.cookbook)
        }),
    )
    .await
    .expect("liveness: fresh Docker observation never granted");
    assert_eq!(
        events.last(),
        Some(&Ownership {
            auth: true,
            chat: true,
            cookbook: true,
        })
    );

    ownership_finish(&handle, bind).await;
    drop(held_http);
}

// ---- stale observation (real worker, gated checker) -------------------------

#[tokio::test]
async fn stale_observation_cannot_restore_cookbook_grant() {
    // The worker captures its observation before the bind attempts,
    // then pauses inside the docker check. Retirement begins in that
    // interval (bumping the epoch), so when the check completes with
    // "Docker holds it", the observation it publishes is stale: the
    // state says by_docker:true but no grant follows — not while the
    // guard is held, and not after it drops. Only the next fresh
    // cycle (which begins after the longer bind retry) may grant.
    let held_http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cookbook_http_port = held_http.local_addr().unwrap().port();

    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::new(OwnershipGateChecker {
        entered: entered.clone(),
        release: release.clone(),
        armed: AtomicBool::new(true),
        cookbook_held: true,
    });
    let checker: Arc<dyn PortHolderChecker> = gate;

    let handle = ownership_handle_with_bind_retry(Duration::from_millis(500));
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    handle.apply_config(ownership_cookbook_config(
        "stale-observation",
        "ownership-stale-key",
    ));
    let bind = ownership_spawn_bind_loop(
        &handle,
        spare_port(),
        spare_port(),
        (cookbook_http_port, 0),
        checker,
    );

    until("cookbook docker check entered", || {
        entered.load(AtomicOrdering::SeqCst)
    })
    .await;
    let guard = handle
        .try_begin_retirement()
        .expect("retirement guard acquired");
    assert!(
        !sink.ownership_last().cookbook,
        "retirement revokes the cookbook grant at once"
    );

    let before_release = sink.ownership_snapshot().len();
    release.notify_one();
    until("stale cookbook Docker state published", || {
        handle.cookbook_state() == CoreState::PortBusy { by_docker: true }
    })
    .await;
    let events = tokio::time::timeout(
        Duration::from_secs(10),
        sink.ownership_wait_for(move |events| events.len() > before_release),
    )
    .await
    .expect("liveness: stale publication never reached the sink");
    assert!(
        !events.last().expect("stale event").cookbook,
        "a pre-retirement observation granted while retiring"
    );
    assert_eq!(
        handle.cookbook_state(),
        CoreState::PortBusy { by_docker: true },
        "the state is Docker-confirmed; only the grant is stale-suppressed"
    );

    drop(guard);
    assert!(
        !sink.ownership_last().cookbook,
        "guard drop re-granted from the stale observation"
    );

    // A fresh post-retirement cycle re-checks and may grant again.
    let events = tokio::time::timeout(
        Duration::from_secs(10),
        sink.ownership_wait_for(|events| events.last().is_some_and(|ownership| ownership.cookbook)),
    )
    .await
    .expect("liveness: fresh post-retirement confirmation never granted");
    assert!(events.last().expect("fresh grant").cookbook);

    ownership_finish(&handle, bind).await;
    drop(held_http);
}

// ---- publication-level rules (no worker) ------------------------------------

#[test]
fn retirement_revokes_cookbook_grant_and_stop_revokes_all_three() {
    let handle = ownership_handle();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());

    // All three legacy (Docker-confirmed) on one fresh observation.
    let obs = handle.current_observation();
    handle.publish_states(
        CoreState::PortBusy { by_docker: true },
        obs,
        CoreState::PortBusy { by_docker: true },
        obs,
        CoreState::PortBusy { by_docker: true },
        obs,
    );
    assert_eq!(
        sink.ownership_last(),
        Ownership {
            auth: true,
            chat: true,
            cookbook: true,
        }
    );

    // Retirement suspends every legacy grant, Cookbook included, and
    // is single-flight.
    let guard = handle
        .try_begin_retirement()
        .expect("first retirement acquires the guard");
    assert!(handle.try_begin_retirement().is_none());
    assert_eq!(sink.ownership_last(), Ownership::default());

    // Even a freshly stamped observation cannot re-grant while held.
    let obs_retiring = handle.current_observation();
    handle.publish_states(
        CoreState::PortBusy { by_docker: true },
        obs_retiring,
        CoreState::PortBusy { by_docker: true },
        obs_retiring,
        CoreState::PortBusy { by_docker: true },
        obs_retiring,
    );
    assert_eq!(
        sink.ownership_last(),
        Ownership::default(),
        "no legacy re-grant while retiring"
    );

    // Guard drop ends retirement without re-granting from the
    // observation captured during it; a fresh one grants again.
    drop(guard);
    assert_eq!(
        sink.ownership_last(),
        Ownership::default(),
        "guard drop re-granted a stale legacy observation"
    );
    let fresh = handle.current_observation();
    handle.publish_states(
        CoreState::PortBusy { by_docker: true },
        fresh,
        CoreState::PortBusy { by_docker: true },
        fresh,
        CoreState::PortBusy { by_docker: true },
        fresh,
    );
    assert_eq!(
        sink.ownership_last(),
        Ownership {
            auth: true,
            chat: true,
            cookbook: true,
        },
        "fresh post-retirement observation did not re-grant"
    );

    // Stop revokes all three permanently: not even a Listening
    // publication afterwards may reauthorize anything.
    handle.stop();
    assert_eq!(sink.ownership_last(), Ownership::default());
    let after_stop = handle.current_observation();
    handle.publish_states(
        CoreState::Listening,
        after_stop,
        CoreState::Listening,
        after_stop,
        CoreState::Listening,
        after_stop,
    );
    assert_eq!(
        sink.ownership_last(),
        Ownership::default(),
        "a post-stop publication reauthorized forwarding"
    );
}

#[test]
fn ownership_snapshot_is_one_coherent_struct_for_all_three_services() {
    // Each publication delivers exactly one Ownership struct carrying
    // all three services' effective grants as of that single step —
    // never a sequence of per-service updates a reader could observe
    // half-applied.
    let handle = ownership_handle();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    let initial = sink.ownership_snapshot().len();

    let obs = handle.current_observation();
    handle.publish_states(
        CoreState::PortBusy { by_docker: false },
        obs,
        CoreState::Listening,
        obs,
        CoreState::PortBusy { by_docker: true },
        obs,
    );
    let events = sink.ownership_snapshot();
    assert_eq!(events.len(), initial + 1, "one snapshot per publication");
    assert_eq!(
        events.last(),
        Some(&Ownership {
            auth: false,
            chat: true,
            cookbook: true,
        })
    );

    handle.publish_states(
        CoreState::PortBusy { by_docker: true },
        obs,
        CoreState::PortBusy { by_docker: false },
        obs,
        CoreState::Listening,
        obs,
    );
    let events = sink.ownership_snapshot();
    assert_eq!(events.len(), initial + 2, "one snapshot per publication");
    assert_eq!(
        events.last(),
        Some(&Ownership {
            auth: true,
            chat: false,
            cookbook: true,
        })
    );
}

// ---- degraded router ---------------------------------------------------------

#[tokio::test]
async fn degraded_cookbook_health_matches_case_100() {
    // With no configuration installed, the Cookbook dispatch slot is
    // empty and the degraded router answers GET /api with the exact
    // case-100 body shape — `msg`, not the auth/chat `message` key —
    // and refuses everything else before any body is read.
    let handle = CoreHandle::new();
    assert_eq!(
        Kind::Cookbook.api_body(),
        serde_json::json!({"msg":"cookbook"})
    );

    let response = dispatch(
        &handle.inner.slots,
        Kind::Cookbook,
        request(Method::GET, "/api", &[], ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let parsed: serde_json::Value =
        serde_json::from_slice(&bytes).expect("degraded /api body is JSON");
    assert_eq!(parsed, serde_json::json!({"msg":"cookbook"}));
    assert!(
        parsed.get("message").is_none(),
        "cookbook health must not use the auth/chat message key: {parsed}"
    );

    let response = dispatch(
        &handle.inner.slots,
        Kind::Cookbook,
        request(Method::GET, "/cached", &[], ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}
