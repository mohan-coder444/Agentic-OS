// The main window and the four Task 2 commands.
//
// The window loads the app from the loopback server. Every command requires
// the lease of the exact top-level app document (see policy.rs); the Tauri
// capability grants only these commands, only to the "main" window, and no
// core plugin. Popups get no IPC at all: they are WebView2's own windows,
// without Tauri's scripts or protocol handlers.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use nexus_desktop::policy::{
    APP_DOCUMENT, APP_ORIGIN, Leases, MAIN, WindowLease, WindowOpen, is_allowed_navigation,
    resolve_window_open, revokes_on_process_failure,
};
use nexus_desktop::server::Server;
use nexus_desktop::services::{Compose, Health, Outcome, Settings, start_services, stop_services};

const DENIED: &str = "The desktop bridge is not available in this window.";
const SHUTDOWN_BOUND: Duration = Duration::from_secs(3);
// RC3's Electron userData folder: the settings file is shared with it.
const RC3_PROFILE: &str = "nexus-ai-desktop";

pub struct Shell {
    leases: Leases,
    settings: Settings,
    health: Health,
    compose: Compose,
}

fn check(webview: &tauri::Webview, shell: &Shell, secret: &str) -> Result<WindowLease, String> {
    let url = webview.url().map_err(|_| DENIED.to_string())?;
    shell
        .leases
        .check(webview.label(), url.as_str(), secret)
        .ok_or_else(|| DENIED.to_string())
}

#[tauri::command]
fn nexus_claim(webview: tauri::Webview, shell: tauri::State<'_, Shell>) -> Option<String> {
    let url = webview.url().ok()?;
    shell.leases.claim(webview.label(), url.as_str())
}

#[tauri::command]
async fn nexus_status(
    webview: tauri::Webview,
    shell: tauri::State<'_, Shell>,
    lease: String,
) -> Result<Value, String> {
    check(&webview, &shell, &lease)?;
    let folder = shell.settings.project_folder();
    let health = shell.health.status().await;
    Ok(json!({
        "reachable": health.reachable,
        "detail": health.detail,
        "projectFolder": folder.map(|f| f.to_string_lossy().into_owned()),
    }))
}

#[tauri::command]
async fn nexus_start_services(
    webview: tauri::Webview,
    shell: tauri::State<'_, Shell>,
    lease: String,
) -> Result<Outcome, String> {
    check(&webview, &shell, &lease)?;
    let folder = shell.settings.project_folder();
    let outcome = start_services(&shell.compose, folder.as_deref()).await;
    if outcome.ok {
        shell.health.invalidate();
    }
    Ok(outcome)
}

#[tauri::command]
async fn nexus_stop_services(
    webview: tauri::Webview,
    shell: tauri::State<'_, Shell>,
    lease: String,
) -> Result<Outcome, String> {
    check(&webview, &shell, &lease)?;
    let folder = shell.settings.project_folder();
    let outcome = stop_services(&shell.compose, folder.as_deref()).await;
    if outcome.ok {
        shell.health.invalidate();
    }
    Ok(outcome)
}

#[tauri::command]
async fn nexus_pick_project_folder(
    webview: tauri::Webview,
    shell: tauri::State<'_, Shell>,
    lease: String,
) -> Result<Outcome, String> {
    let held = check(&webview, &shell, &lease)?;
    let window = webview.window();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title("Select the Nexus AI project folder")
            .set_parent(&window)
            .pick_folder()
    })
    .await
    .map_err(|error| error.to_string())?;
    // The document that asked may have gone while the dialog was open.
    if !held.current() {
        return Err(DENIED.into());
    }
    let Some(folder) = picked else {
        return Ok(Outcome::failed("cancelled", "No folder was selected."));
    };
    shell
        .settings
        .set_project_folder(&folder)
        .map_err(|error| error.to_string())?;
    let mut outcome = Outcome::succeeded("project-folder-selected", "Project folder selected.");
    outcome.project_folder = Some(folder.to_string_lossy().into_owned());
    Ok(outcome)
}

/// Runs the app until its window closes, then stops the server.
pub fn run(context: tauri::Context, server: Server) {
    let mut server = Some(server);
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            nexus_claim,
            nexus_status,
            nexus_start_services,
            nexus_stop_services,
            nexus_pick_project_folder,
        ])
        .setup(|app| {
            let profile = Profile::resolve(app)?;
            let leases = Leases::default();
            app.manage(Shell {
                leases: leases.clone(),
                settings: Settings::new(&profile.settings),
                health: Health::gateway(),
                compose: Compose::docker(),
            });
            create_main(app, leases, profile.webview)?;
            Ok(())
        })
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            if let Some(server) = server.take() {
                stop(server);
            }
            fail(&format!("Nexus AI failed to start.\n\n{error}"));
        }
    };
    app.run(move |_, event| {
        if let RunEvent::Exit = event
            && let Some(server) = server.take()
        {
            stop(server);
        }
    });
}

// A keep-alive connection held by a dying WebView2 must not keep the
// process alive: the graceful shutdown gets a fixed bound.
fn stop(server: Server) {
    tauri::async_runtime::block_on(async {
        let _ = tokio::time::timeout(SHUTDOWN_BOUND, server.shutdown()).await;
    });
}

pub fn fail(message: &str) -> ! {
    rfd::MessageDialog::new()
        .set_title("Nexus AI")
        .set_description(message)
        .set_level(rfd::MessageLevel::Error)
        .show();
    std::process::exit(1)
}

struct Profile {
    settings: PathBuf,
    webview: Option<PathBuf>,
}

