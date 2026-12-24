// Standalone core: the auth, chat and Cookbook services served from the
// Rust core in one process, without Tauri or a window. Prints exactly
// `ready` on stdout once every requested listener is up; nothing else ever
// goes to stdout, and no secret is printed. Secrets come from the env
// files named by flags and from the `MONGO_URI` environment variable —
// never from the command line.
//
// `--replay` refuses any database but `nexus_rust_record` (before any
// network use) and verifies tokens against a certificate source that
// always fails without contacting Google: real Google tokens cannot
// be recorded, so the replay only exercises rejected tokens.
//
// Stage 4 adds the Cookbook quartet (`--port-cookbook`,
// `--port-cookbook-tls`, `--cookbook-state-dir`, `--ollama-port`, all or
// nothing): the keyed router on HTTP for the gateway and the read-only
// gate around it on TLS (with the certificate `--init-tls` wrote) for the
// agent. `--hardware-profile` pins the scoring profile in replay.
//
// Stage 5 adds the keyed vector routes on `--vectors-port` (default 8007),
// storing in `--vectors-dir` (default `%LOCALAPPDATA%\Nexus AI\Vectors`).
// Sessions live in `--sessions-file` (default
// `%LOCALAPPDATA%\Nexus AI\Sessions\sessions.json`); Redis is gone. With
// `--gateway-port` the gateway is served in this process on the same store.
// `--init-tls` is an early mode that only writes `<state-dir>\tls` and
// exits 0 printing nothing, so the replay starter can run it before
// Compose mounts `cert.pem`.

use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use nexus_desktop::core::auth::{AuthState, auth_router};
use nexus_desktop::core::chat::{ChatState, MongoChatStore, chat_router};
use nexus_desktop::core::cookbook::paths::CookbookPaths;
use nexus_desktop::core::cookbook::tls::{ensure_material, read_only_router};
use nexus_desktop::core::cookbook::{
    CookbookContext, CookbookDeps, build_cookbook_context, cookbook_router, hub::HttpHub,
};
use nexus_desktop::core::db::Db;
use nexus_desktop::core::firebase::{GoogleVerifier, IdTokenVerifier, UnavailableCertSource};
use nexus_desktop::core::session_store::{
    PRUNE_INTERVAL, SessionStore, default_sessions_file, spawn_pruner,
};
use nexus_desktop::core::standalone::{
    CookbookServe, CoreArgs, CoreCommand, CoreConfig, check_replay_database, cookbook_probe,
    default_vectors_dir, init_tls_material, load_core_config, mongo_uri_from_env,
    parse_core_command, serve_core_gateway, serve_core_with_cookbook, serve_vectors,
};
use nexus_desktop::core::vectors::VectorStore;
use nexus_desktop::core::vectors::routes::{COLLECTION, router as vectors_router};

/// How long startup waits for the database before exiting 2.
const DB_WAIT: Duration = Duration::from_secs(60);

