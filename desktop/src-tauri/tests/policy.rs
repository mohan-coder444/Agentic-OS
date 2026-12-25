// The window policy and the bridge lease.
//
// The URL cases come from the RC3 windowPolicy.js recording that the
// rust-anything scaffold matched 346/346 (desktop/rust/windowpolicy-rs,
// not shipped). Only the URL-and-origin shapes the app can produce are kept
// here; the scaffold also covered the untyped JS inputs.

use std::time::{Duration, Instant};

use nexus_desktop::policy::{
    APP_DOCUMENT, APP_ORIGIN, CLAIM_GRACE, Leases, MAIN, WindowOpen, allows, is_allowed_navigation,
    resolve_window_open, revokes_on_process_failure,
};
use nexus_desktop::server::SIGN_IN_PAGE;

#[test]
fn only_the_main_app_document_gets_commands() {
    assert!(allows("main", APP_DOCUMENT));
    assert!(!allows("child", APP_DOCUMENT));
    assert!(!allows("main", SIGN_IN_PAGE));
    assert!(!allows(
        "main",
        &format!("http://localhost:4321{SIGN_IN_PAGE}")
    ));
    assert!(!allows("main", "http://localhost:4321.evil.example/"));
    for url in [
        "http://localhost:4321",
        "http://localhost:4321/?x=1",
        "http://localhost:4321/#build",
        "http://localhost:4321/build",
        "http://127.0.0.1:4321/",
        "http://[::1]:4321/",
        "https://localhost:4321/",
        "http://LOCALHOST:4321/",
        "http://localhost:4321@evil.example/",
        "about:srcdoc",
        "about:blank",
        "null",
        "",
    ] {
        assert!(!allows(MAIN, url), "{url}");
    }
}

// (url, RC3 kind, RC3 launchExternally) from the recording.
const OPEN_CASES: &[(&str, &str, bool)] = &[
    ("http://localhost:4321/", "app", false),
    ("http://localhost:4321/build?x=1#y", "app", false),
    ("http://LOCALHOST:4321/", "app", false),
    ("http://user:pw@localhost:4321/", "app", false),
    ("  http://localhost:4321/  ", "app", false),
    (
        "blob:http://localhost:4321/0b7c3f1e-1111-2222-3333-444455556666",
        "app",
        false,
    ),
    ("http:\\\\localhost:4321\\", "app", false),
    // Not a URL at all: "4321.evil.example" is not a port.
    ("http://localhost:4321.evil.example/", "external", false),
    ("http://localhost:43210/", "external", true),
    ("http://127.0.0.1:4321/", "external", true),
    ("http://[::1]:4321/", "external", true),
    ("https://localhost:4321/", "external", true),
    ("http://localhost:4321@evil.example/", "external", true),
    (
        "https://cortexai-5df71.firebaseapp.com/__/auth/handler",
        "third-party",
        false,
    ),
    ("https://CORTEXAI.FirebaseApp.com/", "third-party", false),
    ("https://xn--fiq228c.firebaseapp.com/", "third-party", false),
    ("https://例子.firebaseapp.com/", "third-party", false),
    ("https://x.firebaseapp.com./", "external", true),
    ("https://firebaseapp.com/", "external", true),
    ("https://evilfirebaseapp.com/", "external", true),
    ("https://x.firebaseapp.com.evil.example/", "external", true),
    ("http://x.firebaseapp.com/", "external", true),
    (
        "https://accounts.google.com/o/oauth2/auth",
        "third-party",
        false,
    ),
    ("https://ACCOUNTS.google.com:443/", "third-party", false),
    (
        "https://accounts.google.com.evil.example/",
        "external",
        true,
    ),
    ("https://xaccounts.google.com/", "external", true),
    (
        "https://accounts.google.com\\@evil.example/",
        "third-party",
        false,
    ),
    ("https://example.com/", "external", true),
    ("http://example.com/path", "external", true),
    ("HTTPS://Example.COM/", "external", true),
    ("file:///C:/Windows/System32/calc.exe", "external", false),
    ("javascript:alert(1)", "external", false),
    ("mailto:a@example.com", "external", false),
    ("ms-settings:privacy", "external", false),
    ("about:blank", "external", false),
    ("blob:https://example.com/abc", "external", false),
    (
        "data:text/html,<script>alert(1)</script>",
        "external",
        false,
    ),
    ("", "external", false),
    ("/relative/path", "external", false),
    ("http://", "external", false),
    ("http://exa mple.com/", "external", false),
];

