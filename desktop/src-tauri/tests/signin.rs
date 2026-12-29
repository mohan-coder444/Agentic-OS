// Browser sign-in handoff and gateway session identity (Task 3).
//
// The state-machine cases port desktop/browser-sign-in.test.mjs. The HTTP
// cases talk real HTTP/1.1 over a real socket so a case can send exactly the
// headers it means to test, duplicates included.

use std::collections::HashMap;
use std::future::{Future, pending};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_desktop::policy::{APP_DOCUMENT, APP_ORIGIN, Leases, MAIN, WindowLease};
use nexus_desktop::server::{Assets, Callback, SIGN_IN_CALLBACK, serve_on};
use nexus_desktop::session::{SESSION_TIMEOUT, owner_from_response, resolve_owner_at};
use nexus_desktop::signin::{
    BrowserHost, BrowserLauncher, LaunchError, Outcome, SignIn, browser_target, chrome_candidates,
    open_sign_in_browser,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;

const TOKEN: &str = "testheader.testclaims.testsignature";

// --- owners and fake launcher ----------------------------------------------

fn make_owner(leases: &Leases) -> WindowLease {
    leases.begin_document();
    let secret = leases.claim(MAIN, APP_DOCUMENT).expect("claim");
    leases.check(MAIN, APP_DOCUMENT, &secret).expect("check")
}

#[derive(Clone, Default)]
enum Mode {
    #[default]
    Succeed,
    Fail,
    Hang,
    FirstFailAfterRelease {
        started: Arc<Notify>,
        release: Arc<Notify>,
    },
}

#[derive(Clone, Default)]
struct FakeLauncher {
    urls: Arc<Mutex<Vec<String>>>,
    calls: Arc<AtomicUsize>,
    mode: Arc<Mutex<Mode>>,
}

impl FakeLauncher {
    fn new(mode: Mode) -> Self {
        Self {
            mode: Arc::new(Mutex::new(mode)),
            ..Self::default()
        }
    }

    fn last_url(&self) -> Option<String> {
        self.urls.lock().unwrap().last().cloned()
    }

    async fn wait_url(&self) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(url) = self.last_url() {
                    // Only return once the latest call has been recorded; the
                    // urls vec grows by exactly one per launch.
                    let count = self.calls.load(Ordering::SeqCst);
                    if self.urls.lock().unwrap().len() >= count && count > 0 {
                        return url;
                    }
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the launcher was called")
    }
}

impl BrowserLauncher for FakeLauncher {
    fn open(
        &self,
        url: String,
        _is_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<(), LaunchError>> + Send>> {
        let urls = self.urls.clone();
        let calls = self.calls.clone();
        let mode = self.mode.lock().unwrap().clone();
        Box::pin(async move {
            urls.lock().unwrap().push(url);
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            match mode {
                Mode::Succeed => Ok(()),
                Mode::Fail => Err(LaunchError),
                Mode::Hang => {
                    pending::<()>().await;
                    Ok(())
                }
                Mode::FirstFailAfterRelease { started, release } => {
                    if call == 1 {
                        started.notify_one();
                        release.notified().await;
                        Err(LaunchError)
                    } else {
                        Err(LaunchError)
                    }
                }
            }
        })
    }
}

fn state_of(url: &str) -> String {
    url.rsplit('#').next().expect("fragment").to_string()
}

fn is_state(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn finish<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the sign-in resolves promptly")
        .expect("task")
}

// --- state machine ----------------------------------------------------------

#[tokio::test]
async fn a_fragment_is_consumed_once_only_for_the_pending_sign_in() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let launcher = FakeLauncher::default();
    let sign_in = SignIn::with_launcher(4321, Duration::from_secs(180), Arc::new(launcher.clone()));

    let pending = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(owner).await }
    });
    let url = launcher.wait_url().await;
    assert!(
        url.starts_with("http://localhost:4321/desktop-sign-in.html#"),
        "{url}"
    );
    assert!(!url.contains('?'), "no query: {url}");
    let state = state_of(&url);
    assert!(is_state(&state), "43 base64url chars: {state}");

    let wrong = format!(
        "{}{}",
        if state.starts_with('A') { "B" } else { "A" },
        &state[1..]
    );
    assert!(!sign_in.complete(&serde_json::json!({ "state": wrong, "idToken": TOKEN })));
    assert!(!sign_in.complete(&serde_json::json!({ "state": state, "idToken": "" })));
    assert!(sign_in.complete(&serde_json::json!({ "state": state, "idToken": TOKEN })));
    // A replay with the same capability finds no pending attempt.
    assert!(!sign_in.complete(&serde_json::json!({ "state": state, "idToken": TOKEN })));
    assert_eq!(finish(pending).await, Outcome::success(TOKEN));
}

