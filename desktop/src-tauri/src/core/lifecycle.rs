// The desktop core's lifecycle (Task 8): the in-app auth (8001) and
// chat (8002) listeners, bound in the background like the gateway and
// configured from the project folder. One pair of outer routers is
// bound once (both loopbacks or neither per port, and neither port
// serving unless both bound); configuration installs inner routers
// behind them by snapshot swap, so a folder change or a late database
// connection never rebinds a port.
//
// While no configuration is loaded the outer routers answer each
// service's `GET /api` and refuse everything else (fail closed, before
// any body is read). Once a folder's configuration is applied, inner
// routers serve immediately with stores that fail until MongoDB
// answers: keyed auth sign-in reaches its 503 and keyed chat its 500
// in milliseconds, a malformed token still gets its 401 from the
// verifier before any database use, and the key check still runs
// before any body. A background loop retries the connection every
// 3 s (RC3's `connectDB.js` pattern) and swaps in the real stores
// when it answers; superseded generations are cancelled (init token
// plus task abort, checked before the index phase) and discarded
// under the slots lock, so a late result from a previous folder can
// never become current again — nor reach index creation at all.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use serde_json::json;
use tower_service::Service;

use super::auth::{AuthState, InMemoryUserStore, MongoUserStore, UserStore, auth_router};
use super::chat::{ChatState, ChatStore, FakeChatStore, MongoChatStore, chat_router};
use super::config::CoreConfig;
use super::cookbook::hardware::WindowsProbe;
use super::cookbook::hub::{HttpHub, HubApi};
use super::cookbook::routes::{CookbookContext, cookbook_router};
use super::cookbook::{CookbookDeps, build_cookbook_context};
use super::db::Db;
use super::errors::{Code, fail};
use super::firebase::{GoogleVerifier, IdTokenVerifier};
use super::http::json_response;
use super::vectors::VectorStore;
use super::vectors::routes::router as vectors_router;
use crate::gateway::config::Secret;
use crate::gateway::session::RedisClient;
use crate::server::Server;

#[cfg(test)]
use crate::gateway::config::RedisTarget;

/// How often the bind loop retries a failed pair bind.
const BIND_RETRY: Duration = Duration::from_secs(2);
/// How often the database init loop retries until MongoDB answers.
const CONNECT_RETRY: Duration = Duration::from_secs(3);
/// Bound for releasing a just-bound listener whose pair failed (or
/// whose publication lost the race with stop): a graceful shutdown
/// must never wait unbounded on a connection.
const ROLLBACK_TIMEOUT: Duration = Duration::from_secs(3);

/// How one of the core's ports stands. `Starting` is transient by
/// construction (the first bind attempt settles it within
/// milliseconds), exactly like `GatewayState::Starting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreState {
    Starting,
    Listening,
    PortBusy { by_docker: bool },
    Failed,
}

impl CoreState {
    /// The gate detail when this port is busy, or `None` otherwise.
    pub fn busy_detail(&self, service: &str, port: u16) -> Option<String> {
        match self {
            CoreState::PortBusy { by_docker: true } => Some(format!(
                "The old Docker {service} service is still running on port {port}. \
                 Click Start services to replace it."
            )),
            CoreState::PortBusy { by_docker: false } => {
                Some(format!("Another program is using port {port}."))
            }
            _ => None,
        }
    }

    /// The gate detail for a port that is not listening, or `None`
    /// when it is: the exact texts the start screen shows.
    pub fn unavailable_detail(&self, service: &str, port: u16) -> Option<String> {
        match self {
            CoreState::Starting => Some(format!("The {service} service is starting.")),
            CoreState::Listening => None,
            CoreState::PortBusy { .. } => self.busy_detail(service, port),
            CoreState::Failed => Some(format!("The {service} service could not start.")),
        }
    }

    /// Whether the gateway may forward this service's traffic: only
    /// while the port is known to be ours (listening) or known to be
    /// the corresponding legacy Docker service (confirmed publish
    /// mapping). Unknown, starting, failed and foreign holders are
    /// never forwarded to.
    pub fn forwarding_allowed(&self) -> bool {
        matches!(
            self,
            CoreState::Listening | CoreState::PortBusy { by_docker: true }
        )
    }
}

/// Who holds a port, asked once per failed bind-retry cycle (never on
/// the UI thread). The desktop passes `services::Compose`; tests pass
/// fakes. Kept in the core so the bind loop stays testable without
/// Tauri or Docker.
pub trait PortHolderChecker: Send + Sync {
    fn docker_holds<'a>(
        &'a self,
        service: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

/// The lifecycle is the sole authority for forwarding ownership: it
/// computes the effective allow booleans (own listener or confirmed
/// legacy binding, suppressed while retiring legacy containers or
/// after stop) and tells the sink on every change, so
/// authorization is revoked the moment a listener is lost, retired
/// or stopped — and can never be re-granted by a late check. The
/// desktop passes a gateway adapter; tests pass recorders.
pub trait OwnershipSink: Send + Sync {
    fn set_core_ownership(&self, ownership: Ownership);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ownership {
    pub auth: bool,
    pub chat: bool,
    pub cookbook: bool,
}

/// Cancellation for one database-init generation. Replacement, clear
/// and stop cancel the token (and abort the init task); the connector
/// checks it between phases so obsolete work — above all index
/// creation — never starts after supersession.
#[derive(Clone, Default)]
pub struct InitCancel {
    cancelled: Arc<AtomicBool>,
}

impl InitCancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

/// One successful database connection: the two stores over the one
/// shared client. No client handle travels further: the auth router
/// never queries one directly (its store does), so no second pool is
/// ever created for the degraded phase.
#[derive(Clone)]
pub(crate) struct ConnectedCore {
    pub users: Arc<dyn UserStore>,
    pub chat: Arc<dyn ChatStore>,
}

/// Connects to MongoDB and builds the real stores. One attempt: the
/// lifecycle owns the retry loop and passes the generation's
/// cancellation token, which the connector checks between phases.
/// The default implementation pings (bounded by the client's 3 s
/// server-selection timeout) and verifies the indexes (Decision 12)
/// before reporting success.
pub(crate) type Connector = Arc<
    dyn Fn(
            &CoreConfig,
            &InitCancel,
        ) -> Pin<Box<dyn Future<Output = Result<ConnectedCore, ()>> + Send>>
        + Send
        + Sync,
>;

/// Builds the token verifier for a configuration. Production uses
/// Google's certificates; unit tests inject a stub. Never public API:
/// the desktop app itself has no test bypass.
pub(crate) type VerifierFactory =
    Arc<dyn Fn(&CoreConfig) -> Arc<dyn IdTokenVerifier> + Send + Sync>;

/// Builds the Cookbook dependencies for one folder generation from
/// its paths and configured Hub token. Production discovers the
/// Windows hardware probe and talks to the real Hub and the host
/// Ollama port; unit tests inject fakes (a blocking HubApi, a probe
/// that must never run, a sentinel Ollama port) so the persistent
/// Cookbook worker's cancellation and shutdown paths can be proven
/// without hardware or live services.
pub(crate) type CookbookDepsFactory = Arc<
    dyn Fn(
            super::cookbook::paths::CookbookPaths,
            Option<crate::gateway::config::Secret>,
        ) -> CookbookDeps
        + Send
        + Sync,
>;

fn production_cookbook_deps(
    paths: super::cookbook::paths::CookbookPaths,
    hf_token: Option<crate::gateway::config::Secret>,
) -> CookbookDeps {
    CookbookDeps {
        paths,
        probe: Arc::new(WindowsProbe::discover()),
        ollama_port: 11434,
        hf_token,
        hub: Arc::new(HttpHub::production()) as Arc<dyn HubApi>,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Auth,
    Chat,
    Cookbook,
    Vectors,
}

impl Kind {
    fn api_body(self) -> serde_json::Value {
        match self {
            Kind::Auth => json!({"message":"Hello from Auth"}),
            Kind::Chat => json!({"message":"Hello from Chat"}),
            Kind::Cookbook => json!({"msg":"cookbook"}),
            Kind::Vectors => json!({"msg":"vectors"}),
        }
    }

    fn service(self) -> &'static str {
        match self {
            Kind::Auth => "auth",
            Kind::Chat => "chat",
            Kind::Cookbook => "cookbook",
            Kind::Vectors => "vectors",
        }
    }
}

struct Slots {
    generation: u64,
    configured: bool,
    auth: Option<Router>,
    chat: Option<Router>,
    /// The vector routes: built from the applied configuration's service key
    /// and the store `start_vectors` was given, whichever arrives last.
    vectors: Option<Router>,
    vectors_key: Option<Secret>,
}

struct BoundServers {
    auth: Server,
    chat: Server,
}

struct CookbookBound {
    generation: u64,
    context: CookbookContext,
    http: Server,
    tls: Server,
}

/// All forwarding-authority state under one lock, so every
/// transition is a single consistent step: the retirement owner
/// (`Some` = retiring, legacy grants suspended), the observation
/// epoch (bumped by every acquire, release and stop, invalidating
/// observations captured before it), the permanent stop revocation,
/// and each port's published state with the epoch its bind cycle
/// captured. There is no gap in which the owner slot is free while
/// stale epoch/retiring data still looks current, and no separate
/// flag a finishing drop could overwrite after a reacquisition.
struct Forwarding {
    owner: Option<u64>,
    next_token: u64,
    epoch: u64,
    revoked: bool,
    auth: (CoreState, u64),
    chat: (CoreState, u64),
    cookbook: (CoreState, u64),
}

fn lock_forwarding(inner: &Inner) -> std::sync::MutexGuard<'_, Forwarding> {
    inner
        .forwarding
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn generation_gated_router(router: Router, generation: u64, current: Arc<AtomicU64>) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let current = current.clone();
        async move {
            if current.load(Ordering::SeqCst) != generation {
                return json_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &json!({"detail":"Cookbook folder changed"}),
                );
            }
            next.run(request).await
        }
    }))
}

