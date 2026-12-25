// The main window and the bridge commands (Tasks 2 and 3).
//
// The window loads the app from the loopback server. Every command requires
// the lease of the exact top-level app document (see policy.rs); the Tauri
// capability grants only these commands, only to the "main" window, and no
// core plugin. Popups get no IPC at all: they are WebView2's own windows,
// without Tauri's scripts or protocol handlers.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use nexus_desktop::attendance::edit::{
    Build, IsCurrent, RealStore, RealVerifier, SessionResolver, answer_attendance,
};
use nexus_desktop::attendance::store::{Store, attendance_root};
use nexus_desktop::attendance::worker::{BoxFut, PinnedWorker};
use nexus_desktop::core::lifecycle::OwnershipSink;
use nexus_desktop::core::lifecycle::{CoreHandle, Ownership, PortHolderChecker};
use nexus_desktop::core::session_store::{PRUNE_INTERVAL, prune_loop};
use nexus_desktop::core::standalone::{DEFAULT_VECTORS_PORT, default_vectors_dir};
use nexus_desktop::core::vectors::VectorStore;
use nexus_desktop::core::vectors::routes::COLLECTION;
use nexus_desktop::gateway::{Gateway, serve_gateway};
use nexus_desktop::policy::{
    APP_DOCUMENT, APP_ORIGIN, Leases, MAIN, WindowLease, WindowOpen, is_allowed_navigation,
    resolve_window_open, revokes_on_process_failure,
};
use nexus_desktop::server::Server;
use nexus_desktop::services::{
    AUTH_PORT, CHAT_PORT, COOKBOOK_PORT, COOKBOOK_TLS_PORT, Compose, DesktopConfigs, GATEWAY_PORT,
    GatewayState, Health, Outcome, Settings, start_services, stop_services, with_agent_details,
};
use nexus_desktop::sidecar::{STOP_BOUND, Sidecar, SidecarError, Ticket};
use nexus_desktop::signin::SignIn;

const DENIED: &str = "The desktop bridge is not available in this window.";
const SHUTDOWN_BOUND: Duration = Duration::from_secs(3);
// RC3's Electron userData folder: the settings file is shared with it.
const RC3_PROFILE: &str = "nexus-ai-desktop";

pub struct Shell {
    leases: Leases,
    settings: Settings,
    health: Health,
    compose: Compose,
    gateway: Gateway,
    gateway_server: Arc<Mutex<Option<Server>>>,
    gateway_state: Arc<Mutex<GatewayState>>,
    gateway_stop: Arc<AtomicBool>,
    desktop_configs: DesktopConfigs,
    core: CoreHandle,
    sign_in: SignIn,
    attendance_store: Store,
    attendance_in_flight: Arc<Mutex<HashSet<String>>>,
    sidecar: Arc<Sidecar>,
}

// The app's own folder, where the bundled sidecar lives.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
}

fn local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

async fn start_sidecar(
    shell: &Shell,
    ticket: &Ticket,
    folder: &std::path::Path,
) -> Result<(), SidecarError> {
    let (Some(exe_dir), Some(local_app_data)) = (exe_dir(), local_app_data()) else {
        return Err(SidecarError::Missing);
    };
    shell
        .sidecar
        .start(ticket, &exe_dir, folder, &local_app_data)
        .await
}

/// The bind loop's forwarding-ownership sink: the lifecycle computes
/// the effective allow booleans (sole authority — status never
/// republishes sampled states) and every change restricts or
/// re-allows the gateway's auth/chat forwarding at once, so traffic
/// is never sent to a port whose owner is unknown, foreign,
/// starting, failed, being retired or stopped.
struct GatewayOwnership(Gateway);

