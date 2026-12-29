// The gateway: RC3's Node gateway (`backend/gateway/index.js`) served
// from the Rust core, byte-for-byte on the wire. Order is load-bearing
// and mirrors RC3's middleware stack: CORS first (so even a 401 carries
// the CORS headers a browser needs to read it), then the session check,
// then the owned `/api` route, the four service proxies, and finally
// Express's 404 page.
//
// Until `configure` is called the gateway is unconfigured: `/api`
// answers, preflights answer, and everything else is 503
// `SERVICE_UNAVAILABLE` — the app window still opens without a backend.

pub mod config;
pub mod cors;
pub mod errors;
mod guard;
pub mod proxy;
pub mod session;

pub use config::{ConfigError, DEFAULT_ORIGINS, GatewayConfig, Secret, SecretString, Upstreams};
pub use guard::{AgentGate, AgentIdentity};

use std::sync::{Arc, RwLock};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, Method, Uri, header};
use axum::response::Response;
use serde_json::Value;

use crate::core::lifecycle::Ownership;

/// RC3's exact public set (`requireSession.js`): method + path, no
/// trailing-slash twins. `/api` is public only as `GET`.
fn is_public(method: &Method, path: &str) -> bool {
    matches!(
        (method.as_str(), path),
        ("GET", "/api")
            | ("POST", "/auth/google")
            | ("POST", "/auth/logout")
            | ("GET", "/auth/api")
            | ("GET", "/chat/api")
            | ("GET", "/agent/api")
            | ("GET", "/cookbook/api")
    )
}

/// Express `app.get("/api")` is non-strict and answers HEAD as well:
/// `/api` and `/api/`, GET and HEAD.
fn is_api_route(method: &Method, path: &str) -> bool {
    (method == Method::GET || method == Method::HEAD) && (path == "/api" || path == "/api/")
}

struct Runtime {
    config: Arc<GatewayConfig>,
    client: proxy::GatewayClient,
}

/// The gateway handle. Clone it freely: clones share one configuration
/// slot, so `configure` on any clone reconfigures every clone.
#[derive(Clone, Default)]
pub struct Gateway {
    runtime: Arc<RwLock<Option<Arc<Runtime>>>>,
    guards: Arc<RwLock<guard::Guards>>,
}

impl Gateway {
    /// An unconfigured gateway: `/api` and CORS preflights answer,
    /// everything else is 503 until `configure` is called.
    pub fn new() -> Self {
        Self::default()
    }

    /// Atomically (re)configures the gateway. In-flight requests keep
    /// the snapshot they started with.
    ///
    /// An empty `jwt_secret` or `service_key` is refused: the call is a
    /// no-op and the previous state is retained (a never-configured
    /// gateway stays unconfigured, answering `/api` and 503s). A secret
    /// that verifies nothing and a key that admits nothing must never
    /// silently install.
    pub fn configure(&self, config: GatewayConfig) {
        if config.jwt_secret.is_empty() || config.service_key.is_empty() {
            return;
        }
        let config = Arc::new(config);
        let runtime = Arc::new(Runtime {
            client: proxy::build_client(),
            config,
        });
        *self.runtime.write().expect("gateway lock poisoned") = Some(runtime);
    }

    /// Returns the gateway to the unconfigured state (`/api` answers,
    /// everything else 503): the loaded folder changed and its replacement
    /// configuration could not be loaded, so the previous folder's secrets
    /// must not silently stay in effect. In-flight requests keep the
    /// snapshot they started with.
    pub fn clear(&self) {
        *self.runtime.write().expect("gateway lock poisoned") = None;
    }

    pub fn is_configured(&self) -> bool {
        self.runtime
            .read()
            .expect("gateway lock poisoned")
            .is_some()
    }

    /// Restricts (or re-allows) forwarding to the desktop's embedded
    /// auth/chat/Cookbook services. Read live per request - unlike the
    /// configuration snapshot - so revocation takes effect at once.
    /// The standalone gateway never calls this and forwards freely.
    pub fn set_core_ownership(&self, ownership: Ownership) {
        self.guards
            .write()
            .expect("gateway lock poisoned")
            .set_core([ownership.auth, ownership.chat, ownership.cookbook]);
    }

    /// Forwards `/agent` only while `gate` answers true, asked per request.
    pub fn set_agent_gate(&self, gate: AgentGate) {
        self.guards.write().expect("gateway lock poisoned").agent = Some(gate);
    }

    /// Lets a request accepted for one agent be refused when another has
    /// taken its place before it is sent.
    pub fn set_agent_identity(&self, identity: AgentIdentity) {
        self.guards.write().expect("gateway lock poisoned").identity = Some(identity);
    }

    /// Runs `hook` on each guarded request once its connection is open and
    /// before the claim is checked again.
    #[doc(hidden)]
    pub fn set_before_send_hook_for_test(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        self.guards
            .write()
            .expect("gateway lock poisoned")
            .before_send = Some(hook);
    }

    // Whether what a request was accepted against is unchanged: the same
    // configuration and the same owner.
    fn may_send(&self, runtime: &Arc<Runtime>, claim: guard::Claim) -> bool {
        let hook = self
            .guards
            .read()
            .expect("gateway lock poisoned")
            .before_send
            .clone();
        if let Some(hook) = hook {
            hook();
        }
        self.snapshot()
            .is_some_and(|current| Arc::ptr_eq(&current, runtime))
            && guard::still_holds(&self.guards, claim)
    }

    fn snapshot(&self) -> Option<Arc<Runtime>> {
        self.runtime.read().expect("gateway lock poisoned").clone()
    }