struct Inner {
    slots: Arc<Mutex<Slots>>,
    auth_outer: Router,
    chat_outer: Router,
    vectors_outer: Router,
    vectors_store: Mutex<Option<Arc<VectorStore>>>,
    vectors_state: Mutex<CoreState>,
    vectors_server: Mutex<Option<Server>>,
    vectors_worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
    servers: Mutex<Option<BoundServers>>,
    cookbook_selection: Mutex<Option<(u64, CoreConfig)>>,
    cookbook_generation: Arc<AtomicU64>,
    cookbook_changed: tokio::sync::Notify,
    cookbook_worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stop: AtomicBool,
    connector: Connector,
    verifier_factory: VerifierFactory,
    cookbook_deps_factory: CookbookDepsFactory,
    connect_retry: Duration,
    bind_retry: Duration,
    init_cancel: Mutex<Option<InitCancel>>,
    init_task: Mutex<Option<tokio::task::AbortHandle>>,
    ownership: Mutex<Option<Arc<dyn OwnershipSink>>>,
    forwarding: Mutex<Forwarding>,
    /// Serializes effective-decision computation + sink delivery, so a
    /// delayed stale callback can never undo a revocation.
    deliver: Mutex<()>,
    /// Test-only handoff seam: invoked during guard drop at the point
    /// the old owner has been made available, so a test can force a
    /// back-to-back reacquisition into exactly that interval.
    #[cfg(test)]
    retirement_handoff_seam: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// Computes and delivers the effective forwarding ownership under
/// the delivery lock: the decision reads one coherent forwarding
/// snapshot, and deliveries are serialized, so a delayed stale
/// callback can never undo a stop/retirement revocation. Legacy
/// (docker-confirmed) grants additionally require no retirement
/// owner and a current observation epoch — one issued by a cycle
/// that started before or during retirement is stale the moment
/// either transition bumps the epoch.
fn notify_ownership_inner(inner: &Inner) {
    let _deliver = inner
        .deliver
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let sink = inner
        .ownership
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(sink) = sink else {
        return;
    };
    // One coherent snapshot: owner, epoch, revoked and both ports'
    // state+observation are read together under the forwarding lock,
    // which is released before the sink is called.
    let ownership = {
        let fwd = lock_forwarding(inner);
        if fwd.revoked {
            Ownership::default()
        } else {
            let effective = |(state, obs): (CoreState, u64)| match state {
                CoreState::Listening => true,
                CoreState::PortBusy { by_docker: true } => fwd.owner.is_none() && obs == fwd.epoch,
                _ => false,
            };
            Ownership {
                auth: effective(fwd.auth),
                chat: effective(fwd.chat),
                cookbook: effective(fwd.cookbook),
            }
        }
    };
    sink.set_core_ownership(ownership);
}

/// Single-flight retirement ownership for Start services. Dropping
/// it (on success, failure or cancellation of the Start future)
/// releases the slot, ends retirement and invalidates outstanding
/// legacy observations — it never re-grants legacy forwarding by
/// itself.
pub struct RetirementGuard {
    inner: Arc<Inner>,
    token: u64,
}

impl Drop for RetirementGuard {
    fn drop(&mut self) {
        // Owner release and epoch bump are one lock-protected
        // transition: once the lock is dropped the state is already
        // consistent, so a back-to-back reacquisition can never be
        // overwritten by this drop (and no stale observation from
        // before the bump can grant afterwards).
        let released = {
            let mut fwd = lock_forwarding(&self.inner);
            if fwd.owner == Some(self.token) {
                fwd.owner = None;
                fwd.epoch = fwd.epoch.wrapping_add(1);
                true
            } else {
                false
            }
        };
        if released {
            #[cfg(test)]
            if let Some(seam) = self
                .inner
                .retirement_handoff_seam
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
            {
                seam();
            }
            notify_ownership_inner(&self.inner);
        }
    }
}

async fn dispatch(slots: &Arc<Mutex<Slots>>, kind: Kind, request: Request) -> Response {
    let snapshot = {
        let guard = slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match kind {
            Kind::Auth => guard.auth.clone(),
            Kind::Chat => guard.chat.clone(),
            Kind::Cookbook => None,
            Kind::Vectors => guard.vectors.clone(),
        }
    };
    match snapshot {
        Some(mut router) => router
            .call(request)
            .await
            .expect("axum routers are infallible"),
        None => {
            // Unconfigured: /api answers (the health probe), everything
            // else is refused before its body is read — the fail-closed
            // twin of the key layer with no key configured yet.
            if request.method() == Method::GET && request.uri().path() == "/api" {
                json_response(StatusCode::OK, &kind.api_body())
            } else {
                fail(Code::Forbidden, None, None)
            }
        }
    }
}

async fn auth_dispatch(State(slots): State<Arc<Mutex<Slots>>>, request: Request) -> Response {
    dispatch(&slots, Kind::Auth, request).await
}

async fn chat_dispatch(State(slots): State<Arc<Mutex<Slots>>>, request: Request) -> Response {
    dispatch(&slots, Kind::Chat, request).await
}

async fn vectors_dispatch(State(slots): State<Arc<Mutex<Slots>>>, request: Request) -> Response {
    dispatch(&slots, Kind::Vectors, request).await
}

fn default_connector(
    config: &CoreConfig,
    cancel: &InitCancel,
) -> Pin<Box<dyn Future<Output = Result<ConnectedCore, ()>> + Send>> {
    let config = config.clone();
    let cancel = cancel.clone();
    Box::pin(async move {
        // Replay is refused here by construction: the desktop app never
        // passes `replay = true`, and the loader has no such hook.
        let db = Db::connect(&config.mongo_uri, false)
            .await
            .map_err(|_| ())?;
        if cancel.is_cancelled() {
            return Err(());
        }
        db.ping().await.map_err(|_| ())?;
        // The write phase starts only while this generation is current:
        // a superseded attempt must never reach index creation.
        if cancel.is_cancelled() {
            return Err(());
        }
        db.ensure_indexes().await.map_err(|_| ())?;
        Ok(ConnectedCore {
            users: Arc::new(MongoUserStore::new(db.clone())),
            chat: Arc::new(MongoChatStore::new(db)),
        })
    })
}

fn default_verifier(config: &CoreConfig) -> Arc<dyn IdTokenVerifier> {
    Arc::new(GoogleVerifier::with_google_certs(config.project_id.clone()))
}

/// Builds the two inner routers for one configuration phase: `users`
/// and `chat` are the stores in force (failing ones while the database
/// connection is pending, the real ones after). The same protected
/// builders as the standalone binary — stores only, no client: the
/// degraded phase needs no second MongoDB pool.
fn build_routers(
    config: &CoreConfig,
    users: Arc<dyn UserStore>,
    chat: Arc<dyn ChatStore>,
    verifier: Arc<dyn IdTokenVerifier>,
) -> (Router, Router) {
    let auth = auth_router(AuthState::new(
        users,
        RedisClient::new(config.redis.clone()),
        config.jwt_secret.clone(),
        config.service_key.clone(),
        verifier,
        config.project_id.clone(),
    ));
    let chat = chat_router(ChatState {
        store: chat,
        service_key: config.service_key.clone(),
    });
    (auth, chat)
}

fn failing_stores() -> (Arc<dyn UserStore>, Arc<dyn ChatStore>) {
    let users = InMemoryUserStore::new();
    users.set_fail(true);
    let chat = FakeChatStore::new();
    chat.set_fail(true);
    (Arc::new(users), Arc::new(chat))
}

/// Releases a just-bound listener within a fixed bound (pair rollback
/// and lost publication races): graceful shutdown of a socket with a
/// dying connection must never wait unbounded.
async fn shutdown_bounded(server: Server) {
    let _ = tokio::time::timeout(ROLLBACK_TIMEOUT, server.shutdown()).await;
}

/// The in-app core handle. Clone it freely: clones share one pair of
/// listener slots, so configuring any clone reconfigures every clone.
#[derive(Clone)]
pub struct CoreHandle {
    inner: Arc<Inner>,
}

impl CoreHandle {
    /// An unconfigured core: `GET /api` answers on both services and
    /// everything else is refused until `apply_config` installs a
    /// project folder's configuration.
    pub fn new() -> Self {
        Self::from_parts(
            Arc::new(default_connector),
            Arc::new(default_verifier),
            CONNECT_RETRY,
            BIND_RETRY,
        )
    }

    fn from_parts(
        connector: Connector,
        verifier_factory: VerifierFactory,
        connect_retry: Duration,
        bind_retry: Duration,
    ) -> Self {
        let slots = Arc::new(Mutex::new(Slots {
            generation: 0,
            configured: false,
            auth: None,
            chat: None,
            vectors: None,
            vectors_key: None,
        }));
        let auth_outer = Router::new()
            .fallback(auth_dispatch)
            .with_state(slots.clone());
        let chat_outer = Router::new()
            .fallback(chat_dispatch)
            .with_state(slots.clone());
        let vectors_outer = Router::new()
            .fallback(vectors_dispatch)
            .with_state(slots.clone());
        Self {
            inner: Arc::new(Inner {
                slots,
                auth_outer,
                chat_outer,
                vectors_outer,
                vectors_store: Mutex::new(None),
                vectors_state: Mutex::new(CoreState::Starting),
                vectors_server: Mutex::new(None),
                vectors_worker: Mutex::new(None),
                servers: Mutex::new(None),
                cookbook_selection: Mutex::new(None),
                cookbook_generation: Arc::new(AtomicU64::new(0)),
                cookbook_changed: tokio::sync::Notify::new(),
                cookbook_worker: Mutex::new(None),
                stop: AtomicBool::new(false),
                connector,
                verifier_factory,
                cookbook_deps_factory: Arc::new(production_cookbook_deps),
                connect_retry,
                bind_retry,
                init_cancel: Mutex::new(None),
                init_task: Mutex::new(None),
                ownership: Mutex::new(None),
                forwarding: Mutex::new(Forwarding {
                    owner: None,
                    next_token: 1,
                    epoch: 0,
                    revoked: false,
                    auth: (CoreState::Starting, 0),
                    chat: (CoreState::Starting, 0),
                    cookbook: (CoreState::Starting, 0),
                }),
                deliver: Mutex::new(()),
                #[cfg(test)]
                retirement_handoff_seam: Mutex::new(None),
            }),
        }
    }

    /// Test-only construction with injected connector/verifier seams
    /// and shortened retries. Crate-private: not a production bypass.
    #[cfg(test)]
    fn with_seams(
        connector: Connector,
        verifier_factory: VerifierFactory,
        connect_retry: Duration,
        bind_retry: Duration,
    ) -> Self {
        Self::from_parts(connector, verifier_factory, connect_retry, bind_retry)
    }

    fn lock_slots(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.inner
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a folder's configuration is currently installed.
    pub fn is_configured(&self) -> bool {
        self.lock_slots().configured
    }

    pub fn auth_state(&self) -> CoreState {
        lock_forwarding(&self.inner).auth.0
    }

    pub fn chat_state(&self) -> CoreState {
        lock_forwarding(&self.inner).chat.0
    }

    pub fn cookbook_state(&self) -> CoreState {
        lock_forwarding(&self.inner).cookbook.0
    }

    /// The current legacy-observation epoch (bind cycles capture it
    /// before attempting binds/checks; acquire, release and stop bump
    /// it under the same lock, invalidating in-flight observations).
    fn current_observation(&self) -> u64 {
        lock_forwarding(&self.inner).epoch
    }

    /// Publishes both port states as one step (the bind loop's cycle
    /// outcome, stamped with the observation epoch captured before
    /// the cycle), then notifies the ownership sink once.
    #[cfg(test)]
    fn publish_states(
        &self,
        auth: CoreState,
        auth_obs: u64,
        chat: CoreState,
        chat_obs: u64,
        cookbook: CoreState,
        cookbook_obs: u64,
    ) {
        {
            let mut fwd = lock_forwarding(&self.inner);
            fwd.auth = (auth, auth_obs);
            fwd.chat = (chat, chat_obs);
            fwd.cookbook = (cookbook, cookbook_obs);
        }
        self.notify_ownership();
    }

    /// Installs the forwarding-ownership sink (the desktop's gateway
    /// adapter) and tells it the current states at once.
    pub fn set_ownership_sink(&self, sink: Arc<dyn OwnershipSink>) {
        *self
            .inner
            .ownership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sink);
        self.notify_ownership();
    }