impl OwnershipSink for GatewayOwnership {
    fn set_core_ownership(&self, ownership: Ownership) {
        self.0.set_core_ownership(ownership);
    }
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
    // A consistent (folder, generation) snapshot pins everything below:
    // a pick landing between the settings read and the load can never
    // make the stale folder look current. The coordinated path loads
    // (or, on failure, clears) BOTH configurations for the snapshot;
    // a missing/invalid folder fails the gate closed instead of
    // letting health probes dismiss it into an unconfigured app.
    // Forwarding ownership is the lifecycle sink's alone — status
    // never republishes sampled states. If the selection moves while
    // the probes await, the answer is recomputed once for the new
    // snapshot; a second move answers fail-closed without probing,
    // so an obsolete status never reports reachable for a folder
    // that is no longer selected.
    let (mut folder, mut generation) = shell
        .desktop_configs
        .snapshot_with(|| shell.settings.project_folder());
    let mut round = 0;
    loop {
        shell.desktop_configs.try_configure(
            &shell.gateway,
            &shell.core,
            folder.as_deref(),
            generation,
        );
        let auth = shell.core.auth_state();
        let chat = shell.core.chat_state();
        let cookbook = shell.core.cookbook_state();
        let config_detail =
            shell
                .desktop_configs
                .config_detail(&shell.gateway, &shell.core, folder.as_deref());
        let state = *shell
            .gateway_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let health = shell
            .health
            .status_with_states(state, auth, chat, cookbook, config_detail)
            .await;
        if shell.desktop_configs.generation() == generation {
            let health = with_agent_details(
                health,
                shell.sidecar.failure().map(SidecarError::label),
                shell
                    .core
                    .vectors_state()
                    .unavailable_detail("vector", DEFAULT_VECTORS_PORT),
            );
            return Ok(json!({
                "reachable": health.reachable,
                "detail": health.detail,
                "projectFolder": folder.map(|f| f.to_string_lossy().into_owned()),
            }));
        }
        round += 1;
        let (next_folder, next_generation) = shell
            .desktop_configs
            .snapshot_with(|| shell.settings.project_folder());
        folder = next_folder;
        generation = next_generation;
        if round >= 2 {
            let detail = shell
                .desktop_configs
                .config_detail(&shell.gateway, &shell.core, folder.as_deref())
                .unwrap_or_else(|| "The project folder changed. Try again.".to_string());
            return Ok(json!({
                "reachable": false,
                "detail": detail,
                "projectFolder": folder.map(|f| f.to_string_lossy().into_owned()),
            }));
        }
    }
}

#[tauri::command]
async fn nexus_start_services(
    webview: tauri::Webview,
    shell: tauri::State<'_, Shell>,
    lease: String,
) -> Result<Outcome, String> {
    check(&webview, &shell, &lease)?;
    // The sidecar ticket is taken first: a Stop, folder pick or exit from
    // here on supersedes this attempt's agent start, even mid-health-wait.
    let ticket = shell.sidecar.ticket();
    // Pin this attempt to a consistent (folder, generation) snapshot:
    // a folder picked while Compose runs supersedes it, and the
    // coordinator then refuses the late publish (both configs stay
    // cleared until the new folder loads through status()).
    let (folder, generation) = shell
        .desktop_configs
        .snapshot_with(|| shell.settings.project_folder());
    let outcome = start_services(
        &shell.compose,
        folder.as_deref(),
        &shell.gateway,
        &shell.core,
        &shell.desktop_configs,
        generation,
    )
    .await;
    // The agent is the app's sidecar, started once the folder's services
    // are up and only for the folder this attempt selected.
    let outcome = match folder.as_deref() {
        Some(folder) if outcome.ok && shell.desktop_configs.generation() == generation => {
            match start_sidecar(&shell, &ticket, folder).await {
                Ok(()) => outcome,
                Err(error) => Outcome::failed(error.code(), error.label()),
            }
        }
        _ => outcome,
    };
    shell.health.invalidate();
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
    shell.sidecar.stop(STOP_BOUND).await;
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
    // The selection commit (settings write + generation bump + clearing
    // both, serialized in the coordinator) supersedes any in-flight
    // load/Start for the old folder at once; the next status() loads
    // the new folder's configurations (or keeps both cleared).
    shell
        .desktop_configs
        .commit_selection(&shell.gateway, &shell.core, || {
            shell.settings.set_project_folder(&folder)
        })
        .map_err(|error| error.to_string())?;
    // The old folder's agent (running or still starting) goes with it. The
    // epoch is taken right after the commit, so the teardown ends only what
    // started before; a Start for the new folder is never touched.
    let epoch = shell.sidecar.invalidate();
    shell.sidecar.stop_before(epoch, STOP_BOUND).await;
    shell.health.invalidate();
    let mut outcome = Outcome::succeeded("project-folder-selected", "Project folder selected.");
    outcome.project_folder = Some(folder.to_string_lossy().into_owned());
    Ok(outcome)
}

