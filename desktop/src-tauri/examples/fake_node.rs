// A stand-in for the agent's `node.exe` used by tests/sidecar.rs. It is run
// as `fake_node <index.js>` with only the environment the sidecar passes, and
// behaves as FAKE_NODE_MODE asks. It never runs the real agent.
//
// serve (default)  answer every request on 127.0.0.1:PORT with 200
// exit-after-ms=N  serve, then exit with code 3 after N ms
// never-healthy    never bind PORT
// delay-ms=N        bind PORT only after N ms (a cold Node start), then serve
// no-marker        serve without the agent's start line
// flood            write FAKE_NODE_FLOOD_MIB MiB to stdout, then serve
// grandchild       start a copy in `beacon` mode, then serve
// beacon           only listen on FAKE_NODE_BEACON_PORT
//
// FAKE_NODE_GRACEFUL=<file> makes any mode exit 0 on stdin EOF after writing
// "drained" to the file; without it stdin is ignored (the forced case).
// FAKE_NODE_STARTS=<file> gets one line per process start.
//
// FAKE_NODE_BEACON_PORT, when set, is also listened on by the serving modes
// so a test can tell whether this process is still alive. FAKE_NODE_RECORD
// names a file that receives the presence (never the value) of a few
// environment variables.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

fn main() {
    // First, before anything else runs: is this process already in a job?
    let in_job = in_job();
    let mode = std::env::var("FAKE_NODE_MODE").unwrap_or_else(|_| "serve".into());
    if let Ok(starts) = std::env::var("FAKE_NODE_STARTS") {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(starts)
            .expect("starts");
        writeln!(file, "start").expect("starts");
    }
    if let Ok(marker) = std::env::var("FAKE_NODE_GRACEFUL") {
        // Like the agent under NEXUS_AGENT_DESKTOP: exit once stdin ends.
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            std::fs::write(marker, "drained").expect("marker");
            std::process::exit(0);
        });
    }
    if let Ok(record) = std::env::var("FAKE_NODE_RECORD") {
        let mut lines = vec![
            format!("IN_JOB={}", if in_job { "yes" } else { "no" }),
            format!(
                "NEXUS_AGENT_DESKTOP={}",
                std::env::var("NEXUS_AGENT_DESKTOP").unwrap_or_else(|_| "absent".into())
            ),
        ];
        for key in [
            "PATH",
            "USERPROFILE",
            "NEXUS_SIDECAR_TEST_INHERITED",
            "PORT",
            "OPENAI_API_KEY",
        ] {
            let state = if std::env::var_os(key).is_some() {
                "present"
            } else {
                "absent"
            };
            lines.push(format!("{key}={state}"));
        }
        std::fs::write(record, lines.join("\n")).expect("record");
    }
    if mode == "beacon" {
        beacon();
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
    if mode == "grandchild" {
        let exe = std::env::current_exe().expect("exe");
        let mut child = std::process::Command::new(exe);
        child
            .env_clear()
            .env("FAKE_NODE_MODE", "beacon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Ok(port) = std::env::var("FAKE_NODE_GRANDCHILD_BEACON_PORT") {
            child.env("FAKE_NODE_BEACON_PORT", port);
        }
        if let Ok(root) = std::env::var("SystemRoot") {
            child.env("SystemRoot", root);
        }
        let mut grandchild = child.spawn().expect("grandchild");
        std::thread::spawn(move || grandchild.wait());
    } else {
        beacon();
    }
    if mode == "never-healthy" {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
    if mode == "flood" {
        let mib: usize = std::env::var("FAKE_NODE_FLOOD_MIB")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(7);
        let line = [b'x'; 1023];
        let mut out = std::io::stdout().lock();
        for _ in 0..mib * 1024 {
            out.write_all(&line).expect("stdout");
            out.write_all(b"\n").expect("stdout");
        }
        out.flush().expect("stdout");
    }
    if let Some(ms) = mode.strip_prefix("exit-after-ms=") {
        let ms: u64 = ms.parse().expect("ms");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            std::process::exit(3);
        });
    }
    if let Some(ms) = mode.strip_prefix("delay-ms=") {
        std::thread::sleep(Duration::from_millis(ms.parse().expect("ms")));
    }
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .expect("PORT");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("bind PORT");
    // The line the real agent prints once both of its listeners are bound.
    if mode != "no-marker" {
        println!("agent started at {port}");
    }
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    }
}

#[cfg(windows)]
fn in_job() -> bool {
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut result = 0;
    // SAFETY: the pseudo handle needs no closing; a null job asks about any
    // job, and `result` is a live BOOL.
    let ok = unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut result) };
    ok != 0 && result != 0
}

#[cfg(not(windows))]
fn in_job() -> bool {
    false
}

fn beacon() {
    if let Ok(port) = std::env::var("FAKE_NODE_BEACON_PORT") {
        let port: u16 = port.parse().expect("beacon port");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("bind beacon");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
    }
}