impl Profile {
    // NEXUS_USER_DATA moves the whole profile (settings and WebView2 data),
    // as RC3's settings store honoured it. Without it the settings file is
    // RC3's and WebView2 keeps Tauri's default data folder.
    fn resolve(app: &tauri::App) -> tauri::Result<Self> {
        if let Some(dir) = std::env::var_os("NEXUS_USER_DATA").filter(|d| !d.is_empty()) {
            let dir = PathBuf::from(dir);
            return Ok(Self {
                webview: Some(dir.join("webview2")),
                settings: dir,
            });
        }
        Ok(Self {
            settings: app.path().config_dir()?.join(RC3_PROFILE),
            webview: None,
        })
    }
}

fn create_main(app: &tauri::App, leases: Leases, data: Option<PathBuf>) -> tauri::Result<()> {
    let url = APP_DOCUMENT.parse().expect("APP_DOCUMENT is a URL");
    let page = leases.clone();
    let mut builder = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::External(url))
        .title("Nexus AI")
        .inner_size(1440.0, 900.0)
        .min_inner_size(960.0, 640.0)
        .background_color(Color(0x0A, 0x0B, 0x0D, 0xFF))
        .visible(false)
        // Tauri's handler would swallow HTML5 file drops the app relies on.
        .disable_drag_drop_handler()
        .initialization_script(include_str!("bridge.js"))
        // A refused navigation leaves the document, and its lease, in place.
        // An allowed one replaces it: ContentLoading (PageLoadEvent::Started)
        // then voids the lease before the new document's first script runs.
        .on_navigation(|url| is_allowed_navigation(url.as_str(), APP_ORIGIN))
        .on_page_load(move |window, payload| match payload.event() {
            PageLoadEvent::Started => page.begin_document(),
            PageLoadEvent::Finished => {
                // The bridge shim claims at document creation, before any
                // page script runs: once loading is finished, a document
                // that never claimed (e.g. loaded the wrong URL, then
                // history.replaceState to "/") must not claim later.
                page.end_claim_window();
                let _ = window.show();
            }
        })
        .on_new_window(
            |url, _| match resolve_window_open(url.as_str(), APP_ORIGIN) {
                // Firebase reads the credential back through window.opener, so
                // the popup is allowed rather than denied. It is WebView2's own
                // window and has no IPC.
                WindowOpen::App | WindowOpen::ThirdParty => NewWindowResponse::Allow,
                WindowOpen::External { launch_externally } => {
                    if launch_externally {
                        open_external(url.as_str());
                    }
                    NewWindowResponse::Deny
                }
            },
        )
        .on_download(|webview, event| match event {
            DownloadEvent::Requested { destination, .. } => {
                match save_as(&webview.window(), destination) {
                    Some(path) => {
                        *destination = path;
                        true
                    }
                    None => false,
                }
            }
            _ => true,
        });
    if let Some(data) = data {
        builder = builder.data_directory(data);
    }
    let window = builder.build()?;

    let closed = leases.clone();
    window.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            closed.revoke();
        }
    });
    watch_renderer(&window, leases)?;
    Ok(())
}

// The native Save As, pre-filled with the name the page suggested.
fn save_as(window: &tauri::Window, suggested: &std::path::Path) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_title("Save file")
        .set_parent(window);
    if let Some(dir) = suggested.parent() {
        dialog = dialog.set_directory(dir);
    }
    if let Some(name) = suggested.file_name() {
        dialog = dialog.set_file_name(name.to_string_lossy());
    }
    dialog.save_file()
}

#[cfg(windows)]
fn watch_renderer(window: &tauri::WebviewWindow, leases: Leases) -> tauri::Result<()> {
    use std::sync::{Arc, Mutex};

    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND;
    use webview2_com::ProcessFailedEventHandler;

    // `with_webview` runs its closure on the UI thread and gives back no
    // result of its own, so a registration failure is handed out through
    // this slot and turned into an error below instead of being dropped.
    let registration_failure = Arc::new(Mutex::new(None::<String>));
    let recorded_failure = registration_failure.clone();
    window.with_webview(move |platform| {
        let controller = platform.controller();
        let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(0);
                // SAFETY: `kind` outlives this call and `args` is a live COM
                // reference for its duration.
                let queried = unsafe { args.ProcessFailedKind(&mut kind) };
                if queried.is_ok() && revokes_on_process_failure(kind.0) {
                    leases.revoke();
                }
            }
            Ok(())
        }));
        let mut token = 0i64;
        // SAFETY: `controller`, and the `core` obtained from it, are live COM
        // references for the duration of the calls; WebView2 addrefs the
        // handler on registration; and `token` outlives the registration
        // call that writes it.
        let registered = match unsafe { controller.CoreWebView2() } {
            Ok(core) => unsafe { core.add_ProcessFailed(&handler, &mut token) },
            Err(error) => Err(error),
        };
        if let Err(error) = registered
            && let Ok(mut failure) = recorded_failure.lock()
        {
            *failure = Some(error.to_string());
        }
    })?;
    let failure = registration_failure
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(message) = failure {
        eprintln!("failed to register WebView2 ProcessFailed handler: {message}");
        return Err(std::io::Error::other(message).into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn watch_renderer(_window: &tauri::WebviewWindow, _leases: Leases) -> tauri::Result<()> {
    Ok(())
}

// Only an http(s) URL ever reaches this (WindowOpen::External).
#[cfg(windows)]
fn open_external(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let verb = wide("open");
    let file = wide(url);
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that live until
    // the call returns; the other pointers are documented as optional.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
fn open_external(_url: &str) {}