    /// Begins Start-services retirement of the legacy containers as
    /// the single-flight owner: legacy (docker-confirmed) forwarding
    /// grants are revoked at once and stay revoked while Compose
    /// awaits; ports the app itself owns keep forwarding. A second
    /// overlapping Start gets `None` and must fail cleanly before any
    /// side effect. Dropping the guard ends retirement (success,
    /// failure or cancellation alike) WITHOUT re-granting legacy
    /// forwarding from any pre-retirement observation — only a fresh
    /// post-retirement bind-cycle confirmation can grant it again.
    pub fn try_begin_retirement(&self) -> Option<RetirementGuard> {
        // Owner acquisition and epoch bump are one transition: the
        // moment the owner is set, pre-retirement observations are
        // already stale and legacy grants are already suspended.
        let token = {
            let mut fwd = lock_forwarding(&self.inner);
            if fwd.owner.is_some() {
                return None;
            }
            let token = fwd.next_token;
            fwd.next_token = fwd.next_token.wrapping_add(1);
            fwd.owner = Some(token);
            fwd.epoch = fwd.epoch.wrapping_add(1);
            token
        };
        self.notify_ownership();
        Some(RetirementGuard {
            inner: self.inner.clone(),
            token,
        })
    }

    fn notify_ownership(&self) {
        notify_ownership_inner(&self.inner);
    }

    #[cfg(test)]
    fn set_retirement_handoff_seam(&self, seam: Arc<dyn Fn() + Send + Sync>) {
        *self
            .inner
            .retirement_handoff_seam
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(seam);
    }

    fn install_if_current(
        &self,
        generation: u64,
        auth: Option<Router>,
        chat: Option<Router>,
        configured: bool,
    ) -> bool {
        let mut slots = self.lock_slots();
        if slots.generation != generation {
            return false;
        }
        slots.auth = auth;
        slots.chat = chat;
        slots.configured = configured;
        true
    }

    /// Rebuilds the vector routes from the held key and store. The store
    /// lock is taken inside the slots lock (never the reverse), so a
    /// `start_vectors` racing an `apply_config` cannot lose either half.
    fn rebuild_vectors(&self, slots: &mut Slots) {
        let store = self
            .inner
            .vectors_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        slots.vectors = match (store, slots.vectors_key.clone()) {
            (Some(store), Some(key)) => Some(vectors_router(store, key)),
            _ => None,
        };
    }

    fn install_vectors_if_current(&self, generation: u64, key: Secret) {
        let mut slots = self.lock_slots();
        if slots.generation != generation {
            return;
        }
        slots.vectors_key = Some(key);
        self.rebuild_vectors(&mut slots);
    }

    /// Serves the keyed vector routes on both loopbacks of `port`. The
    /// routes answer 403 until a folder's configuration supplies the
    /// service key, and again after `clear`. Call once at startup from
    /// inside the runtime; a second call only swaps the store.
    pub fn start_vectors(&self, port: u16, store: Arc<VectorStore>) {
        {
            let mut slots = self.lock_slots();
            *self
                .inner
                .vectors_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(store);
            self.rebuild_vectors(&mut slots);
        }
        let mut worker = self
            .inner
            .vectors_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if worker.is_some() {
            return;
        }
        let handle = self.clone();
        *worker = Some(tokio::spawn(async move {
            handle.vectors_bind_loop(port).await;
        }));
    }

    pub fn vectors_state(&self) -> CoreState {
        *self
            .inner
            .vectors_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_vectors_state(&self, state: CoreState) {
        *self
            .inner
            .vectors_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
    }

    /// Binds both loopbacks of the vector port, retrying while it is
    /// taken. No Docker check: nothing legacy served this port.
    async fn vectors_bind_loop(self, port: u16) {
        while !self.inner.stop.load(Ordering::SeqCst) {
            match crate::server::bind_router_listeners(port) {
                Ok((listeners, bound)) => {
                    let server = crate::server::serve_router_on(
                        listeners,
                        bound,
                        self.inner.vectors_outer.clone(),
                    );
                    let mut slot = self
                        .inner
                        .vectors_server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if self.inner.stop.load(Ordering::SeqCst) {
                        drop(slot);
                        shutdown_bounded(server).await;
                        return;
                    }
                    *slot = Some(server);
                    drop(slot);
                    self.set_vectors_state(CoreState::Listening);
                    return;
                }
                Err(error) => {
                    let state = if error.kind() == std::io::ErrorKind::AddrInUse {
                        CoreState::PortBusy { by_docker: false }
                    } else {
                        CoreState::Failed
                    };
                    self.set_vectors_state(state);
                }
            }
            if self.sleep_sliced(None, None, self.inner.bind_retry).await {
                return;
            }
        }
    }

    fn generation(&self) -> u64 {
        self.lock_slots().generation
    }

    fn superseded(&self, generation: u64) -> bool {
        self.inner.stop.load(Ordering::SeqCst) || self.generation() != generation
    }

    /// Sleeps `total` in slices, reporting whether the wait was cut
    /// short by a stop, a newer generation, or a cancelled init token.
    /// Exit and folder changes therefore never wait out a full retry
    /// interval.
    async fn sleep_sliced(
        &self,
        generation: Option<u64>,
        token: Option<&InitCancel>,
        total: Duration,
    ) -> bool {
        let cut = |this: &Self| match generation {
            Some(g) => this.superseded(g) || token.is_some_and(|token| token.is_cancelled()),
            None => this.inner.stop.load(Ordering::SeqCst),
        };
        let steps = total.as_millis().div_ceil(100).max(1) as usize;
        for _ in 0..steps {
            if cut(self) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        cut(self)
    }

    /// Cancels the pending init generation, if any: the token stops
    /// the connector between phases and the abort drops its future,
    /// so no obsolete connection work — index creation included —
    /// proceeds past this point.
    fn cancel_init(&self) {
        let token = self
            .inner
            .init_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(token) = token {
            token.cancel();
        }
        let task = self
            .inner
            .init_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
        }
    }

    /// Installs `config` as the current generation: degraded inner
    /// routers at once (keyed routes fail fast until MongoDB answers),
    /// then a background loop that retries the connection and swaps in
    /// the real stores. Synchronous: no await stands between the
    /// generation bump and the install, so a concurrent clear/selection
    /// either lands entirely before (and wins) or entirely after.
    /// Applying supersedes — and cancels — any pending init.
    pub fn apply_config(&self, config: CoreConfig) {
        let generation = {
            let mut slots = self.lock_slots();
            slots.generation += 1;
            // The router-facing generation advances inside the same
            // slots-lock transition, so a request can never pass the
            // old router's gate after the slots generation moved on.
            self.inner
                .cookbook_generation
                .store(slots.generation, Ordering::SeqCst);
            slots.generation
        };
        self.cancel_init();
        let mut selection = self
            .inner
            .cookbook_selection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *selection = config
            .cookbook
            .as_ref()
            .map(|_| (generation, config.clone()));
        {
            let mut forwarding = lock_forwarding(&self.inner);
            let observation = forwarding.epoch;
            forwarding.cookbook = (CoreState::Failed, observation);
        }
        drop(selection);
        self.notify_ownership();
        self.inner.cookbook_changed.notify_one();
        let verifier = (self.inner.verifier_factory)(&config);
        let (users, chat) = failing_stores();
        let (auth, chat_routers) = build_routers(&config, users, chat, verifier.clone());
        if !self.install_if_current(generation, Some(auth), Some(chat_routers), true) {
            return;
        }
        self.install_vectors_if_current(generation, config.service_key.clone());
        let token = InitCancel::new();
        *self
            .inner
            .init_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(token.clone());
        // Every production caller runs inside the Tauri/Tokio runtime.
        // Outside one (plain synchronous tests) the degraded routers
        // above still install; only the background connect loop is
        // skipped rather than panicking on `tokio::spawn`.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let handle = self.clone();
            let task = runtime.spawn(async move {
                handle.init_loop(generation, config, verifier, token).await;
            });
            *self
                .inner
                .init_task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task.abort_handle());
        }
    }

    /// Returns to the unconfigured state and supersedes any pending
    /// init: the previous folder's credentials and database become
    /// unavailable at once, pending connection work is cancelled, and
    /// a late connection result is discarded.
    pub fn clear(&self) {
        let mut slots = self.lock_slots();
        slots.generation += 1;
        self.inner
            .cookbook_generation
            .store(slots.generation, Ordering::SeqCst);
        slots.auth = None;
        slots.chat = None;
        slots.vectors = None;
        slots.vectors_key = None;
        slots.configured = false;
        drop(slots);
        self.cancel_init();
        let mut selection = self
            .inner
            .cookbook_selection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *selection = None;
        {
            let mut forwarding = lock_forwarding(&self.inner);
            let observation = forwarding.epoch;
            forwarding.cookbook = (CoreState::Failed, observation);
        }
        drop(selection);
        self.notify_ownership();
        self.inner.cookbook_changed.notify_one();
    }

