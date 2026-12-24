// The Cookbook core: the model catalog, the per-model helpers that fit
// scoring reads, fit scoring itself, the Windows hardware the scoring is
// measured against, and the state the app keeps on disk (paths, the atomic
// JSON store and model identity). The HTTP surface and the loopback Ollama
// client live here too. Ported from `backend/services/cookbook`.

use std::io;
use std::sync::Arc;
use std::time::Instant;

use crate::gateway::config::Secret;

pub mod downloads;
pub mod fit;
pub mod hardware;
pub mod hub;
pub mod identity;
pub mod import;
pub mod models;
pub mod ollama;
pub mod paths;
pub mod register;
pub mod routes;
pub mod serve;
pub mod state;
pub mod tls;

pub use routes::{CookbookContext, cookbook_router};

// The boxed future every async surface of the Cookbook returns. The alias
// already exists for the attendance worker and must not be defined twice.
pub use crate::attendance::worker::BoxFut;

/// What the app hands the Cookbook to build its routes. The probe is injected
/// so tests replay a pinned profile; the port is where the host's Ollama
/// listens; the token is only ever reported as "configured", never shown.
pub struct CookbookDeps {
    pub paths: paths::CookbookPaths,
    pub probe: Arc<dyn hardware::HardwareProbe>,
    pub ollama_port: u16,
    pub hf_token: Option<Secret>,
    /// The hub the download manager lists and fetches through; production
    /// passes `HttpHub`, tests pass a fake.
    pub hub: Arc<dyn hub::HubApi>,
}

/// Builds the one context the routes share: the state store at `deps.paths`,
/// the hardware cache with its binding defaults (24 h success TTL, 10 s probe
/// bound, `Instant::now` as the clock) and the loopback Ollama client.
///
/// Both `nexus-core` and the desktop lifecycle call this, so there is one
/// definition of those defaults; the standalone binary passes `hf_token:
/// None`, and the token itself is never logged or serialized.
pub async fn build_cookbook_context(deps: CookbookDeps) -> io::Result<CookbookContext> {
    let store = state::Store::open(deps.paths)?;
    let hardware = hardware::HardwareCache::new(
        deps.probe,
        hardware::CACHE_TTL,
        hardware::PROBE_TIMEOUT,
        Arc::new(Instant::now),
    );
    let ollama: Arc<dyn ollama::OllamaApi> =
        Arc::new(ollama::HttpOllama::loopback(deps.ollama_port));
    let store = Arc::new(store);
    // Task 11: the real registrar backs both auto-registration after a
    // download and the explicit Run (`POST /serve`).
    let registrar = Arc::new(register::Registrar::new(
        Arc::clone(&store),
        Arc::clone(&ollama),
    ));
    let auto: Arc<dyn downloads::AutoRegister> = registrar.clone();
    let downloads = Arc::new(downloads::DownloadManager::new(
        Arc::clone(&store),
        deps.hub,
        Arc::clone(&ollama),
        auto,
        downloads::DownloadConfig::default(),
    ));
    Ok(CookbookContext {
        store,
        hardware: Arc::new(hardware),
        ollama,
        catalog_loaded: !models::catalog().is_empty(),
        hf_token: deps.hf_token,
        downloads,
        registrar,
    })
}