#[test]
fn window_open_matches_rc3() {
    for &(url, kind, launch) in OPEN_CASES {
        let expected = match kind {
            "app" => WindowOpen::App,
            "third-party" => WindowOpen::ThirdParty,
            _ => WindowOpen::External {
                launch_externally: launch,
            },
        };
        assert_eq!(resolve_window_open(url, APP_ORIGIN), expected, "{url:?}");
    }
}

#[test]
fn a_different_app_origin_changes_the_classification() {
    // RC3 compared whole origins: a trailing slash or another port is a
    // different origin, never a prefix match.
    assert_eq!(
        resolve_window_open("http://localhost:4321/", "http://localhost:4321/"),
        WindowOpen::External {
            launch_externally: true
        }
    );
    assert_eq!(
        resolve_window_open("http://localhost:80/", "http://localhost"),
        WindowOpen::App
    );
    // RC3 compared serialized origins, and every opaque origin serializes
    // as "null". The app origin is never "null", so this only pins parity.
    assert_eq!(resolve_window_open("about:blank", "null"), WindowOpen::App);
}

// (url, RC3 isAllowedNavigation) from the recording.
const NAVIGATION_CASES: &[(&str, bool)] = &[
    ("http://localhost:4321/", true),
    ("http://localhost:4321/desktop-sign-in.html", true),
    ("HTTP://LocalHost:4321/x", true),
    ("blob:http://localhost:4321/abc", true),
    ("http://localhost:4321.evil.example/", false),
    ("http://127.0.0.1:4321/", false),
    ("https://example.com/", false),
    ("https://accounts.google.com/", false),
    ("about:blank", false),
    ("about:srcdoc", false),
    ("javascript:void(0)", false),
    ("not a url", false),
    ("http://localhost:4321@evil.example/", false),
];

#[test]
fn navigation_matches_rc3() {
    for &(url, allowed) in NAVIGATION_CASES {
        assert_eq!(is_allowed_navigation(url, APP_ORIGIN), allowed, "{url:?}");
    }
}

// --- Lease ---------------------------------------------------------------

#[test]
fn a_lease_is_claimed_once_per_document() {
    let leases = Leases::default();
    // Nothing can be claimed before a document has started.
    assert!(leases.claim(MAIN, APP_DOCUMENT).is_none());
    leases.begin_document();
    let secret = leases.claim(MAIN, APP_DOCUMENT).expect("first claim");
    assert!(secret.len() >= 43, "{} characters", secret.len());
    // A second claim in the same document is refused: the top-frame shim
    // claims before any page script or frame exists.
    assert!(leases.claim(MAIN, APP_DOCUMENT).is_none());
    let lease = leases.check(MAIN, APP_DOCUMENT, &secret).expect("valid");
    assert!(lease.current());
}

#[test]
fn claims_need_the_main_app_document() {
    let leases = Leases::default();
    leases.begin_document();
    assert!(leases.claim("child", APP_DOCUMENT).is_none());
    assert!(
        leases
            .claim(MAIN, "http://localhost:4321/desktop-sign-in.html")
            .is_none()
    );
    assert!(leases.claim(MAIN, "about:srcdoc").is_none());
    // The refused attempts did not use up the claim.
    assert!(leases.claim(MAIN, APP_DOCUMENT).is_some());
}

#[test]
fn a_claim_just_after_page_load_still_succeeds() {
    // The bridge shim's claim is an async IPC, so on a reload the page-load
    // Finished event can reach the app first (seen about 1 reload in 6).
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.document_loaded_at(t0);
    let secret = leases
        .claim_at(
            MAIN,
            APP_DOCUMENT,
            t0 + CLAIM_GRACE - Duration::from_millis(1),
        )
        .expect("claim within the grace period");
    assert!(leases.check(MAIN, APP_DOCUMENT, &secret).is_some());
    // Still one claim per document.
    assert!(leases.claim_at(MAIN, APP_DOCUMENT, t0).is_none());
}

