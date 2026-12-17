// The local service key, checked before any body is read. Every request
// needs `x-nexus-service-key` except `GET /api`, and an empty configured
// key refuses everything (fail closed).

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::extract::Request;
use axum::http::Method;
use axum::response::Response;
use tower_layer::Layer;
use tower_service::Service;

use super::errors::{Code, fail};
use crate::gateway::config::Secret;

pub const SERVICE_KEY_HEADER: &str = "x-nexus-service-key";

#[derive(Clone)]
pub struct ServiceKeyLayer {
    expected: Arc<[u8]>,
}

/// Wraps a finished router so the service key is checked before any route
/// (and therefore before any body is read). Call it last, after every
/// route is added: a layer applied with `Router::layer` covers only the
/// routes that exist when it is called.
pub fn protect(router: axum::Router, expected: &Secret) -> axum::Router {
    router.layer(require_service_key(expected))
}

pub fn require_service_key(expected: &Secret) -> ServiceKeyLayer {
    ServiceKeyLayer {
        expected: Arc::from(expected.as_str().as_bytes()),
    }
}

impl<S> Layer<S> for ServiceKeyLayer {
    type Service = ServiceKey<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ServiceKey {
            inner,
            expected: self.expected.clone(),
        }
    }
}

#[derive(Clone)]
pub struct ServiceKey<S> {
    inner: S,
    expected: Arc<[u8]>,
}

impl<S> Service<Request> for ServiceKey<S>
where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let open = request.method() == Method::GET && request.uri().path() == "/api";
        let admitted = open || self.admits(&request);
        if !admitted {
            let denied = fail(Code::Forbidden, None, None);
            return Box::pin(async move { Ok(denied) });
        }
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        Box::pin(async move { inner.call(request).await })
    }
}

impl<S> ServiceKey<S> {
    fn admits(&self, request: &Request) -> bool {
        !self.expected.is_empty()
            && request
                .headers()
                .get(SERVICE_KEY_HEADER)
                .is_some_and(|provided| constant_time_eq(provided.as_bytes(), &self.expected))
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let difference = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    difference == 0
}