#[tauri::command]
async fn nexus_sign_in(
    webview: tauri::Webview,
    shell: tauri::State<'_, Shell>,
    lease: String,
) -> Result<Value, String> {
    // RC3 answered a caller that was not the app document (or a missing
    // handoff) with this object rather than a rejection: the renderer's
    // generic "sign-in unavailable" path, and never a token.
    let held = match check(&webview, &shell, &lease) {
        Ok(held) => held,
        Err(_) => return Ok(json!({ "ok": false, "code": "unavailable" })),
    };
    let outcome = shell.sign_in.start(held).await;
    serde_json::to_value(outcome).map_err(|error| error.to_string())
}

// --- Attendance commands (Task 6) ----------------------------------------------

fn check_window(
    window: &tauri::WebviewWindow,
    shell: &Shell,
    secret: &str,
) -> Result<WindowLease, String> {
    let url = window.url().map_err(|_| DENIED.to_string())?;
    shell
        .leases
        .check(window.label(), url.as_str(), secret)
        .ok_or_else(|| DENIED.to_string())
}

/// The document guard for one attendance build: the lease held by the
/// exact document that sent the call must still be current.
struct LeaseCurrent(WindowLease);

impl IsCurrent for LeaseCurrent {
    fn is_current(&self) -> BoxFut<'_, bool> {
        let lease = self.0.clone();
        Box::pin(async move { lease.current() })
    }
}

/// The gateway owner for this window, read from its own WebView2 cookie
/// store (the first live use of the Task 3 cookie read).
struct WindowSession {
    window: tauri::WebviewWindow,
    lease: WindowLease,
}

impl SessionResolver for WindowSession {
    fn resolve_owner(&self) -> BoxFut<'_, Option<String>> {
        let window = self.window.clone();
        let lease = self.lease.clone();
        Box::pin(async move {
            #[cfg(windows)]
            {
                resolve_window_owner(&window, &lease).await
            }
            #[cfg(not(windows))]
            {
                let _ = (&window, &lease);
                None
            }
        })
    }
}

fn attendance_build(
    shell: &Shell,
    window: &tauri::WebviewWindow,
    held: &WindowLease,
) -> Arc<Build> {
    Arc::new(Build::new(
        Arc::new(RealStore(shell.attendance_store.clone())),
        Arc::new(WindowSession {
            window: window.clone(),
            lease: held.clone(),
        }),
        Arc::new(PinnedWorker::new()),
        Arc::new(RealVerifier),
        Arc::new(LeaseCurrent(held.clone())),
        Arc::clone(&shell.attendance_in_flight),
    ))
}

// A caller that is not the app document gets RC3's not-authenticated
// object rather than a rejection: the sender guard failed, so the build
// never ran and nothing was read or written.
fn not_authenticated() -> Value {
    json!({ "ok": false, "code": "not-authenticated" })
}

#[tauri::command]
async fn nexus_attendance_open(
    window: tauri::WebviewWindow,
    shell: tauri::State<'_, Shell>,
    lease: String,
    request: Option<Value>,
) -> Result<Value, String> {
    let held = match check_window(&window, &shell, &lease) {
        Ok(held) => held,
        Err(_) => return Ok(not_authenticated()),
    };
    let build = attendance_build(&shell, &window, &held);
    Ok(answer_attendance(async move { build.open(request.as_ref()).await }).await)
}