    pub fn router(&self) -> axum::Router {
        let gateway = self.clone();
        axum::Router::new().fallback(move |request: Request| {
            let gateway = gateway.clone();
            async move { handle(gateway, request).await }
        })
    }
}

/// Binds the gateway on both loopback addresses (both or neither),
/// reusing Stage 1's `Server` handle.
pub async fn serve_gateway(
    gateway: Gateway,
    port: u16,
) -> Result<crate::server::Server, crate::server::Error> {
    crate::server::serve_router(gateway.router(), port).await
}

async fn handle(gateway: Gateway, request: Request<Body>) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok().map(ToString::to_string));
    let runtime = gateway.snapshot();
    let allowed: Vec<String> = match &runtime {
        Some(runtime) => runtime.config.allowed_origins.clone(),
        None => DEFAULT_ORIGINS.iter().map(|s| s.to_string()).collect(),
    };

    // 1. CORS preflight: every OPTIONS is answered here, before the
    //    session check and the proxy, exactly as the `cors` middleware
    //    ends the response itself.
    if method == Method::OPTIONS {
        let requested_headers = request
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .and_then(|value| value.to_str().ok().map(ToString::to_string));
        return cors::preflight(origin.as_deref(), requested_headers.as_deref(), &allowed);
    }

    let cors_headers = cors::simple_headers(origin.as_deref(), &allowed);

    // 2. Unconfigured: /api answers, everything else 503. CORS above has
    //    already run, so these carry the headers too.
    let Some(runtime) = runtime else {
        if is_api_route(&method, &path) {
            return apply_cors(errors::api_ok(), &cors_headers);
        }
        return apply_cors(errors::service_unavailable(), &cors_headers);
    };

    // 3. Session check (requireSession.js), skipped for the exact
    //    public set. OPTIONS never reaches here.
    let user_id: Option<String> = if is_public(&method, &path) {
        None
    } else {
        match check_session(&runtime, request.headers()).await {
            Ok(user_id) => Some(user_id),
            Err(response) => return apply_cors(response, &cors_headers),
        }
    };

    // 4. The gateway's own route.
    if is_api_route(&method, &path) {
        return apply_cors(errors::api_ok(), &cors_headers);
    }

    // 5. The four service mounts, on a path-segment boundary. The
    // desktop-owned mounts first pass the live ownership gate: while
    // a port's owner is unknown, foreign, starting or failed, its
    // traffic is refused here (503, with CORS as every answer here
    // carries) instead of being forwarded - with the service key -
    // to whatever happens to hold the port.
    use guard::Service;
    let upstreams = &runtime.config.upstreams;
    for (prefix, upstream, service) in [
        ("/auth", &upstreams.auth, Service::Auth),
        ("/chat", &upstreams.chat, Service::Chat),
        ("/agent", &upstreams.agent, Service::Agent),
        ("/cookbook", &upstreams.cookbook, Service::Cookbook),
    ] {
        if is_mount(&path, prefix) {
            let Ok(claim) = guard::claim(&gateway.guards, service) else {
                return apply_cors(errors::service_unavailable(), &cors_headers);
            };
            let may_send;
            let link = match claim {
                None => proxy::Link::Pooled(&runtime.client),
                Some(claim) => {
                    let (gateway, runtime) = (&gateway, &runtime);
                    may_send = move || gateway.may_send(runtime, claim);
                    proxy::Link::Fresh(&may_send)
                }
            };
            return proxy::forward(
                link,
                &runtime.config,
                request,
                upstream,
                prefix,
                user_id,
                &cors_headers,
            )
            .await;
        }
    }

    // 6. Nothing claimed it: Express's finalhandler page.
    apply_cors(
        errors::not_found_page(method.as_str(), &path),
        &cors_headers,
    )
}

fn apply_cors(mut response: Response, cors_headers: &[(HeaderName, HeaderValue)]) -> Response {
    cors::apply(response.headers_mut(), cors_headers);
    response
}

fn is_mount(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The session rule: cookie → HS256 JWT → session record whose `userId`
/// string-equals the token's. Store trouble (including a record that is
/// not JSON, which would throw inside RC3's try) is the 503
/// "Session store unavailable"; every credential problem is 401.
async fn check_session(
    runtime: &Runtime,
    headers: &axum::http::HeaderMap,
) -> Result<String, Response> {
    let Some(token) = session::session_cookie(headers) else {
        return Err(errors::not_authenticated());
    };
    let Some(claims) = session::verify_token(&token, &runtime.config.jwt_secret) else {
        return Err(errors::not_authenticated());
    };
    let raw = match runtime
        .config
        .sessions
        .get(&format!("session:{}", claims.sid))
        .await
    {
        Ok(raw) => raw,
        Err(_) => return Err(errors::session_store_unavailable()),
    };
    let Some(raw) = raw else {
        return Err(errors::not_authenticated());
    };
    let record: Value = match serde_json::from_str(&raw) {
        Ok(record) => record,
        Err(_) => return Err(errors::session_store_unavailable()),
    };
    let record_user = record
        .get("userId")
        .map(session::js_string)
        .unwrap_or_else(|| "undefined".to_string());
    if record_user != claims.user_id {
        return Err(errors::not_authenticated());
    }
    Ok(claims.user_id)
}

/// The upstream URI for a mount, exposed for tests in other tasks that
/// build configs: the four services' loopback addresses.
pub fn upstream_uri(host: &str, port: u16) -> Uri {
    format!("http://{host}:{port}")
        .parse()
        .expect("upstream uri")
}