    /// Stops the bind-retry and init loops (called on exit), cancels
    /// pending init work, and revokes all forwarding ownership at
    /// once — permanently: no later state publication (including a
    /// bind cycle already in flight) may reauthorize anything.
    /// Bound servers are taken down by `shutdown_servers_bounded`.
    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        {
            let mut fwd = lock_forwarding(&self.inner);
            fwd.revoked = true;
            fwd.epoch = fwd.epoch.wrapping_add(1);
        }
        {
            let mut slots = self.lock_slots();
            slots.generation += 1;
            self.inner
                .cookbook_generation
                .store(slots.generation, Ordering::SeqCst);
        }
        self.cancel_init();
        self.inner.cookbook_changed.notify_one();
        self.notify_ownership();
    }

    async fn init_loop(
        &self,
        generation: u64,
        config: CoreConfig,
        verifier: Arc<dyn IdTokenVerifier>,
        token: InitCancel,
    ) {
        loop {
            if self.superseded(generation) || token.is_cancelled() {
                return;
            }
            match (self.inner.connector)(&config, &token).await {
                Ok(connected) => {
                    if self.superseded(generation) || token.is_cancelled() {
                        return;
                    }
                    let (auth, chat) =
                        build_routers(&config, connected.users, connected.chat, verifier);
                    let mut slots = self.lock_slots();
                    if slots.generation == generation && !self.inner.stop.load(Ordering::SeqCst) {
                        slots.auth = Some(auth);
                        slots.chat = Some(chat);
                        slots.configured = true;
                    }
                    return;
                }
                Err(()) => {
                    if self
                        .sleep_sliced(Some(generation), Some(&token), self.inner.connect_retry)
                        .await
                    {
                        return;
                    }
                }
            }
        }
    }

    /// Binds auth on `auth_port` and chat on `chat_port` - per port
    /// both loopbacks or neither, and across the pair all or nothing.
    /// Every cycle attempts BOTH ports (even when the first is held),
    /// so each port's ownership is validated every cycle; a port that
    /// bound while its pair failed is released with a bounded rollback
    /// before the retry. Runs until both bind (the servers are then
    /// held in the handle) or until `stop`. Publication rechecks stop
    /// under the servers lock: a bind that loses that race is disposed
    /// of bounded, never stored.
    fn start_cookbook_worker(&self, ports: (u16, u16), checker: Arc<dyn PortHolderChecker>) {
        let mut worker = self
            .inner
            .cookbook_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if worker.is_some() || self.inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let handle = self.clone();
        *worker = Some(tokio::spawn(async move {
            handle.cookbook_worker(ports, checker).await;
        }));
    }

    async fn stop_cookbook_bound(&self, bound: CookbookBound) -> bool {
        // Context shutdown and graceful listener shutdown run
        // concurrently, each under its own rollback bound: a slow
        // connection draining must never eat the context's budget
        // (download cancellation has to persist before teardown),
        // and the context stops admitting work while the listeners
        // drain behind the generation gate.
        let CookbookBound {
            generation: _,
            context,
            http,
            tls,
        } = bound;
        let (servers_stopped, context_stopped) = tokio::join!(
            tokio::time::timeout(ROLLBACK_TIMEOUT, async move {
                http.shutdown().await;
                tls.shutdown().await;
            }),
            tokio::time::timeout(ROLLBACK_TIMEOUT, context.shutdown()),
        );
        servers_stopped.is_ok() && context_stopped.is_ok_and(|stopped| stopped)
    }

    fn publish_cookbook_for(&self, generation: u64, state: CoreState) {
        self.publish_cookbook_observation(generation, state, self.current_observation());
    }

    fn publish_cookbook_observation(&self, generation: u64, state: CoreState, observation: u64) {
        let slots = self.lock_slots();
        if slots.generation != generation {
            return;
        }
        let selection = self
            .inner
            .cookbook_selection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !selection
            .as_ref()
            .is_some_and(|(selected, _)| *selected == generation)
        {
            return;
        }
        let mut forwarding = lock_forwarding(&self.inner);
        forwarding.cookbook = (state, observation);
        drop(forwarding);
        drop(selection);
        drop(slots);
        self.notify_ownership();
    }

    fn publish_auth_chat(&self, auth: CoreState, chat: CoreState, observation: u64) {
        let mut forwarding = lock_forwarding(&self.inner);
        forwarding.auth = (auth, observation);
        forwarding.chat = (chat, observation);
        drop(forwarding);
        self.notify_ownership();
    }

    async fn cookbook_worker(self, ports: (u16, u16), checker: Arc<dyn PortHolderChecker>) {
        let mut bound: Option<CookbookBound> = None;
        let mut pending: Option<(u64, CookbookContext, super::cookbook::tls::TlsMaterial)> = None;
        let mut attempted_generation = None;
        loop {
            if self.inner.stop.load(Ordering::SeqCst) {
                if let Some(old) = bound.take() {
                    if !self.stop_cookbook_bound(old).await {
                        return;
                    }
                }
                if let Some((_, context, _)) = pending.take() {
                    if !tokio::time::timeout(ROLLBACK_TIMEOUT, context.shutdown())
                        .await
                        .is_ok_and(|stopped| stopped)
                    {
                        return;
                    }
                }
                return;
            }

            let changed = self.inner.cookbook_changed.notified();
            tokio::pin!(changed);
            let selected = self
                .inner
                .cookbook_selection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();

            if let Some((generation, config)) = selected {
                if pending
                    .as_ref()
                    .is_some_and(|(current, _, _)| *current != generation)
                {
                    let (_, context, _) = pending.take().expect("checked above");
                    if !tokio::time::timeout(ROLLBACK_TIMEOUT, context.shutdown())
                        .await
                        .is_ok_and(|stopped| stopped)
                    {
                        self.publish_cookbook_for(generation, CoreState::Failed);
                        return;
                    }
                }
                if bound
                    .as_ref()
                    .is_some_and(|current| current.generation != generation)
                {
                    let old = bound.take().expect("checked above");
                    if !self.stop_cookbook_bound(old).await {
                        self.publish_cookbook_for(generation, CoreState::Failed);
                        return;
                    }
                    attempted_generation = None;
                    continue;
                }
                if attempted_generation != Some(generation) && bound.is_none() {
                    let Some(cookbook) = config.cookbook.clone() else {
                        self.publish_cookbook_for(generation, CoreState::Failed);
                        attempted_generation = Some(generation);
                        continue;
                    };
                    let tls_material = cookbook.tls.clone();
                    let context = match pending.take() {
                        Some((current, context, _)) if current == generation => context,
                        _ => match build_cookbook_context((self.inner.cookbook_deps_factory)(
                            cookbook.paths,
                            config.hf_token.clone(),
                        ))
                        .await
                        {
                            Ok(context) => context,
                            Err(_) => {
                                self.publish_cookbook_for(generation, CoreState::Failed);
                                attempted_generation = Some(generation);
                                continue;
                            }
                        },
                    };
                    if self.generation() != generation || self.inner.stop.load(Ordering::SeqCst) {
                        if !tokio::time::timeout(ROLLBACK_TIMEOUT, context.shutdown())
                            .await
                            .is_ok_and(|stopped| stopped)
                        {
                            self.publish_cookbook_for(generation, CoreState::Failed);
                            return;
                        }
                        continue;
                    }
                    let router = generation_gated_router(
                        cookbook_router(context.clone(), &config.service_key),
                        generation,
                        self.inner.cookbook_generation.clone(),
                    );
                    let observation = self.current_observation();
                    // Bind BOTH endpoints before serving either: a
                    // failed pair (8004 held by a stranger while 8006
                    // is free, or the reverse) must never expose the
                    // surviving listener, even briefly. Bound-but-
                    // unserved listeners simply drop.
                    let http_bind = crate::server::bind_router_listeners(ports.0);
                    let tls_bind = crate::server::bind_tls_router(ports.1, &tls_material);
                    match (http_bind, tls_bind) {
                        (Ok((http_listeners, http_port)), Ok(tls_bound)) => {
                            let http = crate::server::serve_router_on(
                                http_listeners,
                                http_port,
                                router.clone(),
                            );
                            let tls_router = super::cookbook::tls::read_only_router(router);
                            let tls = crate::server::serve_tls_router_on(
                                tls_bound,
                                tls_router,
                                crate::server::TlsServerLimits::default(),
                            );
                            if self.generation() == generation
                                && !self.inner.stop.load(Ordering::SeqCst)
                            {
                                bound = Some(CookbookBound {
                                    generation,
                                    context,
                                    http,
                                    tls,
                                });
                                attempted_generation = Some(generation);
                                self.publish_cookbook_for(generation, CoreState::Listening);
                                continue;
                            }
                            shutdown_bounded(http).await;
                            shutdown_bounded(tls).await;
                            if !tokio::time::timeout(ROLLBACK_TIMEOUT, context.shutdown())
                                .await
                                .is_ok_and(|stopped| stopped)
                            {
                                self.publish_cookbook_for(generation, CoreState::Failed);
                                return;
                            }
                            continue;
                        }
                        (http, tls) => {
                            let state =
                                if tls.as_ref().is_err_and(|error| {
                                    error.kind() == std::io::ErrorKind::AddrInUse
                                }) {
                                    // 8006 is never a Docker-owned legacy port:
                                    // its conflict always wins over any 8004 result.
                                    CoreState::PortBusy { by_docker: false }
                                } else if http.as_ref().is_err_and(|error| {
                                    error.kind() == std::io::ErrorKind::AddrInUse
                                }) {
                                    let by_docker = ports.0 != 0
                                        && checker
                                            .docker_holds(Kind::Cookbook.service(), ports.0)
                                            .await;
                                    CoreState::PortBusy { by_docker }
                                } else {
                                    CoreState::Failed
                                };
                            // Any successfully bound listeners drop
                            // unserved at the end of this arm.
                            pending = Some((generation, context, tls_material));
                            self.publish_cookbook_observation(generation, state, observation);
                            attempted_generation = None;
                        }
                    }
                }
            } else if let Some(old) = bound.take() {
                if !self.stop_cookbook_bound(old).await {
                    return;
                }
                attempted_generation = None;
                continue;
            } else if let Some((_, context, _)) = pending.take() {
                if !tokio::time::timeout(ROLLBACK_TIMEOUT, context.shutdown())
                    .await
                    .is_ok_and(|stopped| stopped)
                {
                    return;
                }
                attempted_generation = None;
                continue;
            }

            tokio::select! {
                _ = &mut changed => {},
                _ = tokio::time::sleep(self.inner.bind_retry) => {},
            }
        }
    }

    pub async fn run_bind_loop(
        self,
        auth_port: u16,
        chat_port: u16,
        cookbook_ports: (u16, u16),
        checker: Arc<dyn PortHolderChecker>,
    ) {
        self.start_cookbook_worker(cookbook_ports, checker.clone());
        while !self.inner.stop.load(Ordering::SeqCst) {
            // Stamp the whole cycle (binds + docker checks) with the
            // observation generation current at its start: a retirement
            // transition mid-cycle bumps it, and this cycle's docker
            // result can then never grant legacy forwarding afterwards
            // (a fresh cycle re-checks).
            let obs = self.current_observation();
            // Bind both ports before serving either (the same rule
            // as the Cookbook pair): a half-bound pair never serves,
            // and bound-but-unserved listeners simply drop.
            let auth_bind = crate::server::bind_router_listeners(auth_port);
            let chat_bind = crate::server::bind_router_listeners(chat_port);
            match (auth_bind, chat_bind) {
                (Ok((auth_listeners, auth_bound_port)), Ok((chat_listeners, chat_bound_port))) => {
                    let auth_server = crate::server::serve_router_on(
                        auth_listeners,
                        auth_bound_port,
                        self.inner.auth_outer.clone(),
                    );
                    let chat_server = crate::server::serve_router_on(
                        chat_listeners,
                        chat_bound_port,
                        self.inner.chat_outer.clone(),
                    );
                    // Publication lock: recheck stop while holding the
                    // servers slot. A bind that loses this race is
                    // disposed of bounded and never stored, so a late
                    // successful bind can neither resurrect the pair
                    // after stop nor leak past shutdown.
                    let mut slot = self
                        .inner
                        .servers
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if self.inner.stop.load(Ordering::SeqCst) {
                        drop(slot);
                        shutdown_bounded(auth_server).await;
                        shutdown_bounded(chat_server).await;
                        return;
                    }
                    *slot = Some(BoundServers {
                        auth: auth_server,
                        chat: chat_server,
                    });
                    drop(slot);
                    self.publish_auth_chat(CoreState::Listening, CoreState::Listening, obs);
                    return;
                }
                (auth_bind, chat_bind) => {
                    // Record both ports from this cycle's bind
                    // attempts (docker refinement only for a busy
                    // port), then publish. Nothing was served, so
                    // there is no rollback.
                    let auth_state = match &auth_bind {
                        Ok(_) => CoreState::Starting,
                        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                            let by_docker =
                                checker.docker_holds(Kind::Auth.service(), auth_port).await;
                            CoreState::PortBusy { by_docker }
                        }
                        Err(_) => CoreState::Failed,
                    };
                    let chat_state = match &chat_bind {
                        Ok(_) => CoreState::Starting,
                        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                            let by_docker =
                                checker.docker_holds(Kind::Chat.service(), chat_port).await;
                            CoreState::PortBusy { by_docker }
                        }
                        Err(_) => CoreState::Failed,
                    };
                    self.publish_auth_chat(auth_state, chat_state, obs);
                }
            }
            if self.sleep_sliced(None, None, self.inner.bind_retry).await {
                return;
            }
        }
    }

    /// Takes the bound servers (if any) down, bounded: a dying
    /// connection must not keep the process alive past exit.
    ///
    /// The Cookbook worker and the auth/chat graceful shutdowns run
    /// against the SAME overall deadline concurrently, from the same
    /// start instant. The worker stops its Cookbook context first
    /// (downloads cancelled and persisted) — a slow auth/chat drain
    /// can no longer consume the budget and get the worker aborted
    /// before that cleanup runs.
    pub async fn shutdown_servers_bounded(&self, bound: Duration) {
        let deadline = tokio::time::Instant::now() + bound;
        let servers = self
            .inner
            .servers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut worker = self
            .inner
            .cookbook_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        // Inline concurrent drains — no spawned task whose JoinHandle
        // could detach and leak the Servers on timeout. Both
        // shutdowns are signalled on their first poll (each sends
        // its stop before awaiting), so a stuck auth drain can
        // neither delay chat's signal nor retain chat's listener.
        // On deadline the drain future drops, dropping both Servers
        // (their Drop re-sends stop); the stop-signalled listener
        // tasks then close their sockets.
        let vectors_server = self
            .inner
            .vectors_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut vectors_worker = self
            .inner
            .vectors_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let drain = async move {
            let vectors = async {
                if let Some(server) = vectors_server {
                    server.shutdown().await;
                }
            };
            let core = async {
                if let Some(servers) = servers {
                    tokio::join!(servers.auth.shutdown(), servers.chat.shutdown());
                }
            };
            tokio::join!(vectors, core);
        };
        let worker_join = async {
            if let Some(worker) = worker.as_mut() {
                let _ = worker.await;
            }
        };
        let vectors_join = async {
            if let Some(worker) = vectors_worker.as_mut() {
                let _ = worker.await;
            }
        };
        if tokio::time::timeout_at(deadline, async {
            tokio::join!(drain, worker_join, vectors_join);
        })
        .await
        .is_err()
        {
            // A worker that outlives the overall shutdown budget must
            // not be able to publish a replacement listener later.
            if let Some(worker) = worker.as_mut() {
                if !worker.is_finished() {
                    worker.abort();
                }
            }
            if let Some(worker) = vectors_worker.as_mut() {
                if !worker.is_finished() {
                    worker.abort();
                }
            }
        }
    }
}