#[tokio::test]
async fn a_replacement_invalidates_the_old_state_and_cancel_only_affects_its_owner() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let launcher = FakeLauncher::default();
    let sign_in = SignIn::with_launcher(4321, Duration::from_secs(180), Arc::new(launcher.clone()));

    let task_owner = owner.clone();
    let first = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(task_owner).await }
    });
    let stale = state_of(&launcher.wait_url().await);

    let next_owner = make_owner(&leases);
    let task_next_owner = next_owner.clone();
    let second = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(task_next_owner).await }
    });
    // Wait for the second launch to be recorded.
    let state = loop {
        let url = launcher.last_url().expect("second url");
        let candidate = state_of(&url);
        if candidate != stale {
            break candidate;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    };
    assert_eq!(finish(first).await, Outcome::failure("cancelled"));
    assert!(!sign_in.complete(&serde_json::json!({ "state": stale, "idToken": TOKEN })));
    assert!(
        !sign_in.cancel(&owner),
        "the old owner cannot cancel the new attempt"
    );
    assert!(sign_in.cancel(&next_owner));
    assert!(!sign_in.complete(&serde_json::json!({ "state": state, "idToken": TOKEN })));
    assert_eq!(finish(second).await, Outcome::failure("cancelled"));
}

#[tokio::test]
async fn a_callback_is_refused_once_the_initiating_document_is_gone() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let launcher = FakeLauncher::default();
    let sign_in = SignIn::with_launcher(4321, Duration::from_secs(180), Arc::new(launcher.clone()));

    let pending = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(owner).await }
    });
    let state = state_of(&launcher.wait_url().await);
    // A reload/navigation replaces the document: the owner lease goes stale.
    leases.begin_document();
    assert!(!sign_in.complete(&serde_json::json!({ "state": state, "idToken": TOKEN })));
    assert_eq!(finish(pending).await, Outcome::failure("cancelled"));
}

#[tokio::test]
async fn native_lifecycle_cancels_a_pending_attempt() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let launcher = FakeLauncher::default();
    let sign_in = SignIn::with_launcher(4321, Duration::from_secs(180), Arc::new(launcher.clone()));

    let pending = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(owner).await }
    });
    let state = state_of(&launcher.wait_url().await);
    assert!(sign_in.cancel_current());
    assert_eq!(finish(pending).await, Outcome::failure("cancelled"));
    assert!(!sign_in.complete(&serde_json::json!({ "state": state, "idToken": TOKEN })));
    assert!(!sign_in.cancel_current(), "nothing left to cancel");
}

#[tokio::test]
async fn expiry_resolves_even_when_the_browser_launch_never_returns() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let launcher = FakeLauncher::default();
    let sign_in =
        SignIn::with_launcher(4321, Duration::from_millis(25), Arc::new(launcher.clone()));

    let task_owner = owner.clone();
    let pending = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(task_owner).await }
    });
    let stale = state_of(&launcher.wait_url().await);
    assert_eq!(finish(pending).await, Outcome::failure("expired"));
    assert!(!sign_in.complete(&serde_json::json!({ "state": stale, "idToken": TOKEN })));

    let hanging = FakeLauncher::new(Mode::Hang);
    let sign_in = SignIn::with_launcher(4321, Duration::from_millis(25), Arc::new(hanging.clone()));
    let pending = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(owner).await }
    });
    hanging.wait_url().await;
    assert_eq!(finish(pending).await, Outcome::failure("expired"));
}

