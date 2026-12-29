// The browser sign-in handoff.
//
// This is a port of RC3's desktop/browser-sign-in.js. Google refuses its
// account chooser inside an embedded WebView user agent, so the app opens
// the sign-in page in the user's real Chrome instead. The page runs the
// normal Firebase popup flow and posts the resulting ID token back over the
// loopback listener (see server.rs); the renderer then exchanges it at the
// gateway's /auth/google endpoint exactly as in RC3.
//
// Only the one call that started an attempt can receive its token: there is
// no lookup, polling, broadcast, disk write or retry queue. The token is
// never logged, persisted or kept after delivery.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::oneshot;

use crate::policy::{WindowLease, WindowOpen, base64url, constant_time_eq, resolve_window_open};
use crate::server::SIGN_IN_PAGE;

/// The largest handoff body the loopback callback accepts, as in RC3.
pub const MAX_HANDOFF_BYTES: usize = 8192;

pub const CANCELLED: &str = "cancelled";
pub const EXPIRED: &str = "expired";
pub const BROWSER_UNAVAILABLE: &str = "browser-unavailable";

const DEFAULT_TTL: Duration = Duration::from_secs(180);

/// The result handed back to the one `signIn()` call that started it, in
/// RC3's shape: `{ok:true, idToken}` or `{ok:false, code}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(rename = "idToken", skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
}

impl Outcome {
    pub fn success(id_token: &str) -> Self {
        Self {
            ok: true,
            code: None,
            id_token: Some(id_token.to_string()),
        }
    }

    pub fn failure(code: &str) -> Self {
        Self {
            ok: false,
            code: Some(code.to_string()),
            id_token: None,
        }
    }
}

// --- Browser launching -------------------------------------------------------

/// A launch that produced no browser. The detail is deliberately not
/// carried: RC3 surfaced only the generic browser-unavailable code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchError;

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no browser could be opened")
    }
}

impl std::error::Error for LaunchError {}