impl Default for CoreHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// A `RedisTarget` on loopback for tests and the placeholder handle:
/// the password is whatever the configuration carried.
#[cfg(test)]
fn loopback_redis(port: u16) -> RedisTarget {
    RedisTarget {
        host: "127.0.0.1".to_string(),
        port,
        password: None,
    }
}

#[cfg(test)]
mod tests {
    include!("lifecycle/ownership_tests.rs");
    use super::*;
    include!("lifecycle/task12_tests.rs");
    include!("lifecycle/vectors_tests.rs");

    #[test]
    fn cookbook_state_details_name_service_and_port() {
        let state = CoreState::PortBusy { by_docker: false };
        assert_eq!(
            state.unavailable_detail("Cookbook", 8004).as_deref(),
            Some("Another program is using port 8004.")
        );
        assert_eq!(
            Kind::Cookbook.api_body(),
            serde_json::json!({"msg":"cookbook"})
        );
    }

    #[test]
    fn forwarding_snapshot_delivers_one_coherent_ownership_struct() {
        let handle = CoreHandle::new();
        let sink = Arc::new(RecordOwnershipSink::default());
        handle.set_ownership_sink(sink.clone());
        let obs = handle.current_observation();

        handle.publish_states(
            CoreState::Listening,
            obs,
            CoreState::PortBusy { by_docker: true },
            obs,
            CoreState::PortBusy { by_docker: false },
            obs,
        );

        assert_eq!(
            sink.events.lock().unwrap().last(),
            Some(&Ownership {
                auth: true,
                chat: true,
                cookbook: false,
            })
        );
    }

    #[derive(Default)]
    struct RecordOwnershipSink {
        events: Mutex<Vec<Ownership>>,
    }

    impl OwnershipSink for RecordOwnershipSink {
        fn set_core_ownership(&self, ownership: Ownership) {
            self.events.lock().unwrap().push(ownership);
        }
    }
    use crate::core::chat::FakeChatStore;
    use crate::core::conversations::ConversationRecord;
    use crate::core::firebase::{VerifiedToken, VerifyError};
    use axum::body::{Body, to_bytes};
    use std::collections::VecDeque;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::time::SystemTime;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // ---- seams -----------------------------------------------------------

    struct StubVerifier {
        valid_token: String,
    }