#[tauri::command]
async fn nexus_attendance_save(
    window: tauri::WebviewWindow,
    shell: tauri::State<'_, Shell>,
    lease: String,
    request: Option<Value>,
) -> Result<Value, String> {
    let held = match check_window(&window, &shell, &lease) {
        Ok(held) => held,
        Err(_) => return Ok(not_authenticated()),
    };
    let build = attendance_build(&shell, &window, &held);
    Ok(answer_attendance(async move { build.save(request.as_ref()).await }).await)
}

#[tauri::command]
async fn nexus_attendance_edit(
    window: tauri::WebviewWindow,
    shell: tauri::State<'_, Shell>,
    lease: String,
    request: Option<Value>,
) -> Result<Value, String> {
    let held = match check_window(&window, &shell, &lease) {
        Ok(held) => held,
        Err(_) => return Ok(not_authenticated()),
    };
    let build = attendance_build(&shell, &window, &held);
    Ok(answer_attendance(async move { build.edit(request.as_ref()).await }).await)
}

#[tauri::command]
fn nexus_sign_in_cancel(
    webview: tauri::Webview,
    shell: tauri::State<'_, Shell>,
    lease: String,
) -> Result<Value, String> {
    let held = match check(&webview, &shell, &lease) {
        Ok(held) => held,
        Err(_) => return Ok(json!({ "ok": false, "code": "unavailable" })),
    };
    Ok(json!({ "ok": shell.sign_in.cancel(&held) }))
}

