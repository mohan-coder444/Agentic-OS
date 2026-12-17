// Standalone core: the auth and chat services served from the Rust
// core in one process, without Tauri or a window. Prints exactly
// `ready` on stdout once both listeners are up; nothing else ever
// goes to stdout, and no secret is printed. Secrets come from the
// env files named by flags and from the `MONGO_URI` environment
// variable — never from the command line.
//
// `--replay` refuses any database but `nexus_rust_record` (before any
// network use) and verifies tokens against a certificate source that
// always fails without contacting Google: real Google tokens cannot
// be recorded, so the replay only exercises rejected tokens.

use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::Arc;

use nexus_desktop::core::auth::{AuthState, auth_router};
use nexus_desktop::core::chat::{ChatState, MongoChatStore, chat_router};
use nexus_desktop::core::db::Db;
use nexus_desktop::core::firebase::{GoogleVerifier, IdTokenVerifier, UnavailableCertSource};
use nexus_desktop::core::standalone::{
    check_replay_database, load_core_config, mongo_uri_from_env, parse_core_args, serve_core,
};
use nexus_desktop::gateway::session::RedisClient;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_core_args(&raw) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            return ExitCode::from(2);
        }
    };

    let env_project_id = std::env::var("FIREBASE_PROJECT_ID").ok();
    // Config errors name the file and variable, never a value.
    let config = match load_core_config(
        &args.gateway_env,
        &args.root_env,
        (&args.redis_host, args.redis_port),
        args.project_id.as_deref(),
        env_project_id.as_deref(),
    ) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            return ExitCode::from(2);
        }
    };

    let env_mongo_uri = std::env::var("MONGO_URI").ok();
    let mongo_uri = match mongo_uri_from_env(env_mongo_uri.as_deref()) {
        Ok(uri) => uri,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            return ExitCode::from(2);
        }
    };

    // The replay guard runs on the URI alone, before any DNS or
    // connection work; `Db::connect` enforces the same rule.
    if let Err(error) = check_replay_database(mongo_uri.as_str(), args.replay) {
        eprintln!("nexus-core: {error}");
        return ExitCode::from(2);
    }
    let db = match Db::connect(&mongo_uri, args.replay).await {
        Ok(db) => db,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            return ExitCode::from(2);
        }
    };
    // Decision 12: verify the four Mongoose indexes — create only the
    // missing ones, leave differently-optioned ones alone.
    if let Err(error) = db.ensure_indexes().await {
        eprintln!("nexus-core: {error}");
        return ExitCode::from(2);
    }

    let verifier: Arc<dyn IdTokenVerifier> = if args.replay {
        Arc::new(GoogleVerifier::new(
            config.project_id.clone(),
            Arc::new(UnavailableCertSource),
        ))
    } else {
        Arc::new(GoogleVerifier::with_google_certs(config.project_id.clone()))
    };
    // One `Db` and one Redis client, shared across the two services:
    // `Db` clones share its client and pool, and only auth talks to
    // Redis (sessions), so the single client moves into its state.
    let redis = RedisClient::new(config.redis.clone());
    let auth_state = AuthState::with_db(
        db.clone(),
        redis,
        config.jwt_secret.clone(),
        config.service_key.clone(),
        verifier,
        config.project_id.clone(),
    );
    let chat_state = ChatState {
        store: Arc::new(MongoChatStore::new(db.clone())),
        service_key: config.service_key.clone(),
    };

    let servers = match serve_core(
        auth_router(auth_state),
        chat_router(chat_state),
        args.port_auth,
        args.port_chat,
    )
    .await
    {
        Ok(servers) => servers,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            return ExitCode::from(3);
        }
    };

    println!("ready");
    let _ = std::io::stdout().flush();

    // Stop when stdin closes, like the gateway: Ctrl+C needs no
    // handler, and rust-anything kills the whole tree.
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

    servers.shutdown().await;
    ExitCode::SUCCESS
}