#[tokio::test]
async fn browser_launch_failures_are_generic_and_cannot_cancel_a_newer_attempt() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let launcher = FakeLauncher::new(Mode::FirstFailAfterRelease {
        started: started.clone(),
        release: release.clone(),
    });
    let sign_in = SignIn::with_launcher(4321, Duration::from_secs(180), Arc::new(launcher.clone()));

    let first_owner = owner.clone();
    let first = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(first_owner).await }
    });
    started.notified().await;
    let second_owner = owner.clone();
    let second = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(second_owner).await }
    });
    release.notify_one();
    assert_eq!(finish(first).await, Outcome::failure("cancelled"));
    assert_eq!(
        finish(second).await,
        Outcome::failure("browser-unavailable")
    );
}

#[tokio::test]
async fn a_plain_launch_failure_is_browser_unavailable() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let sign_in = SignIn::with_launcher(
        4321,
        Duration::from_secs(180),
        Arc::new(FakeLauncher::new(Mode::Fail)),
    );
    let pending = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(owner).await }
    });
    assert_eq!(
        finish(pending).await,
        Outcome::failure("browser-unavailable")
    );
}

#[tokio::test]
async fn malformed_handoffs_leave_the_attempt_pending() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let launcher = FakeLauncher::default();
    let sign_in = SignIn::with_launcher(4321, Duration::from_secs(180), Arc::new(launcher.clone()));

    let pending = tokio::spawn({
        let sign_in = sign_in.clone();
        async move { sign_in.start(owner).await }
    });
    let state = state_of(&launcher.wait_url().await);

    let token_8193 = format!("{}.b.c", "a".repeat(8189));
    assert_eq!(token_8193.len(), 8193);
    let wrong_state = "A".repeat(43);
    for payload in [
        serde_json::json!({ "state": state, "idToken": TOKEN, "extra": 1 }),
        serde_json::json!({ "state": state }),
        serde_json::json!({ "idToken": TOKEN }),
        serde_json::json!({ "state": state, "other": TOKEN }),
        serde_json::json!({ "state": 43, "idToken": TOKEN }),
        serde_json::json!({ "state": state, "idToken": 7 }),
        serde_json::json!({ "state": wrong_state, "idToken": TOKEN }),
        serde_json::json!({ "state": "short", "idToken": TOKEN }),
        serde_json::json!({ "state": state, "idToken": token_8193 }),
        serde_json::json!({ "state": state, "idToken": "aaa.bbb" }),
        serde_json::json!({ "state": state, "idToken": "aaa..ccc" }),
        serde_json::json!({ "state": state, "idToken": ".bbb.ccc" }),
        serde_json::json!({ "state": state, "idToken": "aaa.bbb.ccc!" }),
        serde_json::json!(["state", "idToken"]),
        serde_json::json!("text"),
    ] {
        assert!(
            !sign_in.complete(&payload),
            "rejected and still pending: {payload}"
        );
    }
    assert!(sign_in.complete(&serde_json::json!({ "state": state, "idToken": TOKEN })));
    assert_eq!(finish(pending).await, Outcome::success(TOKEN));
}

#[tokio::test]
async fn complete_and_cancel_without_an_attempt_are_false() {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let sign_in = SignIn::with_launcher(
        4321,
        Duration::from_secs(180),
        Arc::new(FakeLauncher::default()),
    );
    assert!(!sign_in.complete(&serde_json::json!({ "state": "A".repeat(43), "idToken": TOKEN })));
    assert!(!sign_in.cancel(&owner));
    assert!(!sign_in.cancel_current());
}

#[test]
fn outcome_serializes_to_the_rc3_shape() {
    assert_eq!(
        serde_json::to_value(Outcome::success(TOKEN)).unwrap(),
        serde_json::json!({ "ok": true, "idToken": TOKEN })
    );
    assert_eq!(
        serde_json::to_value(Outcome::failure("expired")).unwrap(),
        serde_json::json!({ "ok": false, "code": "expired" })
    );
}

// --- Chrome selection --------------------------------------------------------