    impl IdTokenVerifier for StubVerifier {
        fn verify<'a>(
            &'a self,
            id_token: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<VerifiedToken, VerifyError>> + Send + 'a>> {
            let valid = self.valid_token.clone();
            let token = id_token.to_string();
            Box::pin(async move {
                if token == valid {
                    Ok(VerifiedToken {
                        uid: "uid-1".to_string(),
                        email: Some("ada@example.com".to_string()),
                        name: Some("Ada".to_string()),
                        picture: Some(String::new()),
                    })
                } else {
                    Err(VerifyError::Rejected)
                }
            })
        }
    }

    enum Step {
        Fail,
        Gated(Arc<tokio::sync::Notify>, ConnectedCore),
        Ready(ConnectedCore),
    }

    struct Script {
        steps: Mutex<VecDeque<Step>>,
        calls: AtomicUsize,
    }

    impl Script {
        fn new(steps: Vec<Step>) -> Arc<Self> {
            Arc::new(Self {
                steps: Mutex::new(steps.into()),
                calls: AtomicUsize::new(0),
            })
        }

        fn connector(self: &Arc<Self>) -> Connector {
            let script = self.clone();
            Arc::new(move |_config: &CoreConfig, _cancel: &InitCancel| {
                let script = script.clone();
                Box::pin(async move {
                    script.calls.fetch_add(1, AtomicOrdering::SeqCst);
                    let step = script
                        .steps
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or(Step::Fail);
                    match step {
                        Step::Fail => Err(()),
                        Step::Ready(core) => Ok(core),
                        Step::Gated(gate, core) => {
                            gate.notified().await;
                            Ok(core)
                        }
                    }
                })
            })
        }
    }

    async fn working_core(title: &str) -> ConnectedCore {
        let chat = Arc::new(FakeChatStore::new());
        let now = SystemTime::now();
        chat.insert_conversation(ConversationRecord {
            id: "aaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            user_id: "uid-1".to_string(),
            title: title.to_string(),
            created_at: now,
            updated_at: now,
            version: 0,
        });
        ConnectedCore {
            users: Arc::new(InMemoryUserStore::new()),
            chat,
        }
    }

    fn verifier_factory() -> VerifierFactory {
        Arc::new(|_config: &CoreConfig| {
            Arc::new(StubVerifier {
                valid_token: "valid-token".to_string(),
            }) as Arc<dyn IdTokenVerifier>
        })
    }

    fn test_config(redis_port: u16, service_key: &str) -> CoreConfig {
        CoreConfig {
            mongo_uri: Secret::new("mongodb://127.0.0.1:1/nexus-test-db"),
            jwt_secret: Secret::new("jwt-test-secret"),
            redis: loopback_redis(redis_port),
            service_key: Secret::new(service_key),
            project_id: "proj-test".to_string(),
            cookbook: None,
            hf_token: None,
        }
    }

    fn test_cookbook_config(config: &mut CoreConfig, root: &std::path::Path) {
        let paths = super::super::cookbook::paths::CookbookPaths::new(root.to_path_buf())
            .expect("temporary Cookbook paths");
        let tls = super::super::cookbook::tls::ensure_material(&paths.tls_dir())
            .expect("temporary Cookbook TLS material");
        config.cookbook = Some(super::super::config::CookbookRuntimeConfig { paths, tls });
    }

    async fn cookbook_get(port: u16, path: &str, key: &str) -> Option<(u16, String)> {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        stream
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nx-nexus-service-key: {key}\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .ok()?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.ok()?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let (head, body) = text.split_once("\r\n\r\n")?;
        let status = head.split_whitespace().nth(1)?.parse().ok()?;
        Some((status, body.to_string()))
    }

    async fn cookbook_tls_get(
        port: u16,
        path: &str,
        key: &str,
        pinned_cert: &str,
    ) -> Result<(u16, String), String> {
        let mut roots = rustls::RootCertStore::empty();
        let certificate = rustls::pki_types::CertificateDer::from(
            super::super::cookbook::tls::certificate_der(pinned_cert)
                .map_err(|error| error.to_string())?,
        );
        roots.add(certificate).map_err(|error| error.to_string())?;
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|error| error.to_string())?;
        let name = rustls::pki_types::ServerName::try_from("localhost")
            .map_err(|error| error.to_string())?;
        let mut stream = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(name, stream)
            .await
            .map_err(|error| error.to_string())?;
        stream
            .write_all(
                format!(
                    "GET {path} HTTP/1.1\r\nHost: localhost\r\nx-nexus-service-key: {key}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        stream
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| error.to_string())?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let (head, body) = text
            .split_once("\r\n\r\n")
            .ok_or_else(|| "missing HTTP response separator".to_string())?;
        let status = head
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| "missing HTTP status".to_string())?
            .parse()
            .map_err(|error: std::num::ParseIntError| error.to_string())?;
        Ok((status, body.to_string()))
    }

    #[tokio::test]
    async fn cookbook_binds_when_config_arrives_after_auth_bind_loop_returns() {
        let auth_port = spare_port();
        let chat_port = spare_port();
        let cookbook_port = spare_port();
        let handle = CoreHandle::with_seams(
            Script::new(vec![]).connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        handle
            .clone()
            .run_bind_loop(
                auth_port,
                chat_port,
                (cookbook_port, 0),
                Arc::new(FakeChecker {
                    auth: false,
                    chat: false,
                }),
            )
            .await;
        assert_eq!(handle.auth_state(), CoreState::Listening);
        assert_eq!(handle.cookbook_state(), CoreState::Starting);

        let root =
            std::env::temp_dir().join(format!("nexus-cookbook-late-config-{}", std::process::id()));
        let mut config = test_config(spare_port(), "late-key");
        test_cookbook_config(&mut config, &root);
        handle.apply_config(config);

        until("late Cookbook listener", || {
            handle.cookbook_state() == CoreState::Listening
        })
        .await;
        let (status, body) = cookbook_get(cookbook_port, "/api", "")
            .await
            .expect("Cookbook listener answers");
        assert_eq!(status, 200);
        assert!(body.contains("\"msg\":\"cookbook\""), "{body}");
        handle.stop();
        handle
            .shutdown_servers_bounded(Duration::from_secs(3))
            .await;
    }

    #[tokio::test]
    async fn cookbook_route_survives_auth_database_connection() {
        let redis_port = start_stub_redis().await;
        let auth_port = spare_port();
        let chat_port = spare_port();
        let cookbook_port = spare_port();
        let handle = CoreHandle::with_seams(
            Script::new(vec![Step::Ready(working_core("connected").await)]).connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        let root =
            std::env::temp_dir().join(format!("nexus-cookbook-after-auth-{}", std::process::id()));
        let mut config = test_config(redis_port, "route-key");
        test_cookbook_config(&mut config, &root);
        handle.apply_config(config);
        handle
            .clone()
            .run_bind_loop(
                auth_port,
                chat_port,
                (cookbook_port, 0),
                Arc::new(FakeChecker {
                    auth: false,
                    chat: false,
                }),
            )
            .await;
        until("auth database connection", || {
            // The test connector returns immediately; this is a liveness
            // condition on the existing init task, not a network probe.
            handle.is_configured()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (status, body) = cookbook_get(cookbook_port, "/cached", "route-key")
            .await
            .expect("Cookbook route remains mounted");
        assert_eq!(status, 200, "{body}");
        handle.stop();
        handle
            .shutdown_servers_bounded(Duration::from_secs(3))
            .await;
    }

    #[tokio::test]
    async fn cookbook_retries_after_its_http_port_is_released() {
        let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cookbook_port = held.local_addr().unwrap().port();
        let handle = CoreHandle::with_seams(
            Arc::new(|_, _| Box::pin(async { Err(()) })),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(50),
        );
        let root =
            std::env::temp_dir().join(format!("nexus-cookbook-retry-{}", std::process::id()));
        let mut config = test_config(spare_port(), "retry-key");
        test_cookbook_config(&mut config, &root);
        handle.apply_config(config);
        handle
            .clone()
            .run_bind_loop(
                spare_port(),
                spare_port(),
                (cookbook_port, 0),
                Arc::new(FakeChecker {
                    auth: false,
                    chat: false,
                }),
            )
            .await;

        until("Cookbook port busy", || {
            handle.cookbook_state() == CoreState::PortBusy { by_docker: false }
        })
        .await;
        drop(held);
        until("Cookbook retry bind", || {
            handle.cookbook_state() == CoreState::Listening
        })
        .await;
        let (status, body) = cookbook_get(cookbook_port, "/api", "")
            .await
            .expect("Cookbook listener answers after retry");
        assert_eq!(status, 200, "{body}");
        handle.stop();
        handle
            .shutdown_servers_bounded(Duration::from_secs(3))
            .await;
    }

    #[tokio::test]
    async fn folder_switch_changes_tls_material_and_old_pin_fails_closed() {
        let http_port = spare_port();
        let tls_port = spare_port();
        let root_a =
            std::env::temp_dir().join(format!("nexus-cookbook-tls-a-{}", std::process::id()));
        let root_b =
            std::env::temp_dir().join(format!("nexus-cookbook-tls-b-{}", std::process::id()));
        let mut config_a = test_config(spare_port(), "tls-key-a");
        test_cookbook_config(&mut config_a, &root_a);
        let old_cert = config_a.cookbook.as_ref().unwrap().tls.cert_pem.clone();
        let mut config_b = test_config(spare_port(), "tls-key-b");
        test_cookbook_config(&mut config_b, &root_b);
        let new_cert = config_b.cookbook.as_ref().unwrap().tls.cert_pem.clone();
        assert_ne!(old_cert, new_cert, "folder roots get distinct TLS pins");

        let handle = CoreHandle::with_seams(
            Arc::new(|_, _| Box::pin(async { Err(()) })),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(50),
        );
        handle.apply_config(config_a);
        handle
            .clone()
            .run_bind_loop(
                spare_port(),
                spare_port(),
                (http_port, tls_port),
                Arc::new(FakeChecker {
                    auth: false,
                    chat: false,
                }),
            )
            .await;
        until("first Cookbook TLS listener", || {
            handle.cookbook_state() == CoreState::Listening
        })
        .await;
        let (status, _) = cookbook_tls_get(tls_port, "/serve/active", "tls-key-a", &old_cert)
            .await
            .expect("the old folder pin connects");
        assert_eq!(status, 200);

        handle.apply_config(config_b);
        // The old listener's router is revoked synchronously, before its
        // store/download shutdown and replacement bind can complete.
        if let Some((status, _)) = cookbook_get(http_port, "/api", "tls-key-a").await {
            assert_eq!(status, 503, "old HTTP generation must fail closed");
        }
        until("replacement Cookbook TLS listener", || {
            handle.cookbook_state() == CoreState::Listening
        })
        .await;
        assert!(
            cookbook_tls_get(tls_port, "/serve/active", "tls-key-b", &old_cert)
                .await
                .is_err(),
            "the old pin must reject the replacement certificate"
        );
        let (status, _) = cookbook_tls_get(tls_port, "/serve/active", "tls-key-b", &new_cert)
            .await
            .expect("the new folder pin connects");
        assert_eq!(status, 200);
        let (status, _) = cookbook_tls_get(tls_port, "/system", "tls-key-b", &new_cert)
            .await
            .expect("TLS rejects the keyed system route");
        assert_eq!(status, 404);

        handle.stop();
        handle
            .shutdown_servers_bounded(Duration::from_secs(3))
            .await;
    }

    // A stub RESP Redis (the pattern tests/auth.rs uses) so a recovered
    // sign-in can complete its session create for real.
    async fn start_stub_redis() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&chunk[..n]);
                                // One command per read in these tests (the
                                // client sends one command and waits).
                                let text = String::from_utf8_lossy(&buf).into_owned();
                                let reply = resp_reply(&text);
                                if stream.write_all(reply.as_bytes()).await.is_err() {
                                    break;
                                }
                                buf.clear();
                            }
                        }
                    }
                });
            }
        });
        port
    }

    fn resp_reply(command: &str) -> String {
        let upper = command.to_ascii_uppercase();
        if upper.contains("AUTH") || upper.contains("PING") || upper.contains("SET") {
            "+OK\r\n".to_string()
        } else if upper.contains("DEL") {
            ":1\r\n".to_string()
        } else if upper.contains("GET") {
            // A miss is fine here: sign-in only SETs.
            "$-1\r\n".to_string()
        } else {
            "-ERR unknown\r\n".to_string()
        }
    }

    // ---- router calls -----------------------------------------------------

    fn request(method: Method, path: &str, headers: &[(&str, &str)], body: &str) -> Request<Body> {
        let mut builder = axum::http::Request::builder().method(method).uri(path);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        if !body.is_empty() {
            builder = builder.header(axum::http::header::CONTENT_LENGTH, body.len());
        }
        builder.body(Body::from(body.to_string())).unwrap()
    }

    async fn call(router: &Router, request: Request<Body>) -> (StatusCode, String) {
        let mut router = router.clone();
        let response = router.call(request).await.expect("infallible");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn old_cookbook_router_is_revoked_before_worker_shutdown() {
        let current = Arc::new(AtomicU64::new(7));
        let router = generation_gated_router(
            Router::new().route("/secret", axum::routing::get(|| async { "old-folder" })),
            7,
            current.clone(),
        );
        let (status, body) = call(&router, request(Method::GET, "/secret", &[], "")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "old-folder");

        current.store(8, Ordering::SeqCst);
        let (status, _) = call(&router, request(Method::GET, "/secret", &[], "")).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn stale_cookbook_failure_cannot_overwrite_new_generation_listening() {
        let handle = CoreHandle::new();
        let mut first = test_config(spare_port(), "first");
        first.cookbook = None;
        handle.apply_config(first);
        let old_generation = handle.generation();
        let mut second = test_config(spare_port(), "second");
        let root =
            std::env::temp_dir().join(format!("nexus-cookbook-selection-{}", std::process::id()));
        test_cookbook_config(&mut second, &root);
        handle.apply_config(second);
        let current_generation = handle.generation();
        assert!(current_generation > old_generation);

        handle.publish_cookbook_for(old_generation, CoreState::Failed);
        handle.publish_cookbook_for(current_generation, CoreState::Listening);
        handle.publish_cookbook_for(old_generation, CoreState::Failed);
        assert_eq!(handle.cookbook_state(), CoreState::Listening);
        handle.stop();
    }

    async fn auth_call(handle: &CoreHandle, request: Request<Body>) -> (StatusCode, String) {
        call(&handle.inner.auth_outer, request).await
    }

    async fn chat_call(handle: &CoreHandle, request: Request<Body>) -> (StatusCode, String) {
        call(&handle.inner.chat_outer, request).await
    }

    const KEYED: [(&str, &str); 2] = [
        ("x-nexus-service-key", "key-test"),
        ("content-type", "application/json"),
    ];

    async fn until_chat_contains(handle: &CoreHandle, needle: &str, key: &str) {
        let headers = [
            ("x-nexus-service-key", key),
            ("x-user-id", "uid-1"),
            ("content-type", "application/json"),
        ];
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let (status, body) =
                chat_call(handle, request(Method::GET, "/conversations", &headers, "")).await;
            if status == StatusCode::OK && body.contains(needle) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "chat never contained {needle:?} (last {status} {body})"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // ---- pending init, recovery, folder switch ------------------------------

    #[tokio::test]
    async fn pending_init_degrades_without_hiding_health_key_order_or_secrets() {
        let redis_port = start_stub_redis().await;
        let gate = Arc::new(tokio::sync::Notify::new());
        let script = Script::new(vec![Step::Gated(
            gate.clone(),
            working_core("Recovered chat").await,
        )]);
        let handle = CoreHandle::with_seams(
            script.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        handle.apply_config(test_config(redis_port, "key-test"));
        assert!(handle.is_configured());

        // Health answers while the database is still connecting.
        let (status, body) = auth_call(&handle, request(Method::GET, "/api", &[], "")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Hello from Auth"), "{body}");
        let (status, body) = chat_call(&handle, request(Method::GET, "/api", &[], "")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Hello from Chat"), "{body}");

        // The key check runs before the body is read, even in an outage:
        // a malformed body with no key is a 403, never a 400.
        let (status, body) = auth_call(
            &handle,
            request(Method::POST, "/google", &[], "not json at all"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(body.contains("FORBIDDEN"), "{body}");
        let (status, body) = chat_call(
            &handle,
            request(Method::POST, "/conversations", &[], "not json"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        // A valid token reaches the (absent) database: sign-in's 503.
        let (status, body) = auth_call(
            &handle,
            request(
                Method::POST,
                "/google",
                &KEYED,
                "{\"idToken\":\"valid-token\"}",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(body.contains("Account database unavailable"), "{body}");
        assert!(!body.contains("mongodb"), "no URI disclosure: {body}");
        assert!(!body.contains("127.0.0.1:1"), "no URI disclosure: {body}");

        // A malformed token is still the verifier's 401.
        let (status, body) = auth_call(
            &handle,
            request(Method::POST, "/google", &KEYED, "{\"idToken\":\"garbage\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert!(body.contains("Invalid or expired token"), "{body}");

        // Keyed chat fails fast with the 500, in well under a few seconds.
        let started = std::time::Instant::now();
        let (status, body) = chat_call(
            &handle,
            request(
                Method::GET,
                "/conversations",
                &[("x-nexus-service-key", "key-test"), ("x-user-id", "uid-1")],
                "",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        assert!(!body.contains("mongodb"), "no URI disclosure: {body}");

        // Recovery: releasing the gated connection installs real stores.
        // (`notify_one` stores a permit, so releasing before the init
        // task's first poll cannot lose the wakeup.)
        gate.notify_one();
        until_chat_contains(&handle, "Recovered chat", "key-test").await;
        let (status, body) = auth_call(
            &handle,
            request(
                Method::POST,
                "/google",
                &KEYED,
                "{\"idToken\":\"valid-token\"}",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("\"user\""), "{body}");
        handle.stop();
    }

    #[tokio::test]
    async fn failed_connect_retries_until_the_database_answers() {
        let redis_port = start_stub_redis().await;
        let script = Script::new(vec![
            Step::Fail,
            Step::Fail,
            Step::Ready(working_core("After retries").await),
        ]);
        let handle = CoreHandle::with_seams(
            script.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        handle.apply_config(test_config(redis_port, "key-test"));
        until_chat_contains(&handle, "After retries", "key-test").await;
        assert_eq!(script.calls.load(AtomicOrdering::SeqCst), 3);
        handle.stop();
    }

    #[tokio::test]
    async fn folder_switch_during_delayed_init_discards_the_late_result() {
        let redis_port = start_stub_redis().await;
        let gate_a = Arc::new(tokio::sync::Notify::new());
        let core_a = working_core("A-stale").await;
        let core_b = working_core("B-current").await;
        // Keyed by configuration, not call order: the two init tasks race
        // freely, but folder A's connection always waits at the gate and
        // folder B's always answers at once.
        let connector: Connector = {
            let gate_a = gate_a.clone();
            Arc::new(move |config: &CoreConfig, _cancel: &InitCancel| {
                let gate_a = gate_a.clone();
                let core_a = core_a.clone();
                let core_b = core_b.clone();
                let gated = config.service_key.as_str() == "key-a";
                Box::pin(async move {
                    if gated {
                        gate_a.notified().await;
                        Ok(core_a)
                    } else {
                        Ok(core_b)
                    }
                })
            })
        };
        let handle = CoreHandle::with_seams(
            connector,
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        // Folder A: init blocked at the gate.
        handle.apply_config(test_config(redis_port, "key-a"));
        // Folder B takes over and connects at once.
        handle.apply_config(test_config(redis_port, "key-b"));
        until_chat_contains(&handle, "B-current", "key-b").await;

        // A's late connection completes now — and must be discarded.
        gate_a.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let headers = [("x-nexus-service-key", "key-b"), ("x-user-id", "uid-1")];
        let (status, body) = chat_call(
            &handle,
            request(Method::GET, "/conversations", &headers, ""),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("B-current"), "{body}");
        assert!(!body.contains("A-stale"), "late result installed: {body}");
        handle.stop();
    }

    #[tokio::test]
    async fn clear_during_pending_init_leaves_no_old_database() {
        let redis_port = start_stub_redis().await;
        let gate = Arc::new(tokio::sync::Notify::new());
        let script = Script::new(vec![Step::Gated(
            gate.clone(),
            working_core("Should never serve").await,
        )]);
        let handle = CoreHandle::with_seams(
            script.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        handle.apply_config(test_config(redis_port, "key-test"));
        assert!(handle.is_configured());
        handle.clear();
        assert!(!handle.is_configured());
        gate.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Unconfigured again: keyed routes refused, /api still answers.
        let (status, _) = chat_call(
            &handle,
            request(
                Method::GET,
                "/conversations",
                &[("x-nexus-service-key", "key-test"), ("x-user-id", "uid-1")],
                "",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = auth_call(&handle, request(Method::GET, "/api", &[], "")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Hello from Auth"), "{body}");
        handle.stop();
    }

    // ---- bind loop -----------------------------------------------------------

    struct FakeChecker {
        auth: bool,
        chat: bool,
    }

    impl PortHolderChecker for FakeChecker {
        fn docker_holds<'a>(
            &'a self,
            service: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            let held = match service {
                "auth" => self.auth,
                _ => self.chat,
            };
            Box::pin(async move { held })
        }
    }

    fn spare_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn tcp_get(port: u16, path: &str) -> Option<(u16, String)> {
        let mut stream = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::TcpStream::connect(("127.0.0.1", port)),
        )
        .await
        .ok()?
        .ok()?;
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                Ok(Ok(n)) => raw.extend_from_slice(&buf[..n]),
            }
        }
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status: u16 = text.split_whitespace().nth(1)?.parse().ok()?;
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default();
        Some((status, body))
    }

    async fn until<F: FnMut() -> bool>(what: &str, mut probe: F) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !probe() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn a_busy_chat_port_releases_auth_then_both_recover() {
        let auth_port = spare_port();
        let chat_port = spare_port();
        // Another program holds only chat's IPv4 loopback.
        let occupier = std::net::TcpListener::bind(("127.0.0.1", chat_port)).unwrap();

        let never = Script::new(vec![]);
        let handle = CoreHandle::with_seams(
            never.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        let loop_handle = handle.clone();
        let bind = tokio::spawn(async move {
            loop_handle
                .run_bind_loop(
                    auth_port,
                    chat_port,
                    (0, 0),
                    Arc::new(FakeChecker {
                        auth: false,
                        chat: true,
                    }),
                )
                .await;
        });

        until("chat busy by docker", || {
            handle.chat_state() == CoreState::PortBusy { by_docker: true }
        })
        .await;
        // Both-or-neither across the pair: auth was bound, then released,
        // so nothing answers on the auth port either.
        assert!(
            tcp_get(auth_port, "/api").await.is_none(),
            "auth must not serve while chat is busy"
        );

        drop(occupier);
        until("both listening", || {
            handle.auth_state() == CoreState::Listening
                && handle.chat_state() == CoreState::Listening
        })
        .await;
        let (status, body) = tcp_get(auth_port, "/api").await.expect("auth answers");
        assert_eq!(status, 200);
        assert!(body.contains("Hello from Auth"), "{body}");
        let (status, body) = tcp_get(chat_port, "/api").await.expect("chat answers");
        assert_eq!(status, 200);
        assert!(body.contains("Hello from Chat"), "{body}");

        // Bounded shutdown releases both ports.
        handle.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
        handle
            .shutdown_servers_bounded(Duration::from_secs(3))
            .await;
        assert!(tcp_get(auth_port, "/api").await.is_none());
        assert!(tcp_get(chat_port, "/api").await.is_none());
    }

    #[tokio::test]
    async fn stop_cuts_a_long_bind_retry_short() {
        let auth_port = spare_port();
        let occupier = std::net::TcpListener::bind(("127.0.0.1", auth_port)).unwrap();
        let never = Script::new(vec![]);
        let handle = CoreHandle::with_seams(
            never.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_secs(30),
        );
        let loop_handle = handle.clone();
        let bind = tokio::spawn(async move {
            loop_handle
                .run_bind_loop(
                    auth_port,
                    spare_port(),
                    (0, 0),
                    Arc::new(FakeChecker {
                        auth: false,
                        chat: false,
                    }),
                )
                .await;
        });
        until("auth busy by another program", || {
            handle.auth_state() == CoreState::PortBusy { by_docker: false }
        })
        .await;
        let started = std::time::Instant::now();
        handle.stop();
        let joined = tokio::time::timeout(Duration::from_secs(3), bind).await;
        assert!(joined.is_ok(), "bind loop did not stop promptly");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
        drop(occupier);
    }

    #[test]
    fn state_details_name_the_service_and_port() {
        assert_eq!(
            CoreState::PortBusy { by_docker: true }.unavailable_detail("auth", 8001),
            Some(
                "The old Docker auth service is still running on port 8001. \
                 Click Start services to replace it."
                    .to_string()
            )
        );
        assert_eq!(
            CoreState::PortBusy { by_docker: false }.unavailable_detail("chat", 8002),
            Some("Another program is using port 8002.".to_string())
        );
        assert_eq!(
            CoreState::Starting.unavailable_detail("auth", 8001),
            Some("The auth service is starting.".to_string())
        );
        assert_eq!(
            CoreState::Failed.unavailable_detail("chat", 8002),
            Some("The chat service could not start.".to_string())
        );
        assert_eq!(CoreState::Listening.unavailable_detail("auth", 8001), None);
        let _ = std::io::stdout().flush();
    }

    #[test]
    fn forwarding_is_allowed_only_for_own_or_docker_confirmed_ports() {
        assert!(CoreState::Listening.forwarding_allowed());
        assert!(CoreState::PortBusy { by_docker: true }.forwarding_allowed());
        assert!(!CoreState::PortBusy { by_docker: false }.forwarding_allowed());
        assert!(!CoreState::Starting.forwarding_allowed());
        assert!(!CoreState::Failed.forwarding_allowed());
    }

    #[tokio::test]
    async fn superseded_init_is_cancelled_before_its_index_phase() {
        let redis_port = start_stub_redis().await;
        let gate_a = Arc::new(tokio::sync::Notify::new());
        let a_index_phase = Arc::new(AtomicUsize::new(0));
        let b_index_phase = Arc::new(AtomicUsize::new(0));
        let core_a = working_core("A-cancelled").await;
        let core_b = working_core("B-current").await;
        // The connector models the production phases (connect, ping,
        // index creation): the flag records entry into the write phase,
        // reached only when the generation token is still live. Folder
        // A's connector waits at the gate; folder B's passes through.
        let connector: Connector = {
            let gate_a = gate_a.clone();
            let a_index_phase = a_index_phase.clone();
            let b_index_phase = b_index_phase.clone();
            Arc::new(move |config: &CoreConfig, cancel: &InitCancel| {
                let gate_a = gate_a.clone();
                let a_index_phase = a_index_phase.clone();
                let b_index_phase = b_index_phase.clone();
                let core_a = core_a.clone();
                let core_b = core_b.clone();
                let cancel = cancel.clone();
                let gated = config.service_key.as_str() == "key-a";
                Box::pin(async move {
                    if gated {
                        gate_a.notified().await;
                        if !cancel.is_cancelled() {
                            a_index_phase.fetch_add(1, AtomicOrdering::SeqCst);
                        }
                        Ok(core_a)
                    } else {
                        if !cancel.is_cancelled() {
                            b_index_phase.fetch_add(1, AtomicOrdering::SeqCst);
                        }
                        Ok(core_b)
                    }
                })
            })
        };
        let handle = CoreHandle::with_seams(
            connector,
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        handle.apply_config(test_config(redis_port, "key-a"));
        // Folder B replaces A while A's connector is still gated: A's
        // token is cancelled and its task aborted.
        handle.apply_config(test_config(redis_port, "key-b"));
        until_chat_contains(&handle, "B-current", "key-b").await;
        assert_eq!(
            b_index_phase.load(AtomicOrdering::SeqCst),
            1,
            "the current generation reaches its write phase"
        );
        gate_a.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            a_index_phase.load(AtomicOrdering::SeqCst),
            0,
            "the superseded generation never reaches index creation"
        );
        handle.stop();
    }

    #[tokio::test]
    async fn stop_wins_over_a_late_bind_and_publishes_nothing() {
        let auth_port = spare_port();
        let chat_port = spare_port();
        let occupier = std::net::TcpListener::bind(("127.0.0.1", auth_port)).unwrap();
        let never = Script::new(vec![]);
        let handle = CoreHandle::with_seams(
            never.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        let loop_handle = handle.clone();
        let bind = tokio::spawn(async move {
            loop_handle
                .run_bind_loop(
                    auth_port,
                    chat_port,
                    (0, 0),
                    Arc::new(FakeChecker {
                        auth: false,
                        chat: false,
                    }),
                )
                .await;
        });
        until("auth busy by another program", || {
            handle.auth_state() == CoreState::PortBusy { by_docker: false }
        })
        .await;
        // Stop lands while the loop is retrying; freeing the port
        // afterwards must not let a late bind publish: no listener is
        // stored, no state flips to Listening, nothing answers.
        handle.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
        drop(occupier);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            handle.auth_state(),
            CoreState::PortBusy { by_docker: false },
            "no late publication after stop"
        );
        assert!(
            tcp_get(auth_port, "/api").await.is_none(),
            "no listener resurrects after stop"
        );
        assert!(tcp_get(chat_port, "/api").await.is_none());
    }

    // ---- fix round 2: retirement latch + stop-at-publication boundary ----

    #[derive(Default)]
    struct RecordSink {
        events: Mutex<Vec<(bool, bool)>>,
        changed: tokio::sync::Notify,
    }

    impl OwnershipSink for RecordSink {
        fn set_core_ownership(&self, ownership: Ownership) {
            self.events
                .lock()
                .unwrap()
                .push((ownership.auth, ownership.chat));
            self.changed.notify_waiters();
        }
    }

    impl RecordSink {
        fn snapshot(&self) -> Vec<(bool, bool)> {
            self.events.lock().unwrap().clone()
        }

        /// Waits until a real sink delivery satisfies `pred` — the
        /// observation is the sink event itself, never port state
        /// published ahead of the notify. Callers wrap this in a
        /// timeout used only as a liveness bound.
        async fn wait_for<F: FnMut(&[(bool, bool)]) -> bool>(
            &self,
            mut pred: F,
        ) -> Vec<(bool, bool)> {
            loop {
                let notified = self.changed.notified();
                tokio::pin!(notified);
                let _ = notified.as_mut().enable();
                let snap = self.snapshot();
                if pred(&snap) {
                    return snap;
                }
                notified.await;
            }
        }
    }

    fn last_event(events: &Arc<RecordSink>) -> (bool, bool) {
        *events
            .events
            .lock()
            .unwrap()
            .last()
            .expect("an ownership event")
    }

    #[tokio::test]
    async fn retirement_revokes_legacy_grants_and_stop_revokes_everything() {
        let never = Script::new(vec![]);
        let handle = CoreHandle::with_seams(
            never.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        let sink = Arc::new(RecordSink::default());
        handle.set_ownership_sink(sink.clone());
        // set_ownership_sink reports the initial (starting) states.
        assert_eq!(last_event(&sink), (false, false));

        let obs0 = handle.current_observation();
        handle.publish_states(
            CoreState::PortBusy { by_docker: true },
            obs0,
            CoreState::Listening,
            obs0,
            CoreState::Failed,
            obs0,
        );
        assert_eq!(last_event(&sink), (true, true));

        // Retirement (single-flight guard) revokes the legacy grant at
        // once; the port we own ourselves keeps forwarding.
        let guard = handle
            .try_begin_retirement()
            .expect("first retirement acquires the guard");
        assert!(
            handle.try_begin_retirement().is_none(),
            "a second overlapping retirement is refused"
        );
        assert_eq!(last_event(&sink), (false, true));
        // Even a fresh-stamped observation cannot re-grant legacy
        // while retiring.
        let obs1 = handle.current_observation();
        handle.publish_states(
            CoreState::PortBusy { by_docker: true },
            obs1,
            CoreState::PortBusy { by_docker: true },
            obs1,
            CoreState::Failed,
            obs1,
        );
        assert_eq!(
            last_event(&sink),
            (false, false),
            "no legacy re-grant while retiring"
        );

        // Guard drop ends retirement WITHOUT re-granting legacy from
        // the stored observation — only a fresh (post-retirement)
        // observation may grant it again.
        drop(guard);
        assert_eq!(
            last_event(&sink),
            (false, false),
            "guard drop does not re-grant stale legacy"
        );
        let obs2 = handle.current_observation();
        handle.publish_states(
            CoreState::PortBusy { by_docker: true },
            obs2,
            CoreState::PortBusy { by_docker: true },
            obs2,
            CoreState::Failed,
            obs2,
        );
        assert_eq!(
            last_event(&sink),
            (true, true),
            "fresh observation re-grants"
        );

        // Stop revokes everything, and no later state publication can
        // reauthorize anything.
        handle.stop();
        assert_eq!(last_event(&sink), (false, false));
        let obs3 = handle.current_observation();
        handle.publish_states(
            CoreState::Listening,
            obs3,
            CoreState::Listening,
            obs3,
            CoreState::Listening,
            obs3,
        );
        assert_eq!(
            last_event(&sink),
            (false, false),
            "no reauthorization after stop"
        );
    }

    struct GateChecker {
        entered: Arc<AtomicBool>,
        release: Arc<tokio::sync::Notify>,
        auth_held: bool,
    }

    impl PortHolderChecker for GateChecker {
        fn docker_holds<'a>(
            &'a self,
            service: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let held = self.auth_held;
            let gated = service == "auth";
            Box::pin(async move {
                if gated {
                    entered.store(true, AtomicOrdering::SeqCst);
                    release.notified().await;
                }
                held
            })
        }
    }

    #[tokio::test]
    async fn stop_during_bind_cycle_never_publishes_a_late_grant() {
        let auth_port = spare_port();
        let chat_port = spare_port();
        let occupier = std::net::TcpListener::bind(("127.0.0.1", auth_port)).unwrap();
        let never = Script::new(vec![]);
        let handle = CoreHandle::with_seams(
            never.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        let sink = Arc::new(RecordSink::default());
        handle.set_ownership_sink(sink.clone());
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(tokio::sync::Notify::new());
        let checker: Arc<dyn PortHolderChecker> = Arc::new(GateChecker {
            entered: entered.clone(),
            release: release.clone(),
            auth_held: true,
        });
        let loop_handle = handle.clone();
        let bind = tokio::spawn(async move {
            loop_handle
                .run_bind_loop(auth_port, chat_port, (0, 0), checker)
                .await;
        });
        // The loop is paused inside its first cycle at the auth docker
        // check (auth bind failed busy, chat bound) — the exact
        // publication boundary. Stop lands now, then the port frees.
        until("auth docker check entered", || {
            entered.load(AtomicOrdering::SeqCst)
        })
        .await;
        handle.stop();
        assert_eq!(last_event(&sink), (false, false), "stop revokes at once");
        let stop_index = sink.events.lock().unwrap().len();
        drop(occupier);
        release.notify_one();
        let finished = tokio::time::timeout(Duration::from_secs(5), bind).await;
        assert!(finished.is_ok(), "bind loop exited after stop");
        let after = sink.events.lock().unwrap()[stop_index..].to_vec();
        assert!(
            after.iter().all(|(auth, chat)| !*auth && !*chat),
            "late cycle publication reauthorized: {after:?}"
        );
        assert!(
            tcp_get(auth_port, "/api").await.is_none(),
            "no listener published after stop"
        );
        assert!(
            tcp_get(chat_port, "/api").await.is_none(),
            "the bound chat listener was rolled back, not published"
        );
    }

    struct OneShotGateChecker {
        entered: Arc<AtomicBool>,
        release: Arc<tokio::sync::Notify>,
        armed: AtomicBool,
        auth_held: bool,
    }

    impl PortHolderChecker for OneShotGateChecker {
        fn docker_holds<'a>(
            &'a self,
            service: &'a str,
            _port: u16,
        ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            let held = self.auth_held;
            let gated = service == "auth" && self.armed.swap(false, AtomicOrdering::SeqCst);
            Box::pin(async move {
                if gated {
                    entered.store(true, AtomicOrdering::SeqCst);
                    release.notified().await;
                }
                held
            })
        }
    }

    #[tokio::test]
    async fn stale_pre_retirement_observation_cannot_restore_legacy_grant() {
        let auth_port = spare_port();
        let chat_port = spare_port();
        let occupier = std::net::TcpListener::bind(("127.0.0.1", auth_port)).unwrap();
        let never = Script::new(vec![]);
        let handle = CoreHandle::with_seams(
            never.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        let sink = Arc::new(RecordSink::default());
        handle.set_ownership_sink(sink.clone());
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(tokio::sync::Notify::new());
        let checker: Arc<dyn PortHolderChecker> = Arc::new(OneShotGateChecker {
            entered: entered.clone(),
            release: release.clone(),
            armed: AtomicBool::new(true),
            auth_held: true,
        });
        let loop_handle = handle.clone();
        let bind = tokio::spawn(async move {
            loop_handle
                .run_bind_loop(auth_port, chat_port, (0, 0), checker)
                .await;
        });
        // The bind cycle is inside its docker check — an observation
        // that STARTED before retirement. Retirement begins, then the
        // check completes and its (now stale) result publishes.
        until("docker check entered", || {
            entered.load(AtomicOrdering::SeqCst)
        })
        .await;
        let guard = handle
            .try_begin_retirement()
            .expect("retirement guard acquired");
        // Wait on the sink delivery the stale publication produces —
        // not on auth_state(), which publish_states writes before it
        // notifies and could therefore be read ahead of the event.
        let before_release = sink.snapshot().len();
        release.notify_one();
        let events = tokio::time::timeout(
            Duration::from_secs(10),
            sink.wait_for(|events| events.len() > before_release),
        )
        .await
        .expect("liveness: stale publication never reached the sink");
        assert!(
            !events.last().expect("stale event").0,
            "legacy grant suppressed while retiring"
        );
        drop(guard);
        assert!(
            !last_event(&sink).0,
            "stale pre-retirement observation re-granted on guard drop"
        );
        // A FRESH cycle (post-retirement observation) may grant again:
        // wait for that actual sink grant, deadline only for liveness.
        let events = tokio::time::timeout(
            Duration::from_secs(10),
            sink.wait_for(|events| events.last().is_some_and(|(auth, _)| *auth)),
        )
        .await
        .expect("liveness: fresh post-retirement confirmation never granted");
        assert!(events.last().expect("fresh grant").0);
        handle.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), bind).await;
        drop(occupier);
    }

    #[tokio::test]
    async fn back_to_back_retirement_handoff_never_grants_legacy_while_second_guard_held() {
        let never = Script::new(vec![]);
        let handle = CoreHandle::with_seams(
            never.connector(),
            verifier_factory(),
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        let sink = Arc::new(RecordSink::default());
        handle.set_ownership_sink(sink.clone());
        // A current legacy observation grants before any retirement.
        let obs0 = handle.current_observation();
        handle.publish_states(
            CoreState::PortBusy { by_docker: true },
            obs0,
            CoreState::PortBusy { by_docker: true },
            obs0,
            CoreState::Failed,
            obs0,
        );
        assert_eq!(last_event(&sink), (true, true));

        // Force the exact handoff interval: the first guard's drop is
        // paused (test seam) at the point the old owner has been made
        // available, before that drop completes. The first guard is
        // dropped on its own thread so this thread can reacquire.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let fired = Arc::new(AtomicBool::new(false));
        handle.set_retirement_handoff_seam(Arc::new(move || {
            if !fired.swap(true, AtomicOrdering::SeqCst) {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            }
        }));
        let guard1 = handle
            .try_begin_retirement()
            .expect("first retirement acquires");
        assert_eq!(last_event(&sink), (false, false));
        let dropper = std::thread::spawn(move || drop(guard1));
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("liveness: first drop never reached the handoff seam");

        // Back-to-back reacquisition inside the handoff interval.
        let guard2 = handle
            .try_begin_retirement()
            .expect("second retirement reacquires in the handoff interval");
        release_tx.send(()).expect("release first drop");
        dropper.join().expect("first drop thread");

        // A bind cycle capturing the generation after both handoffs
        // publishes now, while the second guard is still held (its
        // retirement `rm` would be running): legacy must not grant.
        let obs_after_handoff = handle.current_observation();
        handle.publish_states(
            CoreState::PortBusy { by_docker: true },
            obs_after_handoff,
            CoreState::PortBusy { by_docker: true },
            obs_after_handoff,
            CoreState::Failed,
            obs_after_handoff,
        );
        assert_eq!(
            last_event(&sink),
            (false, false),
            "legacy granted while the second retirement guard was held"
        );

        // After the second guard drops, the observation captured
        // while it was held is stale and still cannot grant.
        drop(guard2);
        handle.publish_states(
            CoreState::PortBusy { by_docker: true },
            obs_after_handoff,
            CoreState::PortBusy { by_docker: true },
            obs_after_handoff,
            CoreState::Failed,
            obs_after_handoff,
        );
        assert_eq!(
            last_event(&sink),
            (false, false),
            "observation from the second retirement re-granted after its drop"
        );

        // Only a fresh post-retirement observation grants again.
        let fresh = handle.current_observation();
        handle.publish_states(
            CoreState::PortBusy { by_docker: true },
            fresh,
            CoreState::PortBusy { by_docker: true },
            fresh,
            CoreState::Failed,
            fresh,
        );
        assert_eq!(
            last_event(&sink),
            (true, true),
            "fresh post-retirement observation did not grant"
        );
        handle.stop();
    }
}