/// Runs the app until its window closes, then stops every server. The
/// gateway (8005) and the core pair (8001/8002) are bound in the
/// background by `setup`: a held port must never stop the window from
/// opening.
pub fn run(
    context: tauri::Context,
    server: Server,
    sign_in: SignIn,
    gateway: Gateway,
    core: CoreHandle,
) {
    let mut server = Some(server);
    let gateway_state = Arc::new(Mutex::new(GatewayState::Starting));
    let gateway_server = Arc::new(Mutex::new(None::<Server>));
    let gateway_stop = Arc::new(AtomicBool::new(false));
    // The desktop starts with forwarding revoked: ownership is only
    // ever granted by a validated core port state (the sink below and
    // each status()), never by default. The standalone gateway binary
    // does not do this and keeps forwarding freely.
    gateway.set_core_ownership(Ownership::default());
    let listener_gateway = gateway.clone();
    let listener_state = gateway_state.clone();
    let listener_server = gateway_server.clone();
    let listener_stop = gateway_stop.clone();
    let listener_core = core.clone();
    let listener_ownership = gateway.clone();
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            nexus_claim,
            nexus_status,
            nexus_start_services,
            nexus_stop_services,
            nexus_pick_project_folder,
            nexus_sign_in,
            nexus_sign_in_cancel,
            nexus_attendance_open,
            nexus_attendance_save,
            nexus_attendance_edit,
        ])
        .setup(move |app| {
            let profile = Profile::resolve(app)?;
            let leases = Leases::default();
            // `<userData>/attendance`, where the profile's settings live in
            // RC3's userData folder. Never an empty path: the store refuses
            // one, and the fallback is RC3's relative profile name.
            let attendance_root_path = {
                let root = attendance_root(profile.settings.clone());
                if root.as_os_str().is_empty() {
                    attendance_root(RC3_PROFILE)
                } else {
                    root
                }
            };
            spawn_gateway_listener(
                listener_gateway,
                Compose::docker(),
                listener_state.clone(),
                listener_server.clone(),
                listener_stop.clone(),
            );
            listener_core.set_ownership_sink(Arc::new(GatewayOwnership(listener_ownership)));
            spawn_core_listener(listener_core, Compose::docker());
            // The app owns the one session store (shared by the core's auth
            // and the gateway), so it prunes it hourly.
            let desktop_configs = DesktopConfigs::new();
            tauri::async_runtime::spawn(prune_loop(desktop_configs.sessions(), PRUNE_INTERVAL));
            // The vector service starts once, inside the runtime, on the
            // store under %LOCALAPPDATA%\Nexus AI\Vectors. Without
            // LOCALAPPDATA (or if the store cannot open) it is marked failed
            // and status reports it; there is no fallback folder.
            let vectors_core = core.clone();
            tauri::async_runtime::spawn(async move {
                let Some(dir) = default_vectors_dir(std::env::var_os("LOCALAPPDATA").as_deref())
                else {
                    vectors_core.fail_vectors();
                    return;
                };
                let opened =
                    tokio::task::spawn_blocking(move || VectorStore::open(&dir, COLLECTION)).await;
                match opened {
                    Ok(Ok(store)) => {
                        vectors_core.start_vectors(DEFAULT_VECTORS_PORT, Arc::new(store));
                    }
                    _ => vectors_core.fail_vectors(),
                }
            });
            app.manage(Shell {
                leases: leases.clone(),
                settings: Settings::new(&profile.settings),
                health: Health::services(),
                compose: Compose::docker(),
                gateway,
                gateway_server: listener_server,
                gateway_state: listener_state,
                gateway_stop: listener_stop,
                desktop_configs,
                core,
                sign_in: sign_in.clone(),
                attendance_store: Store::new(attendance_root_path),
                attendance_in_flight: Arc::new(Mutex::new(HashSet::new())),
                sidecar: Arc::new(Sidecar::new()),
            });
            create_main(app, leases, profile.webview, sign_in)?;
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
    app.run(move |app, event| {
        if let RunEvent::Exit = event {
            // Stop the bind-retry loop first: left running it would keep
            // spawning `docker ps` (and hold the runtime) past exit.
            if let Some(shell) = app.try_state::<Shell>() {
                shell.gateway_stop.store(true, Ordering::SeqCst);
                shell.sidecar.invalidate();
                shell.core.stop();
            }
            if let Some(server) = server.take() {
                stop(server);
            }
            if let Some(shell) = app.try_state::<Shell>() {
                let gateway_server = shell
                    .gateway_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(gateway_server) = gateway_server {
                    stop(gateway_server);
                }
                let core = shell.core.clone();
                let sidecar = shell.sidecar.clone();
                // The sidecar stops alongside the core servers, so exit
                // takes at most the longer bound. Its Job Object ends the
                // agent's process tree even if this is cut short.
                tauri::async_runtime::block_on(async {
                    tokio::join!(
                        core.shutdown_servers_bounded(SHUTDOWN_BOUND),
                        sidecar.stop(STOP_BOUND),
                    );
                });
            }
        }
    });
}

fn set_gateway_state(state: &Arc<Mutex<GatewayState>>, next: GatewayState) {
    *state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
}

/// Binds the gateway on 8005 in the background, retrying every 2 s until it
/// binds. A port held by the old Docker gateway is not a launch failure:
/// the state records who holds it (one `docker ps` per retry cycle, off the
/// UI thread) and `status()` shows the matching detail until Start services
/// retires that container and a retry binds.
fn spawn_gateway_listener(
    gateway: Gateway,
    compose: Compose,
    state: Arc<Mutex<GatewayState>>,
    server_slot: Arc<Mutex<Option<Server>>>,
    stop: Arc<AtomicBool>,
) {
    tauri::async_runtime::spawn(async move {
        while !stop.load(Ordering::SeqCst) {
            match serve_gateway(gateway.clone(), GATEWAY_PORT).await {
                Ok(server) => {
                    *state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        GatewayState::Listening;
                    *server_slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(server);
                    return;
                }
                Err(error) => {
                    if error.kind() == std::io::ErrorKind::AddrInUse {
                        // Say so at once; the docker check below refines who
                        // holds it, and status() must not wait on `docker ps`
                        // (or keep showing the previous state) until it does.
                        set_gateway_state(
                            &state,
                            GatewayState::PortBusy {
                                by_docker_gateway: false,
                            },
                        );
                        if compose.docker_gateway_holds_port().await {
                            set_gateway_state(
                                &state,
                                GatewayState::PortBusy {
                                    by_docker_gateway: true,
                                },
                            );
                        }
                    } else {
                        set_gateway_state(&state, GatewayState::Failed);
                    }
                    // Retry every 2 s, in slices so Exit stops promptly.
                    for _ in 0..20 {
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    });
}

/// Binds the core pair (8001/8002) in the background via the handle's
/// retry loop, started before the window like the gateway: ports held
/// by the old Docker containers are not a launch failure — the handle
/// records who holds each port and `status()` shows the matching
/// detail until Start services retires those containers.
fn spawn_core_listener(core: CoreHandle, compose: Compose) {
    let checker: Arc<dyn PortHolderChecker> = Arc::new(compose);
    tauri::async_runtime::spawn(async move {
        core.run_bind_loop(
            AUTH_PORT,
            CHAT_PORT,
            (COOKBOOK_PORT, COOKBOOK_TLS_PORT),
            checker,
        )
        .await;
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

fn create_main(
    app: &tauri::App,
    leases: Leases,
    data: Option<PathBuf>,
    sign_in: SignIn,
) -> tauri::Result<()> {
    let url = APP_DOCUMENT.parse().expect("APP_DOCUMENT is a URL");
    let page = leases.clone();
    let page_sign_in = sign_in.clone();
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
            // A reload or navigation replaces the document that started a
            // sign-in: its pending attempt is cancelled rather than allowed
            // to resolve into a page that no longer exists (RC3 main.js).
            PageLoadEvent::Started => {
                page.begin_document();
                page_sign_in.cancel_current();
            }
            PageLoadEvent::Finished => {
                // The bridge shim claims at document creation, before any
                // page script runs, but over async IPC that can land just
                // after this event: it gets CLAIM_GRACE more. After that, a
                // document that never claimed (e.g. loaded the wrong URL,
                // then history.replaceState to "/") must not claim later.
                page.document_loaded();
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
    let closed_sign_in = sign_in.clone();
    window.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            closed.revoke();
            closed_sign_in.cancel_current();
        }
    });
    watch_renderer(&window, leases, sign_in)?;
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

// The gateway owner for a lease, read from this window's own WebView2 cookie
// store. Task 6 is the first caller; in Task 3 nothing can reach this from
// the renderer, by design — session identity must stay a native decision.
#[cfg(windows)]
async fn resolve_window_owner(
    window: &tauri::WebviewWindow,
    lease: &WindowLease,
) -> Option<String> {
    let cookie = session_cookie(window).await;
    nexus_desktop::session::resolve_owner(lease, cookie).await
}

// Asks WebView2's cookie manager for the cookies of the gateway session
// endpoint and returns only the `sessionId` value. Registration runs on the
// UI thread (`with_webview` posts it there and returns as soon as the call
// is made); the manager's completion callback then arrives on that same
// thread and answers over the channel, while this caller waits off it —
// blocking the UI thread here would deadlock the callback.
#[cfg(windows)]
async fn session_cookie(window: &tauri::WebviewWindow) -> Option<String> {
    use std::sync::{Arc, Mutex};

    use webview2_com::GetCookiesCompletedHandler;

    // A oneshot sender cannot be cloned, so the one sender sits in a slot:
    // the completion callback takes it to answer, and the registration path
    // takes it to answer None when the call itself fails.
    fn take_sender(
        slot: &Mutex<Option<tokio::sync::oneshot::Sender<Option<String>>>>,
    ) -> Option<tokio::sync::oneshot::Sender<Option<String>>> {
        slot.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    let slot = Arc::new(Mutex::new(Some(tx)));
    let handler_slot = slot.clone();
    let _ = window.with_webview(move |platform| {
        use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2;
        use windows_core::{Interface as _, PCWSTR};

        let registered = (|| -> Result<(), String> {
            let controller = platform.controller();
            // SAFETY: `controller`, and the `core` obtained from it, are live
            // COM references for the duration of these calls, on the UI
            // thread that owns the WebView2 controller.
            let core = unsafe { controller.CoreWebView2() }.map_err(|error| error.to_string())?;
            let core2: ICoreWebView2_2 = core.cast().map_err(|error| error.to_string())?;
            // SAFETY: `core2` is a live COM reference on the UI thread that
            // owns the controller; the returned manager is an owned COM
            // reference, used only within this closure.
            let manager = unsafe { core2.CookieManager() }.map_err(|error| error.to_string())?;
            let handler = GetCookiesCompletedHandler::create(Box::new(move |error, list| {
                let value = session_cookie_from_list(error, list);
                if let Some(sender) = take_sender(&handler_slot) {
                    let _ = sender.send(value);
                }
                Ok(())
            }));
            let uri: Vec<u16> = nexus_desktop::session::SESSION_ENDPOINT
                .encode_utf16()
                .chain(Some(0))
                .collect();
            // SAFETY: `uri` is a NUL-terminated UTF-16 buffer that lives
            // until the call returns; `handler` is a live COM object and
            // WebView2 retains it until the completion callback runs.
            unsafe { manager.GetCookies(PCWSTR::from_raw(uri.as_ptr()), &handler) }
                .map_err(|error| error.to_string())
        })();
        if registered.is_err()
            && let Some(sender) = take_sender(&slot)
        {
            let _ = sender.send(None);
        }
    });
    tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
}

// The `sessionId` value in a cookie list, if present: only that cookie's
// name and value are ever read out of the manager, and neither is logged.
#[cfg(windows)]
fn session_cookie_from_list(
    error: windows_core::Result<()>,
    list: Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2CookieList>,
) -> Option<String> {
    use windows_core::PWSTR;

    if error.is_err() {
        return None;
    }
    let list = list?;
    let mut count = 0u32;
    // SAFETY: `count` outlives the call; `list` is a live COM reference.
    unsafe { list.Count(&mut count).ok()? };
    for index in 0..count {
        // SAFETY: `index` is below the reported count and the result is a
        // live COM reference owned by this loop iteration.
        let cookie = unsafe { list.GetValueAtIndex(index).ok()? };
        let mut name = PWSTR::null();
        // SAFETY: `name` outlives the call and receives a CoTaskMem string
        // that `take_pwstr` copies out and frees.
        unsafe { cookie.Name(&mut name).ok()? };
        if webview2_com::take_pwstr(name) != nexus_desktop::session::SESSION_COOKIE {
            continue;
        }
        let mut value = PWSTR::null();
        // SAFETY: as above, for the value this one cookie.
        unsafe { cookie.Value(&mut value).ok()? };
        let value = webview2_com::take_pwstr(value);
        return (!value.is_empty()).then_some(value);
    }
    None
}

#[cfg(windows)]
fn watch_renderer(
    window: &tauri::WebviewWindow,
    leases: Leases,
    sign_in: SignIn,
) -> tauri::Result<()> {
    use std::sync::{Arc, Mutex};

    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND;
    use webview2_com::ProcessFailedEventHandler;

    // `with_webview` runs its closure on the UI thread and gives back no
    // result of its own, so a registration failure is handed out through
    // this slot and turned into an error below instead of being dropped.
    let registration_failure = Arc::new(Mutex::new(None::<String>));
    let recorded_failure = registration_failure.clone();
    let handler_sign_in = sign_in.clone();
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
                    // The document that owned a sign-in attempt is gone with
                    // its renderer (RC3's render-process-gone cancel).
                    handler_sign_in.cancel_current();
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
fn watch_renderer(
    _window: &tauri::WebviewWindow,
    _leases: Leases,
    _sign_in: SignIn,
) -> tauri::Result<()> {
    Ok(())
}

// Only an http(s) URL ever reaches this (WindowOpen::External). The shell
// call itself lives with the sign-in launcher, which falls back to the
// default browser the same way.
fn open_external(url: &str) {
    let _ = nexus_desktop::signin::open_external(url);
}