fn chrome_path(root: &str) -> PathBuf {
    Path::new(root)
        .join("Google")
        .join("Chrome")
        .join("Application")
        .join("chrome.exe")
}

#[test]
fn chrome_candidates_skip_non_drive_roots_and_deduplicate() {
    let candidates = chrome_candidates(&[
        Some("C:\\Program Files".to_string()),
        Some(".\\relative".to_string()),
        Some("C:\\Program Files".to_string()),
        Some("\\\\server\\share".to_string()),
        Some("C:relative".to_string()),
        None,
        Some("D:/Apps".to_string()),
    ]);
    assert_eq!(
        candidates,
        vec![chrome_path("C:\\Program Files"), chrome_path("D:/Apps")]
    );
}

#[test]
fn windows_chrome_receives_one_fixed_loopback_url_without_a_shell() {
    let state = "X".repeat(43);
    let url = format!("http://localhost:4321/desktop-sign-in.html#{state}");
    let chrome = chrome_path("C:\\Program Files");
    let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let roots = vec![
        Some("C:\\Program Files".to_string()),
        None,
        Some(".\\relative".to_string()),
    ];
    let always_current = || true;
    let is_chrome = |path: &Path| path == chrome;
    let recorded_default = calls.clone();
    let open_default = move |target: &str| -> Result<(), LaunchError> {
        recorded_default
            .lock()
            .unwrap()
            .push(vec![target.to_string()]);
        Ok(())
    };

    let recorded = calls.clone();
    let launch = move |exe: &Path, arg: &str| -> Result<(), LaunchError> {
        recorded
            .lock()
            .unwrap()
            .push(vec![exe.display().to_string(), arg.to_string()]);
        Ok(())
    };
    let host = BrowserHost {
        try_chrome: true,
        roots: &roots,
        is_file: &is_chrome,
        launch_chrome: &launch,
        open_default: &open_default,
    };
    let result = open_sign_in_browser(&url, 4321, &always_current, &host);
    assert_eq!(result, Ok(()));
    assert_eq!(
        *calls.lock().unwrap(),
        vec![vec![chrome.display().to_string(), url.clone()]]
    );

    // A Chrome that will not launch falls back to the default browser.
    calls.lock().unwrap().clear();
    let launch = |_: &Path, _: &str| Err(LaunchError);
    let host = BrowserHost {
        try_chrome: true,
        roots: &roots,
        is_file: &is_chrome,
        launch_chrome: &launch,
        open_default: &open_default,
    };
    let result = open_sign_in_browser(&url, 4321, &always_current, &host);
    assert_eq!(result, Ok(()));
    assert_eq!(*calls.lock().unwrap(), vec![vec![url.clone()]]);

    // No trusted Chrome at all also falls back.
    calls.lock().unwrap().clear();
    let no_file = |_: &Path| false;
    let launch =
        |_: &Path, _: &str| -> Result<(), LaunchError> { panic!("chrome must not launch") };
    let host = BrowserHost {
        try_chrome: true,
        roots: &roots,
        is_file: &no_file,
        launch_chrome: &launch,
        open_default: &open_default,
    };
    let result = open_sign_in_browser(&url, 4321, &always_current, &host);
    assert_eq!(result, Ok(()));
    assert_eq!(*calls.lock().unwrap(), vec![vec![url.clone()]]);

    // Off-Windows the trusted roots are not consulted.
    calls.lock().unwrap().clear();
    let probe = |_: &Path| -> bool { panic!("chrome must not be probed") };
    let launch =
        |_: &Path, _: &str| -> Result<(), LaunchError> { panic!("chrome must not launch") };
    let host = BrowserHost {
        try_chrome: false,
        roots: &roots,
        is_file: &probe,
        launch_chrome: &launch,
        open_default: &open_default,
    };
    let result = open_sign_in_browser(&url, 4321, &always_current, &host);
    assert_eq!(result, Ok(()));
    assert_eq!(*calls.lock().unwrap(), vec![vec![url.clone()]]);

    // Anything but the generated loopback URL is refused before any launch.
    let invalid = format!("{url}?invalid");
    let launch = |_: &Path, _: &str| -> Result<(), LaunchError> { panic!("must not launch") };
    let host = BrowserHost {
        try_chrome: true,
        roots: &roots,
        is_file: &is_chrome,
        launch_chrome: &launch,
        open_default: &open_default,
    };
    assert_eq!(
        open_sign_in_browser(&invalid, 4321, &always_current, &host),
        Err(LaunchError)
    );
    assert_eq!(*calls.lock().unwrap(), vec![vec![url.clone()]]);

    // A stale attempt launches nothing.
    calls.lock().unwrap().clear();
    let never_current = || false;
    assert_eq!(
        open_sign_in_browser(&url, 4321, &never_current, &host),
        Ok(())
    );
    assert!(calls.lock().unwrap().is_empty());
}