/// Opens the sign-in page in a real browser. Injectable so tests never open
/// one. The closure reports whether the attempt is still the pending,
/// unexpired one, and is consulted again before every launch.
pub trait BrowserLauncher: Send + Sync {
    fn open(
        &self,
        url: String,
        is_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<(), LaunchError>> + Send>>;
}

/// The production launcher: trusted Chrome installs first, then the OS
/// default browser, as RC3's `openSignInBrowser` did.
pub struct RealBrowserLauncher {
    port: u16,
}

impl RealBrowserLauncher {
    pub fn new(port: u16) -> Self {
        Self { port }
    }
}

impl BrowserLauncher for RealBrowserLauncher {
    fn open(
        &self,
        url: String,
        is_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Pin<Box<dyn Future<Output = Result<(), LaunchError>> + Send>> {
        let port = self.port;
        Box::pin(async move {
            let roots = [
                std::env::var("ProgramFiles").ok(),
                std::env::var("ProgramFiles(x86)").ok(),
                std::env::var("LOCALAPPDATA").ok(),
            ];
            let is_file = |path: &Path| path.is_file();
            let open_default = |target: &str| open_external(target);
            let host = BrowserHost {
                try_chrome: cfg!(windows),
                roots: &roots,
                is_file: &is_file,
                launch_chrome: &spawn_chrome,
                open_default: &open_default,
            };
            open_sign_in_browser(&url, port, &*is_current, &host)
        })
    }
}

// Spawns Chrome directly, never through a shell, with the sign-in URL as its
// only argument, hidden and detached: only a successful spawn is reported,
// the browser itself is not waited on.
fn spawn_chrome(executable: &Path, url: &str) -> Result<(), LaunchError> {
    let mut command = Command::new(executable);
    command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        // RC3's spawn options were detached + windowsHide.
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        use std::os::windows::process::CommandExt;
        command.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    command.spawn().map(|_child| ()).map_err(|_| LaunchError)
}

/// The trusted Chrome locations under `roots`, deduplicated. Only an absolute
/// drive path (`C:\...` or `C:/...`) counts — never PATH, a relative path or
/// a UNC share — so an attacker-controlled environment cannot point the app
/// at an arbitrary executable.
pub fn chrome_candidates(roots: &[Option<String>]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for root in roots.iter().flatten() {
        if !is_drive_root(root) {
            continue;
        }
        let exe = Path::new(root)
            .join("Google")
            .join("Chrome")
            .join("Application")
            .join("chrome.exe");
        if seen.insert(exe.clone()) {
            candidates.push(exe);
        }
    }
    candidates
}

fn is_drive_root(root: &str) -> bool {
    let bytes = root.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// The machine a browser launch runs on: which roots may hold a trusted
/// Chrome, and the three operations — probe, spawn, default-open — that
/// tests replace wholesale. Production fills it from the environment.
pub struct BrowserHost<'a> {
    pub try_chrome: bool,
    pub roots: &'a [Option<String>],
    pub is_file: &'a (dyn Fn(&Path) -> bool + Send + Sync),
    pub launch_chrome: &'a (dyn Fn(&Path, &str) -> Result<(), LaunchError> + Send + Sync),
    pub open_default: &'a (dyn Fn(&str) -> Result<(), LaunchError> + Send + Sync),
}

/// Opens `url` in the default browser: trusted Chrome first (where the
/// host allows it), one URL argument at a time and never through a shell.
/// Only the generated `http://localhost:{port}/desktop-sign-in.html#{state}`
/// URL is accepted, even if a future caller misuses this helper.
/// `is_current` is re-checked before every launch, as RC3 did; a stale
/// attempt launches nothing and reports success, because its outcome has
/// already been decided by expiry, cancellation or replacement.
pub fn open_sign_in_browser(
    url: &str,
    port: u16,
    is_current: &(dyn Fn() -> bool + Send + Sync),
    host: &BrowserHost<'_>,
) -> Result<(), LaunchError> {
    if !(1..=65535).contains(&port) {
        return Err(LaunchError);
    }
    let prefix = format!("http://localhost:{port}{SIGN_IN_PAGE}#");
    let Some(state) = url.strip_prefix(&prefix) else {
        return Err(LaunchError);
    };
    if !is_state(state) {
        return Err(LaunchError);
    }
    if !is_current() {
        return Ok(());
    }
    if host.try_chrome {
        for exe in chrome_candidates(host.roots) {
            if !(host.is_file)(&exe) {
                continue;
            }
            if !is_current() {
                return Ok(());
            }
            if (host.launch_chrome)(&exe, url).is_ok() {
                return Ok(());
            }
            // A stale or inaccessible install must not block sign-in.
        }
    }
    if is_current() {
        (host.open_default)(url)
    } else {
        Ok(())
    }
}

/// What the OS browser gets when the page asks for a new window, if anything.
/// The app opens no second window: one would share the session cookie and have
/// no navigation guard, so any page in it could send the cookie to another
/// localhost port. Sign-in runs in the real browser and needs none. The app's
/// own URLs go nowhere: nothing in the UI opens one, and the browser has no
/// session for it.
pub fn browser_target<'a>(url: &'a str, app_origin: &str) -> Option<&'a str> {
    match resolve_window_open(url, app_origin) {
        WindowOpen::App => None,
        WindowOpen::ThirdParty => Some(url),
        WindowOpen::External { launch_externally } => launch_externally.then_some(url),
    }
}

/// Hands a URL to the OS default browser. Shared with the window's
/// external-link handling, which is synchronous here too.
#[cfg(windows)]
pub fn open_external(url: &str) -> Result<(), LaunchError> {
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    // ShellExecute documents COM initialization as a precondition. This runs
    // on tokio workers (sign-in fallback) as well as the UI thread, where
    // WebView2 has already initialized COM.
    // SAFETY: a null reserved pointer is documented for CoInitializeEx.
    // S_OK (0) or S_FALSE (1) mean this call initialized COM here, so it is
    // uninitialized below; RPC_E_CHANGED_MODE (0x80010106) means COM was
    // already initialized in another mode on this thread, so proceed without
    // uninitializing.
    let com_init = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let com_owned_here = com_init == 0 || com_init == 1;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let verb = wide("open");
    let file = wide(url);
    // SAFETY: COM is initialized on this thread (above, or by WebView2);
    // both strings are NUL-terminated UTF-16 buffers that live until the
    // call returns; the other pointers are documented as optional. A return
    // value above 32 means the shell accepted the request.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // SAFETY: only uninitializes when this call's CoInitializeEx succeeded
    // (S_OK/S_FALSE), balancing that initialization.
    if com_owned_here {
        unsafe { CoUninitialize() };
    }
    if result as isize > 32 {
        Ok(())
    } else {
        Err(LaunchError)
    }
}

