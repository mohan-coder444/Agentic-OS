// Stage 5 Task 2: the vector listener (8007) in the core lifecycle.
//
// This file is a fragment, not a standalone module: include it inside the
// existing `core::lifecycle::tests` module with
// `include!("lifecycle/vectors_tests.rs");`. It uses the helpers defined
// there (`test_config`, `spare_port`, `until`, `verifier_factory`,
// `Script`). Every item here is prefixed `vectors_`. Stores
// live in temporary directories; no profile folder is touched.

use super::super::vectors::VectorStore;
use super::super::vectors::tests::TestDir;

const VECTORS_KEY: &str = "vectors-test-key";
const VECTORS_COUNT: &str = "/vectors/cortex_docs/count?userId=u1";

fn vectors_handle() -> CoreHandle {
    CoreHandle::with_seams(
        Script::new(vec![]).connector(),
        verifier_factory(),
        Duration::from_millis(50),
        Duration::from_millis(100),
    )
}

fn vectors_store(dir: &TestDir) -> Arc<VectorStore> {
    Arc::new(VectorStore::open(dir.path(), "cortex_docs").expect("open store"))
}

async fn vectors_get(host: &str, port: u16, path: &str, key: Option<&str>) -> Option<(u16, String)> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await
    .ok()?
    .ok()?;
    let key_header = key
        .map(|key| format!("x-nexus-service-key: {key}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\n{key_header}Connection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut bytes))
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status = head.split_whitespace().nth(1)?.parse().ok()?;
    Some((status, body.to_string()))
}

#[tokio::test]
async fn listens_on_both_loopbacks_only() {
    let dir = TestDir::new("lifecycle-both");
    let port = spare_port();
    let handle = vectors_handle();
    handle.apply_config(test_config(1, VECTORS_KEY));
    handle.start_vectors(port, vectors_store(&dir));
    until("vectors listening", || {
        handle.vectors_state() == CoreState::Listening
    })
    .await;

    for host in ["127.0.0.1", "::1"] {
        let (status, body) = vectors_get(host, port, VECTORS_COUNT, Some(VECTORS_KEY))
            .await
            .unwrap_or_else(|| panic!("vectors answers on {host}"));
        assert_eq!(status, 200, "{host}");
        assert_eq!(body.trim(), r#"{"count":0}"#, "{host}");
        let (status, _) = vectors_get(host, port, VECTORS_COUNT, None)
            .await
            .expect("unkeyed answers");
        assert_eq!(status, 403, "{host} without the key");
    }

    // Nothing answers on the machine's own non-loopback address. Skipped
    // when the machine has no outbound route to learn that address from.
    let own_address = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| socket.connect("192.0.2.1:9").map(|_| socket))
        .and_then(|socket| socket.local_addr())
        .ok()
        .map(|address| address.ip())
        .filter(|address| !address.is_loopback() && !address.is_unspecified());
    if let Some(address) = own_address {
        let address = address.to_string();
        assert!(
            vectors_get(&address, port, VECTORS_COUNT, Some(VECTORS_KEY))
                .await
                .is_none(),
            "vectors must not answer on {address}"
        );
    }

    handle.stop();
    handle.shutdown_servers_bounded(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn vectors_refuse_until_a_folder_is_configured_and_again_after_clear() {
    let dir = TestDir::new("lifecycle-config");
    let port = spare_port();
    let handle = vectors_handle();
    handle.start_vectors(port, vectors_store(&dir));
    until("vectors listening", || {
        handle.vectors_state() == CoreState::Listening
    })
    .await;

    let (status, body) = vectors_get("127.0.0.1", port, "/api", None)
        .await
        .expect("api answers");
    assert_eq!(status, 200);
    assert!(body.contains("vectors"), "{body}");
    let (status, _) = vectors_get("127.0.0.1", port, VECTORS_COUNT, Some(VECTORS_KEY))
        .await
        .expect("answers");
    assert_eq!(status, 403, "no key is configured yet");

    handle.apply_config(test_config(1, VECTORS_KEY));
    let (status, _) = vectors_get("127.0.0.1", port, VECTORS_COUNT, Some(VECTORS_KEY))
        .await
        .expect("answers");
    assert_eq!(status, 200);
    let (status, _) = vectors_get("127.0.0.1", port, VECTORS_COUNT, Some("other-key"))
        .await
        .expect("answers");
    assert_eq!(status, 403);

    handle.clear();
    let (status, _) = vectors_get("127.0.0.1", port, VECTORS_COUNT, Some(VECTORS_KEY))
        .await
        .expect("answers");
    assert_eq!(status, 403, "the previous folder's key no longer works");

    handle.stop();
    handle.shutdown_servers_bounded(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn a_busy_vectors_port_is_reported_then_recovers() {
    let dir = TestDir::new("lifecycle-busy");
    let port = spare_port();
    let occupier = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let handle = vectors_handle();
    handle.apply_config(test_config(1, VECTORS_KEY));
    handle.start_vectors(port, vectors_store(&dir));
    until("vectors busy", || {
        handle.vectors_state() == CoreState::PortBusy { by_docker: false }
    })
    .await;

    drop(occupier);
    until("vectors listening", || {
        handle.vectors_state() == CoreState::Listening
    })
    .await;
    let (status, _) = vectors_get("127.0.0.1", port, VECTORS_COUNT, Some(VECTORS_KEY))
        .await
        .expect("answers");
    assert_eq!(status, 200);

    handle.stop();
    handle.shutdown_servers_bounded(Duration::from_secs(5)).await;
    assert!(
        vectors_get("127.0.0.1", port, "/api", None).await.is_none(),
        "shutdown releases the port"
    );
}