// --- HTTP callback -----------------------------------------------------------

const INDEX: &str = "<!doctype html><div id=\"root\"></div>";
const SIGN_IN_PAGE: &str = "<!doctype html><p>finish signing in</p>";

fn fixture() -> Assets {
    Assets::from_files([
        ("/index.html", INDEX),
        ("/desktop-sign-in.html", SIGN_IN_PAGE),
    ])
}

struct Response {
    status: u16,
    headers: HashMap<String, Vec<String>>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(name)
            .and_then(|values| values.first())
            .map(String::as_str)
    }
}

fn parse(bytes: &[u8]) -> Response {
    let split = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("incomplete response: {:?}", String::from_utf8_lossy(bytes)));
    let head = std::str::from_utf8(&bytes[..split]).expect("ascii head");
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').expect("header line");
        headers
            .entry(name.trim().to_ascii_lowercase())
            .or_default()
            .push(value.trim().to_string());
    }
    Response {
        status,
        headers,
        body: bytes[split + 4..].to_vec(),
    }
}

async fn raw(port: u16, request: &[u8]) -> Response {
    let mut stream = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        .await
        .expect("connect");
    stream.write_all(request).await.expect("write");
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(12), stream.read_to_end(&mut bytes))
        .await
        .expect("the server answers within 12 s")
        .expect("read");
    parse(&bytes)
}

struct Running {
    server: nexus_desktop::server::Server,
    sign_in: SignIn,
    launcher: FakeLauncher,
    owner: WindowLease,
}

async fn start_pending() -> Running {
    let leases = Leases::default();
    let owner = make_owner(&leases);
    let launcher = FakeLauncher::default();
    let sign_in = SignIn::with_launcher(4321, Duration::from_secs(180), Arc::new(launcher.clone()));
    let callback_sign_in = sign_in.clone();
    let server = serve_on(
        fixture(),
        Callback::new(move |payload| callback_sign_in.complete(payload)),
        0,
    )
    .await
    .expect("serve");
    Running {
        server,
        sign_in,
        launcher,
        owner,
    }
}

impl Running {
    fn port(&self) -> u16 {
        self.server.port()
    }

    fn host(&self) -> String {
        format!("localhost:{}", self.port())
    }

    fn origin(&self) -> String {
        format!("http://localhost:{}", self.port())
    }

    async fn begin(&self) -> (tokio::task::JoinHandle<Outcome>, String) {
        let pending = tokio::spawn({
            let sign_in = self.sign_in.clone();
            let owner = self.owner.clone();
            async move { sign_in.start(owner).await }
        });
        let state = state_of(&self.launcher.wait_url().await);
        (pending, state)
    }

