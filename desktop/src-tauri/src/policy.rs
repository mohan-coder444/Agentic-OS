// Which document may hold the bridge, and where windows may go.
//
// The URL rules reproduce RC3's desktop/windowPolicy.js. They were checked
// against it with rust-anything (desktop/rust/windowpolicy-rs, a scaffold
// that is not shipped): 346 recorded cases, shadowed and gated.
//
// The lease replaces Electron's preload boundary. WebView2 injects
// initialization scripts into every frame and Tauri's IPC carries no frame
// identity a command can trust, so the window URL alone cannot tell the app
// document from a frame inside it. Instead each top-level document gets one
// secret, claimed by the bridge shim before any page script or frame runs,
// and every command must present it.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use url::Url;

pub const MAIN: &str = "main";
pub const APP_ORIGIN: &str = "http://localhost:4321";
pub const APP_DOCUMENT: &str = "http://localhost:4321/";

/// How long after page load finishes the bridge shim may still make its one
/// claim. The claim is an async IPC sent at document creation, so on a reload
/// the page-load Finished event can reach the app first.
// A same-origin page that reaches the app URL within this grace can claim; the
// URL check still applies at claim time. The owner accepted this.
pub const CLAIM_GRACE: Duration = Duration::from_secs(2);

const THIRD_PARTY_HOST_SUFFIX: &str = ".firebaseapp.com";
const THIRD_PARTY_HOSTS: [&str; 1] = ["accounts.google.com"];

/// True only for the exact top-level app document in the main window.
pub fn allows(label: &str, url: &str) -> bool {
    label == MAIN && url == APP_DOCUMENT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowOpen {
    /// The app's own origin.
    App,
    /// An auth origin (Firebase, Google accounts).
    ThirdParty,
    /// Anything else. Only an http(s) URL may be handed to the OS.
    External { launch_externally: bool },
}

pub fn resolve_window_open(url: &str, app_origin: &str) -> WindowOpen {
    let Ok(parsed) = Url::parse(url) else {
        return WindowOpen::External {
            launch_externally: false,
        };
    };
    if origin(&parsed) == app_origin {
        return WindowOpen::App;
    }
    if is_third_party_origin(&parsed) {
        return WindowOpen::ThirdParty;
    }
    WindowOpen::External {
        launch_externally: matches!(parsed.scheme(), "http" | "https"),
    }
}

pub fn is_allowed_navigation(url: &str, app_origin: &str) -> bool {
    Url::parse(url).is_ok_and(|parsed| origin(&parsed) == app_origin)
}

/// True only when WebView2 reports that the main renderer exited, so the
/// bridge must be revoked. The raw value is the `.0` of
/// `COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED` (1) in the
/// `webview2_com::Microsoft::Web::WebView2::Win32` constants of
/// webview2-com-sys 0.38.2, the version in Cargo.lock. An unresponsive
/// renderer (kind 2) is not killed and nothing reloads it, so the visible
/// page keeps running and must keep its bridge; every other kind (browser,
/// GPU, utility, frame render, sandbox helper, PPAPI, unknown) also leaves
/// the live document's bridge alone.
pub fn revokes_on_process_failure(kind: i32) -> bool {
    const RENDER_PROCESS_EXITED: i32 = 1;
    kind == RENDER_PROCESS_EXITED
}

// The serialized origin, as `new URL(u).origin` gives it ("null" when opaque).
fn origin(parsed: &Url) -> String {
    parsed.origin().ascii_serialization()
}

fn is_third_party_origin(parsed: &Url) -> bool {
    if parsed.scheme() != "https" {
        return false;
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    host.ends_with(THIRD_PARTY_HOST_SUFFIX) || THIRD_PARTY_HOSTS.contains(&host.as_str())
}

// --- Lease ---------------------------------------------------------------

#[derive(Default)]
struct State {
    generation: u64,
    // Set by `begin_document`; taken by the first valid claim.
    claimable: bool,
    // When the current document finished loading; the claim window closes
    // CLAIM_GRACE later. Reset with every document, so an earlier
    // document's load can never close a newer document's window.
    loaded_at: Option<Instant>,
    secret: Option<String>,
}

/// The per-document secrets of the main window.
#[derive(Clone, Default)]
pub struct Leases {
    state: Arc<Mutex<State>>,
}

/// One command's hold on the document that sent it.
#[derive(Clone)]
pub struct WindowLease {
    generation: u64,
    state: Arc<Mutex<State>>,
}

impl WindowLease {
    /// False once that document has been replaced, closed or lost.
    pub fn current(&self) -> bool {
        let state = lock(&self.state);
        state.generation == self.generation && state.secret.is_some()
    }

    /// True only when both leases belong to the same document generation of
    /// the same lease set. The sign-in handoff keys its attempt to the
    /// document that started it with this, so two documents of one window
    /// can never share or cancel each other's attempt.
    pub fn same_document(&self, other: &WindowLease) -> bool {
        Arc::ptr_eq(&self.state, &other.state) && self.generation == other.generation
    }
}

impl Leases {
    /// A new top-level document has started loading. Every earlier secret is
    /// void and the new document may claim one.
    pub fn begin_document(&self) {
        let mut state = lock(&self.state);
        state.generation += 1;
        state.secret = None;
        state.claimable = true;
        state.loaded_at = None;
    }

    /// Page load has finished: the first claim is still allowed for
    /// `CLAIM_GRACE`, then no further claim is allowed in this document.
    /// `generation` and `secret` are untouched, so a lease claimed before
    /// this stays valid until the document is replaced.
    pub fn document_loaded(&self) {
        self.document_loaded_at(Instant::now());
    }

    pub fn document_loaded_at(&self, now: Instant) {
        lock(&self.state).loaded_at.get_or_insert(now);
    }

    /// The window closed or its renderer is gone: nothing is valid or
    /// claimable until a new document starts.
    pub fn revoke(&self) {
        let mut state = lock(&self.state);
        state.generation += 1;
        state.secret = None;
        state.claimable = false;
    }

    /// The secret for the current document, once.
    pub fn claim(&self, label: &str, url: &str) -> Option<String> {
        self.claim_at(label, url, Instant::now())
    }

    pub fn claim_at(&self, label: &str, url: &str, now: Instant) -> Option<String> {
        if !allows(label, url) {
            return None;
        }
        let mut state = lock(&self.state);
        if !state.claimable {
            return None;
        }
        if let Some(loaded_at) = state.loaded_at {
            if now.saturating_duration_since(loaded_at) >= CLAIM_GRACE {
                state.claimable = false;
                return None;
            }
        }
        let secret = new_secret()?;
        state.claimable = false;
        state.secret = Some(secret.clone());
        Some(secret)
    }

    pub fn check(&self, label: &str, url: &str, secret: &str) -> Option<WindowLease> {
        if !allows(label, url) {
            return None;
        }
        let state = lock(&self.state);
        let held = state.secret.as_deref()?;
        if !constant_time_eq(held.as_bytes(), secret.as_bytes()) {
            return None;
        }
        Some(WindowLease {
            generation: state.generation,
            state: self.state.clone(),
        })
    }
}

// A poisoned lock still holds a consistent State: every update is a single
// assignment sequence with no early return.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn new_secret() -> Option<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(base64url(&bytes))
}

pub(crate) fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_has_no_padding() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64url(&[0u8; 32]).len(), 43);
    }
}
