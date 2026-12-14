// A stand-in for `docker` used by tests/services.rs. It records its working
// folder and arguments, then behaves as NEXUS_FAKE_DOCKER asks. It never runs
// anything else.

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

    match std::env::var("NEXUS_FAKE_DOCKER").as_deref() {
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
        Ok("fail-silent") => std::process::exit(1),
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
