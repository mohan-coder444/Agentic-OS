// Standalone gateway: RC3's Node gateway served from the Rust core,
// without Tauri or a window. Prints exactly `ready` on stdout once
// listening; nothing else ever goes to stdout, and no secret is printed.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use axum::http::Uri;
use nexus_desktop::gateway::{DEFAULT_ORIGINS, Gateway, GatewayConfig, Upstreams, serve_gateway};

struct Args {
    port: u16,
    env_file: PathBuf,
    root_env: PathBuf,
    redis_host: String,
    redis_port: u16,
    auth: Uri,
    chat: Uri,
    agent: Uri,
    cookbook: Uri,
    origins: Vec<String>,
}

fn fail_flag(flag: &str) -> ! {
    eprintln!("nexus-gateway: missing or invalid value for {flag}");
    std::process::exit(2);
}

fn parse_uri(flag: &str, value: &str) -> Uri {
    match value.parse::<Uri>() {
        Ok(uri) if uri.scheme().is_some() && uri.authority().is_some() => uri,
        _ => fail_flag(flag),
    }
}

fn parse_args() -> Args {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut port: Option<u16> = None;
    let mut env_file: Option<PathBuf> = None;
    let mut root_env: Option<PathBuf> = None;
    let mut redis: Option<(String, u16)> = None;
    let mut auth: Option<Uri> = None;
    let mut chat: Option<Uri> = None;
    let mut agent: Option<Uri> = None;
    let mut cookbook: Option<Uri> = None;
    let mut origins: Option<Vec<String>> = None;

    let mut i = 0;
    while i < raw.len() {
        let flag = raw[i].as_str();
        let value = |i: &mut usize, flag: &str| -> String {
            *i += 1;
            match raw.get(*i) {
                Some(value) => value.clone(),
                None => fail_flag(flag),
            }
        };
        match flag {
            "--port" => {
                let v = value(&mut i, flag);
                port = Some(v.parse().unwrap_or_else(|_| fail_flag(flag)));
            }
            "--env-file" => env_file = Some(PathBuf::from(value(&mut i, flag))),
            "--root-env" => root_env = Some(PathBuf::from(value(&mut i, flag))),
            "--redis" => {
                let v = value(&mut i, flag);
                let Some((host, port_str)) = v.rsplit_once(':') else {
                    fail_flag(flag)
                };
                match port_str.parse::<u16>() {
                    Ok(p) if !host.is_empty() => redis = Some((host.to_string(), p)),
                    _ => fail_flag(flag),
                }
            }
            "--auth" => auth = Some(parse_uri(flag, &value(&mut i, flag))),
            "--chat" => chat = Some(parse_uri(flag, &value(&mut i, flag))),
            "--agent" => agent = Some(parse_uri(flag, &value(&mut i, flag))),
            "--cookbook" => cookbook = Some(parse_uri(flag, &value(&mut i, flag))),
            "--origins" => {
                let v = value(&mut i, flag);
                origins = Some(
                    v.split(',')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .map(ToString::to_string)
                        .collect(),
                );
            }
            other => {
                eprintln!("nexus-gateway: unknown argument {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let (redis_host, redis_port) = match redis {
        Some(pair) => pair,
        None => fail_flag("--redis"),
    };
    Args {
        port: match port {
            Some(p) => p,
            None => fail_flag("--port"),
        },
        env_file: match env_file {
            Some(p) => p,
            None => fail_flag("--env-file"),
        },
        root_env: match root_env {
            Some(p) => p,
            None => fail_flag("--root-env"),
        },
        redis_host,
        redis_port,
        auth: match auth {
            Some(u) => u,
            None => fail_flag("--auth"),
        },
        chat: match chat {
            Some(u) => u,
            None => fail_flag("--chat"),
        },
        agent: match agent {
            Some(u) => u,
            None => fail_flag("--agent"),
        },
        cookbook: match cookbook {
            Some(u) => u,
            None => fail_flag("--cookbook"),
        },
        origins: origins.unwrap_or_else(|| DEFAULT_ORIGINS.iter().map(|s| s.to_string()).collect()),
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    let args = parse_args();
    let config = match GatewayConfig::from_env_files(
        &args.env_file,
        &args.root_env,
        (&args.redis_host, args.redis_port),
        Upstreams {
            auth: args.auth,
            chat: args.chat,
            agent: args.agent,
            cookbook: args.cookbook,
        },
        args.origins,
    ) {
        Ok(config) => config,
        Err(error) => {
            // ConfigError names the file and variable, never a value.
            eprintln!("nexus-gateway: {error}");
            return ExitCode::from(2);
        }
    };

    let gateway = Gateway::new();
    gateway.configure(config);
    if !gateway.is_configured() {
        eprintln!("nexus-gateway: configuration was refused (empty secret)");
        return ExitCode::from(2);
    }

    let server = match serve_gateway(gateway, args.port).await {
        Ok(server) => server,
        Err(error) => {
            eprintln!("nexus-gateway: {error}");
            return ExitCode::from(3);
        }
    };

    println!("ready");
    let _ = std::io::stdout().flush();

    // Stop when stdin closes. Ctrl+C needs no handler: the default
    // termination is the stop, and rust-anything kills the whole tree.
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 64];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = shutdown_tx.send(true);
    });
    let _ = shutdown_rx.wait_for(|closed| *closed).await;

    server.shutdown().await;
    ExitCode::SUCCESS
}