/// Builds the Cookbook pair when the quartet was given. The hardware probe
/// is chosen first, so a replay without its profile fails before anything
/// is written. Errors name the flag or the mode, never a value.
async fn cookbook_setup(
    args: &CoreArgs,
    config: &CoreConfig,
) -> Result<Option<(CookbookServe, CookbookContext)>, String> {
    let Some(flags) = &args.cookbook else {
        return Ok(None);
    };
    let probe = cookbook_probe(args.replay, args.hardware_profile.as_deref())?;
    let paths = CookbookPaths::new(flags.state_dir.clone())
        .map_err(|error| format!("--cookbook-state-dir: {error}"))?;
    let material = ensure_material(&paths.tls_dir())
        .map_err(|error| format!("--cookbook-state-dir: {error}"))?;
    let context = build_cookbook_context(CookbookDeps {
        paths,
        probe,
        ollama_port: flags.ollama_port,
        hf_token: None,
        hub: Arc::new(if args.replay {
            HttpHub::offline()
        } else {
            HttpHub::production()
        }),
    })
    .await
    .map_err(|error| format!("--cookbook-state-dir: {error}"))?;
    // The key layer stays inside both listeners: the TLS gate in front of it
    // only narrows the routes to the three reads the agent needs.
    let keyed = cookbook_router(context.clone(), &config.service_key);
    Ok(Some((
        CookbookServe {
            http: keyed.clone(),
            tls: read_only_router(keyed),
            port: flags.port,
            tls_port: flags.port_tls,
            material,
        },
        context,
    )))
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_core_command(&raw) {
        // Early mode: no env file, no Mongo, no port. Prints nothing.
        Ok(CoreCommand::InitTls { state_dir }) => {
            return match init_tls_material(&state_dir) {
                Ok(_) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("nexus-core: --cookbook-state-dir: {error}");
                    ExitCode::from(2)
                }
            };
        }
        Ok(CoreCommand::Serve(args)) => args,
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

    // The Cookbook pair is built before the database is reached: its
    // profile, state root and certificate are local files, so a bad one
    // fails without any network use.
    let cookbook = match cookbook_setup(&args, &config).await {
        Ok(cookbook) => cookbook,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            return ExitCode::from(2);
        }
    };

    // The vector store is a local file too: opened before the database is
    // reached, from `--vectors-dir` or `%LOCALAPPDATA%\Nexus AI\Vectors`.
    let vectors_dir = match args
        .vectors_dir
        .clone()
        .or_else(|| default_vectors_dir(std::env::var_os("LOCALAPPDATA").as_deref()))
    {
        Some(dir) => dir,
        None => {
            eprintln!("nexus-core: --vectors-dir is required when LOCALAPPDATA is not set");
            return ExitCode::from(2);
        }
    };
    let vector_store = match VectorStore::open(&vectors_dir, COLLECTION) {
        Ok(store) => Arc::new(store),
        Err(_) => {
            eprintln!("nexus-core: --vectors-dir: the vector store could not be opened");
            return ExitCode::from(2);
        }
    };

    // The session file is local too: `--sessions-file` or
    // `%LOCALAPPDATA%\Nexus AI\Sessions\sessions.json`. This process owns the
    // store, so it prunes it hourly.
    let sessions_file = match args
        .sessions_file
        .clone()
        .or_else(|| default_sessions_file(std::env::var_os("LOCALAPPDATA").as_deref()))
    {
        Some(path) => path,
        None => {
            eprintln!("nexus-core: --sessions-file is required when LOCALAPPDATA is not set");
            return ExitCode::from(2);
        }
    };
    let sessions = Arc::new(SessionStore::open(sessions_file));
    let pruner = spawn_pruner(sessions.clone(), PRUNE_INTERVAL);

    // Wait for the database to answer before creating indexes: on a slow
    // link the first server selection can outlast the driver's 3 s timeout.
    let db = match Db::connect_with_retry_for(&mongo_uri, args.replay, DB_WAIT).await {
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
    // One `Db` and one session store, shared across the services: `Db`
    // clones share its client and pool; auth writes sessions and the
    // in-process gateway (when asked for) reads them through the same Arc.
    let auth_state = AuthState::with_db(
        db.clone(),
        sessions.clone(),
        config.jwt_secret.clone(),
        config.service_key.clone(),
        verifier,
        config.project_id.clone(),
    );
    let chat_state = ChatState {
        store: Arc::new(MongoChatStore::new(db.clone())),
        service_key: config.service_key.clone(),
    };

    let (cookbook, cookbook_context) = cookbook.unzip();
    let servers = match serve_core_with_cookbook(
        auth_router(auth_state),
        chat_router(chat_state),
        args.port_auth,
        args.port_chat,
        cookbook,
    )
    .await
    {
        Ok(servers) => servers,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            return ExitCode::from(3);
        }
    };
    let vectors_server = match serve_vectors(
        vectors_router(vector_store, config.service_key.clone()),
        args.vectors_port,
    )
    .await
    {
        Ok(server) => server,
        Err(error) => {
            eprintln!("nexus-core: {error}");
            if let Some(context) = cookbook_context {
                context.shutdown().await;
            }
            servers.shutdown().await;
            return ExitCode::from(3);
        }
    };
    // The gateway, in this process and on the same session store, only when
    // `--gateway-port` was given.
    let gateway_server = match args.gateway_port {
        None => None,
        Some(port) => {
            match serve_core_gateway(
                &args,
                port,
                config.jwt_secret.clone(),
                config.service_key.clone(),
                sessions.clone(),
            )
            .await
            {
                Ok(server) => Some(server),
                Err(error) => {
                    eprintln!("nexus-core: {error}");
                    vectors_server.shutdown().await;
                    if let Some(context) = cookbook_context {
                        context.shutdown().await;
                    }
                    servers.shutdown().await;
                    return ExitCode::from(3);
                }
            }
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

    let downloads_stopped = if let Some(context) = cookbook_context {
        context.shutdown().await
    } else {
        true
    };
    if let Some(server) = gateway_server {
        server.shutdown().await;
    }
    vectors_server.shutdown().await;
    servers.shutdown().await;
    pruner.abort();
    if downloads_stopped {
        ExitCode::SUCCESS
    } else {
        eprintln!("Cookbook downloads did not shut down cleanly");
        ExitCode::FAILURE
    }
}