#[test]
fn a_claim_after_the_grace_period_is_refused() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.document_loaded_at(t0);
    assert!(
        leases
            .claim_at(MAIN, APP_DOCUMENT, t0 + CLAIM_GRACE)
            .is_none()
    );
    assert!(
        leases
            .claim_at(
                MAIN,
                APP_DOCUMENT,
                t0 + CLAIM_GRACE + Duration::from_secs(60)
            )
            .is_none()
    );
}

#[test]
fn an_old_documents_load_does_not_close_a_newer_window() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.document_loaded_at(t0);
    // A reload starts a second document; the first one's grace has run out
    // by the time the second claims, but the second has not finished loading.
    leases.begin_document();
    let later = t0 + CLAIM_GRACE + Duration::from_secs(1);
    assert!(leases.claim_at(MAIN, APP_DOCUMENT, later).is_some());

    // And a later document gets its own full grace after it finishes.
    leases.begin_document();
    leases.document_loaded_at(later);
    assert!(
        leases
            .claim_at(
                MAIN,
                APP_DOCUMENT,
                later + CLAIM_GRACE - Duration::from_millis(1)
            )
            .is_some()
    );
}

#[test]
fn a_stale_load_signal_only_shortens_the_next_documents_window() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.begin_document();
    // The first document's Finished arrives after the second began.
    leases.document_loaded_at(t0);
    assert!(
        leases
            .claim_at(
                MAIN,
                APP_DOCUMENT,
                t0 + CLAIM_GRACE - Duration::from_millis(1)
            )
            .is_some()
    );

    leases.begin_document();
    leases.document_loaded_at(t0);
    assert!(
        leases
            .claim_at(MAIN, APP_DOCUMENT, t0 + CLAIM_GRACE)
            .is_none()
    );
}

#[test]
fn a_repeated_load_signal_cannot_extend_the_window() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.document_loaded_at(t0);
    leases.document_loaded_at(t0 + Duration::from_secs(1));
    assert!(
        leases
            .claim_at(MAIN, APP_DOCUMENT, t0 + CLAIM_GRACE)
            .is_none()
    );
}

#[test]
fn a_load_signal_cannot_reopen_a_closed_window() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.revoke();
    leases.document_loaded_at(t0);
    assert!(leases.claim_at(MAIN, APP_DOCUMENT, t0).is_none());
}

#[test]
fn claims_after_page_load_still_need_the_main_app_document() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.document_loaded_at(t0);
    assert!(leases.claim_at("child", APP_DOCUMENT, t0).is_none());
    assert!(
        leases
            .claim_at(MAIN, "http://localhost:4321/desktop-sign-in.html", t0)
            .is_none()
    );
    assert!(leases.claim_at(MAIN, "about:srcdoc", t0).is_none());
    assert!(leases.claim_at(MAIN, APP_DOCUMENT, t0).is_some());
}
#[test]
fn checks_need_the_secret_and_the_document() {
    let leases = Leases::default();
    leases.begin_document();
    let secret = leases.claim(MAIN, APP_DOCUMENT).unwrap();
    assert!(leases.check(MAIN, APP_DOCUMENT, "").is_none());
    assert!(leases.check(MAIN, APP_DOCUMENT, "not-the-secret").is_none());
    let mut wrong = secret.clone();
    wrong.pop();
    wrong.push(if secret.ends_with('A') { 'B' } else { 'A' });
    assert!(leases.check(MAIN, APP_DOCUMENT, &wrong).is_none());
    assert!(leases.check("child", APP_DOCUMENT, &secret).is_none());
    assert!(
        leases
            .check(MAIN, "http://localhost:4321/?x", &secret)
            .is_none()
    );
}

