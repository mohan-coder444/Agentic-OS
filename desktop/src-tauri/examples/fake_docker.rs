// A stand-in for `docker` used by tests/verifier.rs and, as a sentinel that
// must stay unused, by the Tauri smoke. It records its working folder and
// arguments, then behaves as NEXUS_FAKE_DOCKER asks. It never runs anything
// else.

use std::io::Write;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let log = std::env::var_os("NEXUS_FAKE_DOCKER_LOG");
    let append = |line: &str| {
        if let Some(path) = &log {
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .expect("log");
            writeln!(file, "{line}").expect("log");
        }
    };
    let cwd = std::env::current_dir().expect("cwd");
    append(&format!("{}\t{}", cwd.display(), args.join("|")));
    // Opt-in environment recording for the stop-placeholder tests: presence
    // only (the placeholder literal or "set"), never an arbitrary value.
    if std::env::var_os("NEXUS_FAKE_DOCKER_RECORD_ENV").is_some() {
        let recorded = match std::env::var("NEXUS_SERVICE_KEY") {
            Ok(value) if value == "stop-only-placeholder" => "stop-only-placeholder".to_string(),
            Ok(_) => "set".to_string(),
            Err(_) => "unset".to_string(),
        };
        append(&format!("env\tNEXUS_SERVICE_KEY={recorded}"));
    }
    if std::env::var_os("NEXUS_FAKE_DOCKER_RECORD_COOKBOOK_CA").is_some() {
        let path = std::env::var("NEXUS_COOKBOOK_CA_FILE").unwrap_or_else(|_| "unset".into());
        append(&format!("env\tNEXUS_COOKBOOK_CA_FILE={path}"));
        let fingerprint =
            std::env::var("NEXUS_COOKBOOK_CA_SHA256").unwrap_or_else(|_| "unset".into());
        append(&format!("env\tNEXUS_COOKBOOK_CA_SHA256={fingerprint}"));
    }

    // Which executable ran, and the two folders leading its PATH, for the
    // verifier tests: `exe <verb> <own path> <first PATH entry> <second>`.
    if std::env::var_os("NEXUS_FAKE_DOCKER_RECORD_EXE").is_some() {
        let exe = std::env::current_exe().expect("own path");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = std::env::split_paths(&path);
        let first = dirs.next().unwrap_or_default();
        let second = dirs.next().unwrap_or_default();
        append(&format!(
            "exe\t{}\t{}\t{}\t{}",
            args.first().map(String::as_str).unwrap_or_default(),
            exe.display(),
            first.display(),
            second.display()
        ));
    }

    // `docker ps` (the port-holder checks): the publish port's variable
    // carries the simulated holder — NEXUS_FAKE_DOCKER_PS_AUTH for 8001,
    // NEXUS_FAKE_DOCKER_PS_CHAT for 8002, the legacy generic
    // NEXUS_FAKE_DOCKER_PS for 8005 — or nothing when unset or empty.
    // A `--format {{.Ports}}` query answers like real docker: a host
    // publish mapping (`127.0.0.1:8001->8001/tcp`), or a bare exposed
    // port (`8001/tcp`, no arrow) when the variable is "exposed-only".
    if args.first().map(String::as_str) == Some("ps") {
        // `ps-hang` sleeps, so a caller-side timeout has something to cut.
        if std::env::var("NEXUS_FAKE_DOCKER").as_deref() == Ok("ps-hang") {
            std::thread::sleep(Duration::from_secs(5));
        }
        let publish = args.iter().find_map(|arg| arg.strip_prefix("publish="));
        let env_name = match publish {
            Some("8001") => "NEXUS_FAKE_DOCKER_PS_AUTH",
            Some("8002") => "NEXUS_FAKE_DOCKER_PS_CHAT",
            _ => "NEXUS_FAKE_DOCKER_PS",
        };
        if let Ok(name) = std::env::var(env_name)
            && !name.trim().is_empty()
        {
            if args.iter().any(|arg| arg.contains("Ports")) {
                let port = publish.unwrap_or_default();
                match name.as_str() {
                    "exposed-only" => println!("{port}/tcp"),
                    "wrong-interface" => println!("10.0.0.1:{port}->{port}/tcp"),
                    "wrong-container-port" => println!("127.0.0.1:{port}->9999/tcp"),
                    "udp" => println!("127.0.0.1:{port}->{port}/udp"),
                    _ if port == "8005" => println!("0.0.0.0:8005->8000/tcp"),
                    _ => println!("127.0.0.1:{port}->{port}/tcp"),
                }
            } else {
                println!("{name}");
            }
        }
        return;
    }

    match std::env::var("NEXUS_FAKE_DOCKER").as_deref() {
        Ok("rm-no-service") if args.iter().any(|arg| arg == "rm") => {
            eprintln!("no such service: gateway");
            std::process::exit(1);
        }
        Ok("rm-no-service") => println!("Container nexus-gateway  Started"),
        Ok("ok") => println!("Container nexus-gateway  Started"),
        Ok("daemon-down") => {
            eprintln!(
                "Cannot connect to the Docker daemon at npipe:////./pipe/docker_engine. Is the docker daemon running?"
            );
            std::process::exit(1);
        }
        Ok("fail") => {
            eprintln!("  no configuration file provided: not found  \n");
            std::process::exit(14);
        }
        Ok("diagnostics-fail") => {
            eprintln!(
                "{}",
                std::env::var("NEXUS_FAKE_DOCKER_DIAGNOSTICS")
                    .unwrap_or_else(|_| "synthetic compose failure".into())
            );
            std::process::exit(1);
        }
        Ok("fail-silent") => std::process::exit(1),
        // `run --pull=never` without the local image: docker's own exit code.
        Ok("missing-image") => {
            eprintln!(
                "docker: Error response from daemon: No such image: nexus-attendance-runner:desktop-v1."
            );
            std::process::exit(125);
        }
        Ok("hang") => {
            std::thread::sleep(Duration::from_secs(2));
            append("done");
        }
        other => {
            eprintln!("fake docker: unknown behavior {other:?}");
            std::process::exit(2);
        }
    }
}
