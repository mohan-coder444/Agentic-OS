// Nexus AI desktop: the Tauri shell.
//
// Both loopback listeners are bound before any window exists, so a failed
// bind never shows a window that could load another program's page.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use nexus_desktop::server::{Assets, Callback, DEFAULT_PORT, serve};

mod window;

fn main() {
    let server = match tauri::async_runtime::block_on(serve(Assets::embedded(), Callback::none())) {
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
    window::run(tauri::generate_context!(), server);
}