#[test]
fn a_new_document_makes_old_leases_stale() {
    let leases = Leases::default();
    leases.begin_document();
    let old = leases.claim(MAIN, APP_DOCUMENT).unwrap();
    let held = leases.check(MAIN, APP_DOCUMENT, &old).unwrap();

    leases.begin_document();
    assert!(!held.current(), "a call from the old document is stale");
    assert!(leases.check(MAIN, APP_DOCUMENT, &old).is_none());

    let new = leases.claim(MAIN, APP_DOCUMENT).unwrap();
    assert_ne!(old, new);
    assert!(leases.check(MAIN, APP_DOCUMENT, &new).unwrap().current());
}

#[test]
fn revocation_ends_the_document() {
    let leases = Leases::default();
    leases.begin_document();
    let secret = leases.claim(MAIN, APP_DOCUMENT).unwrap();
    let held = leases.check(MAIN, APP_DOCUMENT, &secret).unwrap();

    // Close or renderer loss: nothing is claimable until a new document.
    leases.revoke();
    assert!(!held.current());
    assert!(leases.check(MAIN, APP_DOCUMENT, &secret).is_none());
    assert!(leases.claim(MAIN, APP_DOCUMENT).is_none());

    leases.begin_document();
    assert!(leases.claim(MAIN, APP_DOCUMENT).is_some());
}

#[test]
fn revokes_only_on_main_renderer_loss() {
    // Raw values are the `.0` of the `COREWEBVIEW2_PROCESS_FAILED_KIND_*`
    // constants in webview2-com-sys 0.38.2 (the version in Cargo.lock).
    const BROWSER_PROCESS_EXITED: i32 = 0;
    const RENDER_PROCESS_EXITED: i32 = 1;
    const RENDER_PROCESS_UNRESPONSIVE: i32 = 2;
    const FRAME_RENDER_PROCESS_EXITED: i32 = 3;
    const UTILITY_PROCESS_EXITED: i32 = 4;
    const SANDBOX_HELPER_PROCESS_EXITED: i32 = 5;
    const GPU_PROCESS_EXITED: i32 = 6;
    const PPAPI_PLUGIN_PROCESS_EXITED: i32 = 7;
    const PPAPI_BROKER_PROCESS_EXITED: i32 = 8;
    const UNKNOWN_PROCESS_EXITED: i32 = 9;

    assert!(revokes_on_process_failure(RENDER_PROCESS_EXITED));
    // An unresponsive renderer is not killed and nothing reloads it, so the
    // live document keeps its bridge (RC3 cancelled only on renderer gone).
    assert!(!revokes_on_process_failure(RENDER_PROCESS_UNRESPONSIVE));

    for kind in [
        BROWSER_PROCESS_EXITED,
        GPU_PROCESS_EXITED,
        UTILITY_PROCESS_EXITED,
        FRAME_RENDER_PROCESS_EXITED,
        SANDBOX_HELPER_PROCESS_EXITED,
        PPAPI_PLUGIN_PROCESS_EXITED,
        PPAPI_BROKER_PROCESS_EXITED,
        UNKNOWN_PROCESS_EXITED,
        999,
    ] {
        assert!(!revokes_on_process_failure(kind), "kind {kind}");
    }
}

#[test]
fn a_document_that_never_claims_is_closed_after_the_grace_period() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.document_loaded_at(t0);
    assert!(
        leases
            .claim_at(MAIN, APP_DOCUMENT, t0 + CLAIM_GRACE)
            .is_none()
    );
}

#[test]
fn page_load_preserves_an_existing_lease() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    let secret = leases
        .claim(MAIN, APP_DOCUMENT)
        .expect("claim before Finished");
    leases.document_loaded_at(t0);
    let lease = leases
        .check(MAIN, APP_DOCUMENT, &secret)
        .expect("existing secret still valid after page load");
    assert!(lease.current());
}

#[test]
fn a_new_document_after_a_closed_window_can_claim() {
    let leases = Leases::default();
    let t0 = Instant::now();
    leases.begin_document();
    leases.document_loaded_at(t0);
    assert!(
        leases
            .claim_at(MAIN, APP_DOCUMENT, t0 + CLAIM_GRACE)
            .is_none()
    );

    leases.begin_document();
    assert!(leases.claim(MAIN, APP_DOCUMENT).is_some());
}