    // A syntactically valid handoff request; `extra` header lines are inserted
    // before the blank line and `body` replaces the default JSON body.
    fn post(&self, target: &str, extra: &[String], body: &str) -> Vec<u8> {
        let mut request = format!(
            "POST {target} HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            self.host(),
            self.origin(),
            body.len()
        );
        for line in extra {
            request.push_str(line);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        request.push_str(body);
        request.into_bytes()
    }

    fn valid_body(&self, state: &str) -> String {
        serde_json::json!({ "state": state, "idToken": TOKEN }).to_string()
    }

    async fn stop(self) {
        self.server.shutdown().await;
    }
}

fn assert_refused(response: &Response, what: &str) {
    assert!(response.status >= 400, "{what}: status {}", response.status);
    assert_eq!(
        response.header("cache-control"),
        Some("no-store"),
        "{what}: no-store"
    );
    assert_eq!(
        response.header("access-control-allow-origin"),
        None,
        "{what}: no CORS header"
    );
    assert!(response.body.is_empty(), "{what}: empty body");
}

#[tokio::test]
async fn loopback_callback_enforces_exact_method_host_origin_type_and_size() {
    let running = start_pending().await;
    let (pending, state) = running.begin().await;
    let port = running.port();
    let body = running.valid_body(&state);
    let host = running.host();
    let origin = running.origin();

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "GET",
            format!("GET {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes(),
        ),
        (
            "OPTIONS",
            format!("OPTIONS {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes(),
        ),
        (
            "query string",
            running.post(&format!("{SIGN_IN_CALLBACK}?extra=1"), &[], &body),
        ),
        (
            "wrong Host",
            format!(
                "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        ),
        (
            "duplicate Host",
            format!(
                "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        ),
        (
            "wrong Origin",
            format!(
                "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        ),
        (
            "duplicate Origin",
            running.post(
                SIGN_IN_CALLBACK,
                &[format!("Origin: {origin}")],
                &body,
            ),
        ),
        (
            "text/plain Content-Type",
            format!(
                "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        ),
        (
            "Content-Encoding",
            running.post(
                SIGN_IN_CALLBACK,
                &["Content-Encoding: gzip".to_string()],
                &body,
            ),
        ),
        (
            "8193-byte body",
            running.post(SIGN_IN_CALLBACK, &[], &"x".repeat(8193)),
        ),
        ("invalid JSON", running.post(SIGN_IN_CALLBACK, &[], "not json")),
    ];
    for (what, request) in &cases {
        let response = raw(port, request).await;
        assert_refused(&response, what);
    }

    // The attempts above must not have consumed the pending sign-in.
    let response = raw(port, &running.post(SIGN_IN_CALLBACK, &[], &body)).await;
    assert_eq!(response.status, 204, "valid handoff");
    assert_eq!(response.header("cache-control"), Some("no-store"));
    assert_eq!(response.header("access-control-allow-origin"), None);
    assert!(response.body.is_empty());

    let replay = raw(port, &running.post(SIGN_IN_CALLBACK, &[], &body)).await;
    assert_refused(&replay, "replay");

    assert_eq!(finish(pending).await, Outcome::success(TOKEN));
    running.stop().await;
}

#[tokio::test]
async fn loopback_callback_rejects_chunked_missing_and_short_bodies() {
    let running = start_pending().await;
    let (pending, state) = running.begin().await;
    let port = running.port();
    let host = running.host();
    let origin = running.origin();
    let body = running.valid_body(&state);

    // Chunked transfer encoding: no Content-Length to trust.
    let chunked = format!(
        "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        body.len(),
        body
    );
    assert_refused(&raw(port, chunked.as_bytes()).await, "chunked");

    // No Content-Length at all.
    let missing = format!(
        "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}"
    );
    assert_refused(&raw(port, missing.as_bytes()).await, "missing length");

    // Fewer bytes than declared, then silence: the 5 s deadline answers 408.
    let short = format!(
        "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{{",
        body.len()
    );
    let response = raw(port, short.as_bytes()).await;
    assert!(
        response.status == 400 || response.status == 408,
        "short body: status {}",
        response.status
    );
    assert_eq!(response.header("cache-control"), Some("no-store"));
    assert_eq!(response.header("access-control-allow-origin"), None);

    // Still pending after all of that.
    let response = raw(port, &running.post(SIGN_IN_CALLBACK, &[], &body)).await;
    assert_eq!(response.status, 204);
    assert_eq!(finish(pending).await, Outcome::success(TOKEN));
    running.stop().await;
}

#[tokio::test]
async fn callback_without_a_configured_handoff_refuses_everything() {
    let server = serve_on(fixture(), Callback::none(), 0)
        .await
        .expect("serve");
    let port = server.port();
    let host = format!("localhost:{port}");
    let body = r#"{"state":"x","idToken":"a.b.c"}"#;
    let request = format!(
        "POST {SIGN_IN_CALLBACK} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let response = raw(port, request.as_bytes()).await;
    assert_refused(&response, "unconfigured callback");
    server.shutdown().await;
}

// --- session identity --------------------------------------------------------

#[test]
fn owner_comes_only_from_a_200_with_a_nonempty_id() {
    assert_eq!(
        owner_from_response(200, br#"{"user":{"_id":"u1"}}"#),
        Some("u1".to_string())
    );
    assert_eq!(owner_from_response(200, br#"{"user":{"_id":""}}"#), None);
    assert_eq!(owner_from_response(200, br#"{"user":{}}"#), None);
    assert_eq!(owner_from_response(200, br#"{"user":{"_id":7}}"#), None);
    assert_eq!(owner_from_response(200, br#"{"_id":"u1"}"#), None);
    assert_eq!(owner_from_response(200, b"not json"), None);
    assert_eq!(owner_from_response(200, b""), None);
    assert_eq!(
        owner_from_response(401, br#"{"user":{"_id":"u1"}}"#),
        None,
        "only a 200 authenticates"
    );
    assert_eq!(owner_from_response(302, br#"{"user":{"_id":"u1"}}"#), None);
}

/// A one-shot loopback HTTP server that records requests and answers with a
/// canned response, so the session client can be exercised end to end.
struct Gateway {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Gateway {
    async fn start(status: u16, body: &'static str, delay: Duration) -> Self {
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind gateway stub");
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    recorded.lock().unwrap().push(request);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let mut response = format!(
                        "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    if status == 302 {
                        response.push_str("Location: http://localhost:8005/auth/me\r\n");
                    }
                    response.push_str("\r\n");
                    response.push_str(body);
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            addr,
            requests,
            task,
        }
    }

    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}/auth/me", self.addr.port())
    }

    fn hits(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn first_request(&self) -> String {
        self.requests
            .lock()
            .unwrap()
            .first()
            .cloned()
            .unwrap_or_default()
    }

    async fn stop(self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn session_happy_path_sends_only_the_session_cookie() {
    assert_eq!(SESSION_TIMEOUT, Duration::from_secs(4));
    let leases = Leases::default();
    let lease = make_owner(&leases);
    let gateway = Gateway::start(200, r#"{"user":{"_id":"u1"}}"#, Duration::ZERO).await;

    let owner = resolve_owner_at(
        &lease,
        Some("test-session-value".to_string()),
        &gateway.endpoint(),
        Duration::from_secs(4),
        &|| true,
    )
    .await;
    assert_eq!(owner.as_deref(), Some("u1"));
    let request = gateway.first_request();
    assert!(request.starts_with("GET /auth/me"), "{request}");
    assert!(
        request.contains("Cookie: sessionId=test-session-value\r\n"),
        "exact cookie header: {request}"
    );
    assert!(
        request.contains("Accept: application/json\r\n"),
        "{request}"
    );
    gateway.stop().await;
}

// Another program may hold 8005 while the app's gateway is not bound: it must
// get neither a connection nor the cookie.
#[tokio::test]
async fn session_is_never_sent_to_a_port_the_app_does_not_hold() {
    let leases = Leases::default();
    let lease = make_owner(&leases);
    // Refused from the start, then lost between the connect and the send.
    for (owned_checks, connections) in [(0, 0), (1, 1)] {
        let gateway = Gateway::start(200, r#"{"user":{"_id":"u1"}}"#, Duration::ZERO).await;
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let owner = resolve_owner_at(
            &lease,
            Some("test-session-value".to_string()),
            &gateway.endpoint(),
            Duration::from_secs(4),
            &|| asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < owned_checks,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(owner, None, "{owned_checks}");
        assert_eq!(gateway.hits(), connections, "{owned_checks}");
        assert_eq!(gateway.first_request(), "", "nothing was sent");
        gateway.stop().await;
    }
}

#[tokio::test]
async fn session_rejects_everything_but_a_clean_200() {
    let leases = Leases::default();
    let lease = make_owner(&leases);
    for (status, body) in [
        (200, r#"{"user":{"_id":""}}"#),
        (200, r#"{"user":{}}"#),
        (200, "not json"),
        (401, r#"{"user":{"_id":"u1"}}"#),
        (302, r#"{"user":{"_id":"u1"}}"#),
        (500, r#"{"user":{"_id":"u1"}}"#),
    ] {
        let gateway = Gateway::start(status, body, Duration::ZERO).await;
        let owner = resolve_owner_at(
            &lease,
            Some("test-session-value".to_string()),
            &gateway.endpoint(),
            Duration::from_secs(4),
            &|| true,
        )
        .await;
        assert_eq!(owner, None, "{status} {body}");
        assert_eq!(
            gateway.hits(),
            1,
            "{status}: exactly one request, no redirect chase"
        );
        gateway.stop().await;
    }
}

#[tokio::test]
async fn session_times_out_and_never_requests_with_a_stale_lease_or_bad_cookie() {
    let leases = Leases::default();
    let lease = make_owner(&leases);

    // A gateway slower than the deadline answers None instead of hanging.
    let slow = Gateway::start(200, r#"{"user":{"_id":"u1"}}"#, Duration::from_millis(700)).await;
    let started = std::time::Instant::now();
    let owner = resolve_owner_at(
        &lease,
        Some("test-session-value".to_string()),
        &slow.endpoint(),
        Duration::from_millis(150),
        &|| true,
    )
    .await;
    assert_eq!(owner, None);
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "deadline cuts the wait"
    );
    slow.stop().await;

    // No cookie: no request at all.
    let gateway = Gateway::start(200, r#"{"user":{"_id":"u1"}}"#, Duration::ZERO).await;
    assert_eq!(
        resolve_owner_at(
            &lease,
            None,
            &gateway.endpoint(),
            Duration::from_secs(4),
            &|| true
        )
        .await,
        None
    );
    assert_eq!(
        resolve_owner_at(
            &lease,
            Some(String::new()),
            &gateway.endpoint(),
            Duration::from_secs(4),
            &|| true
        )
        .await,
        None
    );
    // A cookie value that could smuggle headers is refused before any request.
    assert_eq!(
        resolve_owner_at(
            &lease,
            Some("x\r\nInjected: 1".to_string()),
            &gateway.endpoint(),
            Duration::from_secs(4),
            &|| true
        )
        .await,
        None
    );
    assert_eq!(gateway.hits(), 0, "no request without a usable cookie");
    gateway.stop().await;

    // A stale lease is refused before any request.
    let (stale_leases, stale) = {
        let leases = Leases::default();
        let lease = make_owner(&leases);
        leases.begin_document();
        (leases, lease)
    };
    let _ = stale_leases;
    let gateway = Gateway::start(200, r#"{"user":{"_id":"u1"}}"#, Duration::ZERO).await;
    assert_eq!(
        resolve_owner_at(
            &stale,
            Some("test-session-value".to_string()),
            &gateway.endpoint(),
            Duration::from_secs(4),
            &|| true
        )
        .await,
        None
    );
    assert_eq!(gateway.hits(), 0, "no request for a stale lease");
    gateway.stop().await;
}

// --- windows the page asks for ----------------------------------------------

#[test]
fn web_links_go_to_the_browser_and_app_urls_go_nowhere() {
    for url in [
        "https://x-attacker.firebaseapp.com/r.pdf?s3.amazonaws.com",
        "https://accounts.google.com/o/oauth2/auth",
        "https://bucket.s3.amazonaws.com/a.pdf",
        "https://huggingface.co/org/model",
    ] {
        assert_eq!(browser_target(url, APP_ORIGIN), Some(url), "{url}");
    }
    for url in [
        "http://localhost:4321/index.html",
        "blob:http://localhost:4321/0f6c",
        "file:///C:/Windows/",
        "about:blank",
    ] {
        assert_eq!(browser_target(url, APP_ORIGIN), None, "{url}");
    }
}
