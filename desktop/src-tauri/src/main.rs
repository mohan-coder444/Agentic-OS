// Nexus AI desktop: the Tauri shell.
//
// The UI server is bound before any window exists, so a failed bind never
// shows a window that could load another program's page. The gateway on
// port 8005 and the core pair on 8001/8002 are bound later, in the
// background (window.rs): the old Docker containers may still hold those
// ports, and the window must still open — the listeners retry until
// Start services retires them.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use nexus_desktop::core::lifecycle::CoreHandle;
use nexus_desktop::gateway::Gateway;
use nexus_desktop::server::{Assets, Callback, DEFAULT_PORT, serve};
use nexus_desktop::signin::SignIn;

mod window;

fn main() {
    // The sign-in handoff exists before the server does, so the callback the
    // server is configured with is the same attempt the window's commands
    // start and cancel. The server still binds before any window exists.
    let sign_in = SignIn::new(DEFAULT_PORT);
    let callback_sign_in = sign_in.clone();
    let callback = Callback::new(move |payload| callback_sign_in.complete(payload));
    let server = match tauri::async_runtime::block_on(serve(Assets::embedded(), callback)) {
        Ok(server) => server,
        Err(error) => {
            let cause = if error.kind() == std::io::ErrorKind::AddrInUse {
                format!("Another program is already using port {DEFAULT_PORT}.")
            } else {
                "The local interface server could not start.".to_string()
            };
            window::fail(&format!("{cause}\n\n{error}"));
        }
    };
    // Unconfigured at first: `/api` answers and everything else is 503
    // (gateway) or refused (core) until a project folder's config is
    // loaded (start/status).
    let gateway = Gateway::new();
    let core = CoreHandle::new();
    window::run(tauri::generate_context!(), server, sign_in, gateway, core);
}
