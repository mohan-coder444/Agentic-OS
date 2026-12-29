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
// Port holders are plain TCP listeners: no live service or network
// beyond loopback is used.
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
    let mut config = test_config(service_key);
    test_cookbook_config(&mut config, &root);
    config
}

fn ownership_spawn_bind_loop(
    handle: &CoreHandle,
    auth_port: u16,
    chat_port: u16,
    cookbook_ports: (u16, u16),
) -> tokio::task::JoinHandle<()> {
    let loop_handle = handle.clone();
    tokio::spawn(async move {
        loop_handle
            .run_bind_loop(auth_port, chat_port, cookbook_ports)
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
    );

    until("cookbook HTTP port busy by a stranger", || {
        handle.cookbook_state() == CoreState::PortBusy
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
        CoreState::PortBusy
    );
    assert!(!sink.ownership_last().cookbook);

    ownership_finish(&handle, bind).await;
    drop(held_http);
}

#[tokio::test]
async fn cookbook_tls_port_held_by_stranger_is_foreign_and_never_forwarded() {
    // Both Cookbook ports are held at once: the pair is PortBusy and
    // never forwarded to, while auth and chat are unaffected.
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
    );

    until("cookbook pair foreign on the TLS holder", || {
        handle.cookbook_state() == CoreState::PortBusy
    })
    .await;
    // Both are busy: the HTTP port is the one named.
    assert_eq!(
        handle.cookbook_listener().busy_port,
        Some(cookbook_http_port)
    );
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
    assert_eq!(
        handle.cookbook_state(),
        CoreState::PortBusy
    );

    ownership_finish(&handle, bind).await;
    drop(held_http);
    drop(held_tls);
}

// Defect: a selected Cookbook whose worker has not decided yet reads as failed,
// so the start screen warns about a Cookbook that is still starting.
#[tokio::test]
async fn a_selected_cookbook_is_starting_until_its_worker_decides() {
    let starting = CookbookListener::from(CoreState::Starting);
    let failed = CookbookListener::from(CoreState::Failed);
    let handle = ownership_handle();
    let config = ownership_cookbook_config("pending", "pending-key");
    handle.apply_config(config.clone());
    assert_eq!(handle.cookbook_listener(), starting);
    assert!(!handle.cookbook_owned());

    // An earlier selection's port must not survive into the next one.
    handle.publish_cookbook_for(
        handle.generation(),
        CookbookListener {
            state: CoreState::PortBusy,
            busy_port: Some(1),
        },
    );
    handle.apply_config(config.clone());
    assert_eq!(handle.cookbook_listener(), starting);

    handle.publish_cookbook_for(handle.generation(), CoreState::Failed);
    assert_eq!(handle.cookbook_listener(), failed, "a final failure");

    let mut without = config.clone();
    without.cookbook = None;
    handle.apply_config(without);
    assert_eq!(handle.cookbook_listener(), failed, "no Cookbook");
    handle.clear();
    assert_eq!(handle.cookbook_listener(), failed, "no folder");

    // A worker that has ended never decides, so nothing is starting.
    handle.start_cookbook_worker((0, 0));
    handle.inner.stop.store(true, Ordering::SeqCst);
    until("the Cookbook worker ends", || {
        handle
            .inner
            .cookbook_worker
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
    })
    .await;
    handle.apply_config(config);
    assert_eq!(handle.cookbook_listener(), failed, "no worker");
    handle.stop();
}

// ---- publication-level rules (no worker) ------------------------------------

#[tokio::test]
async fn busy_port_is_never_forwarded_and_rebinds_when_free() {
    let auth_port = spare_port();
    let chat_port = spare_port();
    let cookbook_port = spare_port();
    let held: Vec<_> = [auth_port, chat_port, cookbook_port]
        .into_iter()
        .map(|port| std::net::TcpListener::bind(("127.0.0.1", port)).unwrap())
        .collect();
    let tls_port = spare_port();
    let tls_held = std::net::TcpListener::bind(("127.0.0.1", tls_port)).unwrap();

    let handle = ownership_handle();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    handle.apply_config(ownership_cookbook_config(
        "busy-rebind",
        "ownership-busy-key",
    ));
    let bind = ownership_spawn_bind_loop(&handle, auth_port, chat_port, (cookbook_port, tls_port));

    until("all three ports busy", || {
        handle.auth_state() == CoreState::PortBusy
            && handle.chat_state() == CoreState::PortBusy
            && handle.cookbook_state() == CoreState::PortBusy
    })
    .await;
    assert!(
        sink.ownership_snapshot()
            .iter()
            .all(|ownership| *ownership == Ownership::default()),
        "a port held by another program was forwarded to"
    );

    assert_eq!(handle.cookbook_listener().busy_port, Some(cookbook_port));

    drop(held);
    let auth_and_chat = Ownership {
        auth: true,
        chat: true,
        cookbook: false,
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        sink.ownership_wait_for(|events| events.last() == Some(&auth_and_chat)),
    )
    .await
    .expect("auth and chat were not rebound");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(handle.cookbook_state(), CoreState::PortBusy);
    assert_eq!(handle.cookbook_listener().busy_port, Some(tls_port));
    assert!(
        sink.ownership_snapshot()
            .iter()
            .all(|ownership| !ownership.cookbook),
        "the cookbook was forwarded while its TLS port was held"
    );

    drop(tls_held);
    let all = Ownership {
        auth: true,
        chat: true,
        cookbook: true,
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        sink.ownership_wait_for(|events| events.last() == Some(&all)),
    )
    .await
    .expect("freed ports were never rebound");
    let (status, body) = tcp_get(auth_port, "/api").await.expect("auth answers");
    assert_eq!(status, 200);
    assert!(body.contains("Hello from Auth"), "{body}");
    let (status, body) = tcp_get(chat_port, "/api").await.expect("chat answers");
    assert_eq!(status, 200);
    assert!(body.contains("Hello from Chat"), "{body}");

    ownership_finish(&handle, bind).await;
}

// ---- publication-level rules (no worker) ------------------------------------

#[test]
fn the_retirement_slot_is_single_flight_and_stop_revokes_all_three() {
    let handle = ownership_handle();
    let sink = Arc::new(OwnershipTripleSink::default());
    handle.set_ownership_sink(sink.clone());
    let all = Ownership {
        auth: true,
        chat: true,
        cookbook: true,
    };
    let publish_all = || {
        handle.publish_states(
            CoreState::Listening,
            CoreState::Listening,
            CoreState::Listening,
        )
    };

    publish_all();
    assert_eq!(sink.ownership_last(), all);

    // One Start at a time, and it leaves our own grants alone.
    let slot = handle.try_begin_retirement().expect("first Start takes the slot");
    assert!(handle.try_begin_retirement().is_none());
    assert_eq!(sink.ownership_last(), all);
    drop(slot);
    assert!(handle.try_begin_retirement().is_some());

    // Stop revokes all three permanently: not even a Listening
    // publication afterwards may reauthorize anything.
    handle.stop();
    assert_eq!(sink.ownership_last(), Ownership::default());
    publish_all();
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

    handle.publish_states(
        CoreState::PortBusy,
        CoreState::Listening,
        CoreState::Listening,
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
        CoreState::Listening,
        CoreState::PortBusy,
        CoreState::Listening,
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