#[cfg(not(windows))]
pub fn open_external(_url: &str) -> Result<(), LaunchError> {
    Err(LaunchError)
}

// --- The handoff state machine ----------------------------------------------

struct Attempt {
    id: u64,
    owner: WindowLease,
    state: String,
    expires: Instant,
    sender: oneshot::Sender<Outcome>,
}

#[derive(Default)]
struct Inner {
    current: Option<Attempt>,
    next_id: u64,
}

/// One pending browser sign-in at a time, owned by the document (lease) that
/// started it. A reload, navigation, close or renderer loss makes the owner
/// stale and the attempt is cancelled instead of delivering a token to a
/// document that no longer exists.
#[derive(Clone)]
pub struct SignIn {
    inner: Arc<Mutex<Inner>>,
    launcher: Arc<dyn BrowserLauncher>,
    port: u16,
    ttl: Duration,
}

impl SignIn {
    /// The production handoff: real Chrome (then the default browser), a
    /// 180 s attempt, against the loopback server on `port`.
    pub fn new(port: u16) -> Self {
        Self::with_launcher(port, DEFAULT_TTL, Arc::new(RealBrowserLauncher::new(port)))
    }

    pub fn with_launcher(port: u16, ttl: Duration, launcher: Arc<dyn BrowserLauncher>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            launcher,
            port,
            ttl,
        }
    }

    /// Starts an attempt for `owner`, resolving any previous one as
    /// cancelled, and returns the outcome for this call only. Expiry is
    /// armed independently of the browser launch, so it fires even if the
    /// launch never returns.
    pub async fn start(&self, owner: WindowLease) -> Outcome {
        let mut bytes = [0u8; 32];
        if getrandom::fill(&mut bytes).is_err() {
            return Outcome::failure(BROWSER_UNAVAILABLE);
        }
        let state = base64url(&bytes);
        let (sender, receiver) = oneshot::channel();
        let expires = Instant::now() + self.ttl;
        let (id, previous) = {
            let mut inner = lock(&self.inner);
            let previous = inner.current.take().map(|attempt| attempt.sender);
            inner.next_id += 1;
            let id = inner.next_id;
            inner.current = Some(Attempt {
                id,
                owner,
                state: state.clone(),
                expires,
                sender,
            });
            (id, previous)
        };
        if let Some(previous) = previous {
            let _ = previous.send(Outcome::failure(CANCELLED));
        }

        {
            let inner = self.inner.clone();
            let ttl = self.ttl;
            tokio::spawn(async move {
                tokio::time::sleep(ttl).await;
                finish(&inner, id, Outcome::failure(EXPIRED));
            });
        }
        {
            let inner = self.inner.clone();
            let launcher = self.launcher.clone();
            let url = format!("http://localhost:{}{SIGN_IN_PAGE}#{state}", self.port);
            tokio::spawn(async move {
                let current_inner = inner.clone();
                let is_current: Arc<dyn Fn() -> bool + Send + Sync> =
                    Arc::new(move || attempt_current(&current_inner, id));
                if launcher.open(url, is_current).await.is_err() {
                    // Only ever finishes this attempt: a late failure of a
                    // superseded launch finds a newer id (or none) here.
                    finish(&inner, id, Outcome::failure(BROWSER_UNAVAILABLE));
                }
            });
        }

        receiver
            .await
            .unwrap_or_else(|_| Outcome::failure(CANCELLED))
    }

    /// Cancels the pending attempt, but only the one `owner` started.
    pub fn cancel(&self, owner: &WindowLease) -> bool {
        let id = {
            let inner = lock(&self.inner);
            inner
                .current
                .as_ref()
                .filter(|attempt| attempt.owner.same_document(owner))
                .map(|attempt| attempt.id)
        };
        id.is_some_and(|id| finish(&self.inner, id, Outcome::failure(CANCELLED)))
    }

    /// Cancels whatever attempt is pending. For native lifecycle events
    /// only (new document, window close, renderer loss) — never for a
    /// renderer call, which must prove ownership with `cancel` instead.
    pub fn cancel_current(&self) -> bool {
        let id = lock(&self.inner).current.as_ref().map(|attempt| attempt.id);
        id.is_some_and(|id| finish(&self.inner, id, Outcome::failure(CANCELLED)))
    }

    /// Delivers a loopback handoff payload to the pending attempt. Returns
    /// false for anything that is not this attempt's one-time, still-valid,
    /// well-formed handoff; only expiry, a stale owner or a successful
    /// delivery ends the attempt.
    pub fn complete(&self, payload: &serde_json::Value) -> bool {
        let mut inner = lock(&self.inner);
        let Some(attempt) = inner.current.as_ref() else {
            return false;
        };
        if Instant::now() >= attempt.expires {
            let attempt = inner.current.take().expect("attempt checked above");
            drop(inner);
            let _ = attempt.sender.send(Outcome::failure(EXPIRED));
            return false;
        }
        if !attempt.owner.current() {
            let attempt = inner.current.take().expect("attempt checked above");
            drop(inner);
            let _ = attempt.sender.send(Outcome::failure(CANCELLED));
            return false;
        }
        let Some(payload) = payload.as_object() else {
            return false;
        };
        if payload.len() != 2 {
            return false;
        }
        let (Some(state), Some(id_token)) = (
            payload.get("state").and_then(serde_json::Value::as_str),
            payload.get("idToken").and_then(serde_json::Value::as_str),
        ) else {
            return false;
        };
        if !is_state(state) || id_token.len() > MAX_HANDOFF_BYTES || !is_token(id_token) {
            return false;
        }
        if !constant_time_eq(state.as_bytes(), attempt.state.as_bytes()) {
            return false;
        }
        let attempt = inner.current.take().expect("attempt checked above");
        drop(inner);
        // Only syntax is checked here; the gateway verifies the Firebase
        // token, applies access controls and sets the session cookie.
        let _ = attempt.sender.send(Outcome::success(id_token));
        true
    }
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Resolves attempt `id` if it is still the pending one. A stale id — a
/// superseded, expired or already-delivered attempt — touches nothing.
fn finish(inner: &Mutex<Inner>, id: u64, outcome: Outcome) -> bool {
    let attempt = {
        let mut guard = lock(inner);
        match guard.current.take() {
            Some(attempt) if attempt.id == id => attempt,
            Some(attempt) => {
                guard.current = Some(attempt);
                return false;
            }
            None => return false,
        }
    };
    let _ = attempt.sender.send(outcome);
    true
}

fn attempt_current(inner: &Mutex<Inner>, id: u64) -> bool {
    let expired = {
        let guard = lock(inner);
        match guard.current.as_ref() {
            Some(attempt) if attempt.id == id => Instant::now() >= attempt.expires,
            _ => return false,
        }
    };
    if expired {
        finish(inner, id, Outcome::failure(EXPIRED));
        false
    } else {
        true
    }
}

/// `^[A-Za-z0-9_-]{43}$`: 32 random bytes, base64url without padding.
fn is_state(state: &str) -> bool {
    state.len() == 43 && state.bytes().all(is_base64url)
}

/// `^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$`
fn is_token(token: &str) -> bool {
    let mut parts = token.split('.');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(a), Some(b), Some(c), None)
            if !a.is_empty()
                && !b.is_empty()
                && !c.is_empty()
                && a.bytes().all(is_base64url)
                && b.bytes().all(is_base64url)
                && c.bytes().all(is_base64url)
    )
}

fn is_base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}
