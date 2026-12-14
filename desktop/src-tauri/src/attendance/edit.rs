// Attendance edit orchestration: a Rust port of RC3's
// desktop/attendance/build.mjs (`createAttendanceBuild`), independent of
// Tauri so tests can inject fakes for the store, session, worker, verifier
// and document guard exactly as build.test.mjs does.
//
// The renderer may only name an existing snapshot and either one record or a
// short brief. Everything that decides an outcome comes from a trusted
// source: the owner from the gateway session, the candidate source from the
// reviewed template, the verdict from the isolated verifier, and the guard
// from the IPC sender. Failures are one of a small stable set of codes, and
// the result is sanitized to ok/code/snapshot/checks{name,ok} only.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::attendance::store::{Record, Snapshot, Store, StoreError};
use crate::attendance::template::{Revision, Status, render};
use crate::attendance::verify::{Check, Verdict, VerdictStatus};
use crate::attendance::worker::{Propose, WorkerError};

pub use crate::attendance::worker::BoxFut;

const STATUS_FILTER: &str = "add-status-filter";
const STUDENTS: [&str; 2] = ["Alex Demo", "Blair Demo"];
const STATUSES: [&str; 2] = ["absent", "present"];
const MAX_BRIEF_UNITS: usize = 2000;
const MAX_SNAPSHOT_ID_UNITS: usize = 128;
const MAX_PROPOSALS: usize = 2;
const INVALID_OPERATION: &str = "invalid-operation";

/// The guard the store runs inside its owner lock, immediately before the
/// active write. It belongs to the trusted caller, never to the renderer.
pub type PromotionGuard = Box<dyn FnOnce() -> BoxFut<'static, bool> + Send>;

/// The snapshot store surface the orchestration needs.
pub trait StoreOps: Send + Sync {
    fn open(&self, owner: String) -> BoxFut<'_, Result<Snapshot, StoreError>>;
    fn save(
        &self,
        owner: String,
        expected_snapshot_id: String,
        record: Record,
    ) -> BoxFut<'_, Result<Snapshot, StoreError>>;
    fn promote(
        &self,
        owner: String,
        expected_snapshot_id: String,
        revision: Revision,
        guard: PromotionGuard,
    ) -> BoxFut<'_, Result<Snapshot, StoreError>>;
}

/// The trusted session lookup: the gateway-named owner, if any.
pub trait SessionResolver: Send + Sync {
    fn resolve_owner(&self) -> BoxFut<'_, Option<String>>;
}

/// Whether the exact document that sent the call still holds the bridge.
pub trait IsCurrent: Send + Sync {
    fn is_current(&self) -> BoxFut<'_, bool>;
}

/// The trusted verifier for one reviewed revision.
pub trait VerifyOps: Send + Sync {
    fn verify(&self, revision: Revision, records: Vec<Record>) -> BoxFut<'_, Verdict>;
}

/// The real store (Task 4) behind the `StoreOps` surface.
pub struct RealStore(pub Store);

impl StoreOps for RealStore {
    fn open(&self, owner: String) -> BoxFut<'_, Result<Snapshot, StoreError>> {
        let store = self.0.clone();
        Box::pin(async move { store.open(&owner).await })
    }
    fn save(
        &self,
        owner: String,
        expected_snapshot_id: String,
        record: Record,
    ) -> BoxFut<'_, Result<Snapshot, StoreError>> {
        let store = self.0.clone();
        Box::pin(async move { store.save(&owner, &expected_snapshot_id, &record).await })
    }
    fn promote(
        &self,
        owner: String,
        expected_snapshot_id: String,
        revision: Revision,
        guard: PromotionGuard,
    ) -> BoxFut<'_, Result<Snapshot, StoreError>> {
        let store = self.0.clone();
        Box::pin(async move {
            store
                .promote(&owner, &expected_snapshot_id, &revision, guard)
                .await
        })
    }
}

/// Cancels a verification run when its owning future ends, however it ends.
/// Dropping the verify future itself would strand the staging directory;
/// cancelling the token makes the spawned run clean up after itself.
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Releases one owner's in-flight edit slot whenever the owning future
/// ends — normal return, early return, drop/abort, or panic unwinding
/// through it (RC3's `try/finally`). Without this a dropped edit would
/// wedge its owner at `busy` until restart.
struct InFlight {
    set: Arc<Mutex<HashSet<String>>>,
    owner: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.owner);
    }
}

/// The real gateway verifier (Task 5) behind the `VerifyOps` surface. The
/// run is spawned and always ended by cancelling its token, never by
/// dropping its future.
pub struct RealVerifier;

impl VerifyOps for RealVerifier {
    fn verify(&self, revision: Revision, records: Vec<Record>) -> BoxFut<'_, Verdict> {
        Box::pin(async move {
            let token = CancellationToken::new();
            let guard = CancelOnDrop(token.clone());
            let spawned_token = token.clone();
            let handle = tokio::spawn(async move {
                crate::attendance::verify::verify(&revision, &records, spawned_token).await
            });
            let verdict = match handle.await {
                Ok(verdict) => verdict,
                Err(_) => Verdict {
                    status: VerdictStatus::Blocked,
                    checks: Vec::new(),
                    failed: Vec::new(),
                    reason: Some("verification unavailable".to_string()),
                    duration: None,
                },
            };
            // End the run by cancelling its token, as every path must.
            drop(guard);
            verdict
        })
    }
}

// --- result shaping (sanitizeAttendance) -------------------------------------

fn fail(code: &str) -> Value {
    json!({ "ok": false, "code": code })
}

fn sanitize_checks(checks: &[Check]) -> Value {
    Value::Array(
        checks
            .iter()
            .map(|check| json!({ "name": check.name, "ok": check.ok }))
            .collect(),
    )
}

fn fail_with_checks(code: &str, checks: Option<Vec<Check>>) -> Value {
    let mut result = json!({ "ok": false, "code": code });
    if let Some(checks) = checks {
        result["checks"] = sanitize_checks(&checks);
    }
    result
}

fn snapshot_value(snapshot: &Snapshot) -> Value {
    json!({
        "snapshotId": snapshot.snapshot_id,
        "revisionId": snapshot.revision_id,
        "records": snapshot.records,
        "source": snapshot.source,
    })
}

fn ok_snapshot(snapshot: Snapshot) -> Value {
    json!({ "ok": true, "snapshot": snapshot_value(&snapshot) })
}

/// Only the result crosses the bridge: a code, the snapshot the store
/// exposes (ids, records, reviewed source) and check names. No paths,
/// prompts, stderr, check detail, reasons or model text. This is RC3's
/// `sanitizeAttendance`, applied again at the command boundary.
pub fn sanitize_result(result: &Value) -> Value {
    let mut clean = json!({ "ok": result.get("ok") == Some(&Value::Bool(true)) });
    if let Some(code) = result.get("code").and_then(Value::as_str) {
        clean["code"] = json!(code);
    }
    if let Some(snapshot) = result.get("snapshot") {
        if let Some(object) = snapshot.as_object() {
            let mut kept = serde_json::Map::new();
            for key in ["snapshotId", "revisionId", "records", "source"] {
                if let Some(value) = object.get(key) {
                    kept.insert(key.to_string(), value.clone());
                }
            }
            clean["snapshot"] = Value::Object(kept);
        } else {
            clean["snapshot"] = snapshot.clone();
        }
    }
    if let Some(checks) = result.get("checks").and_then(Value::as_array) {
        let kept: Vec<Value> = checks
            .iter()
            .filter_map(|check| {
                let name = check.get("name")?.as_str()?;
                let ok = check.get("ok")?.as_bool()?;
                Some(json!({ "name": name, "ok": ok }))
            })
            .collect();
        clean["checks"] = Value::Array(kept);
    }
    clean
}

/// RC3's `answerAttendance` (main.js): run one build future and sanitize
/// whatever it answers; an unexpected fault — a panic inside the build, a
/// cancelled task — is still an outcome, not a rejected call. The future
/// runs in its own spawned task so a panic surfaces as a `JoinError` here
/// instead of propagating to the renderer.
pub async fn answer_attendance<F>(run: F) -> Value
where
    F: Future<Output = Value> + Send + 'static,
{
    match tokio::spawn(run).await {
        Ok(value) => sanitize_result(&value),
        Err(_) => json!({ "ok": false, "code": "verification-unavailable" }),
    }
}

fn store_failure(error: &StoreError) -> Value {
    match error {
        StoreError::StaleSnapshot => fail("stale-snapshot"),
        StoreError::NotAuthenticated => fail("not-authenticated"),
        StoreError::UnsupportedInput => fail("unsupported-input"),
        // A corrupt or unreadable store, or an unexpected storage fault, is
        // an availability problem; never the caller's mistake.
        StoreError::StoreCorrupt | StoreError::Io => fail("verification-unavailable"),
    }
}

// --- request validation (raw renderer input) ----------------------------------

fn utf16_units(text: &str) -> usize {
    text.encode_utf16().count()
}

// Own keys only, no more and no fewer. This refuses a spoofed owner, a
// caller-supplied source, or a Docker option beside a valid field.
fn has_exact_keys(value: &Value, keys: &[&str]) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
}

fn snapshot_id(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let units = utf16_units(text);
    (1..=MAX_SNAPSHOT_ID_UNITS)
        .contains(&units)
        .then(|| text.to_string())
}

fn parse_record(value: &Value) -> Option<Record> {
    if !has_exact_keys(value, &["student", "status"]) {
        return None;
    }
    let student = value.get("student")?.as_str()?;
    let status = value.get("status")?.as_str()?;
    if !STUDENTS.contains(&student) || !STATUSES.contains(&status) {
        return None;
    }
    Some(Record {
        student: student.to_string(),
        status: status.to_string(),
    })
}

fn parse_proposal(value: &Value) -> Option<Status> {
    if !has_exact_keys(value, &["operation", "status"]) {
        return None;
    }
    if value.get("operation")?.as_str()? != STATUS_FILTER {
        return None;
    }
    match value.get("status")?.as_str()? {
        "absent" => Some(Status::Absent),
        "present" => Some(Status::Present),
        _ => None,
    }
}

fn is_identifier(name: &str) -> bool {
    // ^[a-z][a-z-]{0,63}$
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    name.len() <= 64 && bytes.all(|b| b.is_ascii_lowercase() || b == b'-')
}

// Only the names of failing checks travel back to the worker — never their
// detail text, never the reason, never the candidate source.
fn failed_identifiers(verdict: &Verdict) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in verdict.failed.iter().chain(
        verdict
            .checks
            .iter()
            .filter(|check| !check.ok)
            .map(|check| &check.name),
    ) {
        if is_identifier(name) && !out.contains(name) {
            out.push(name.clone());
        }
    }
    out.truncate(32);
    out
}

// --- the build ------------------------------------------------------------------

/// One orchestrator per call (its document guard belongs to that call);
/// the in-flight set is shared across calls.
pub struct Build {
    store: Arc<dyn StoreOps>,
    session: Arc<dyn SessionResolver>,
    propose: Arc<dyn Propose>,
    verify: Arc<dyn VerifyOps>,
    is_current: Arc<dyn IsCurrent>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    max_attempts: usize,
}

impl Build {
    pub fn new(
        store: Arc<dyn StoreOps>,
        session: Arc<dyn SessionResolver>,
        propose: Arc<dyn Propose>,
        verify: Arc<dyn VerifyOps>,
        is_current: Arc<dyn IsCurrent>,
        in_flight: Arc<Mutex<HashSet<String>>>,
    ) -> Self {
        Self::with_max_attempts(
            store,
            session,
            propose,
            verify,
            is_current,
            in_flight,
            MAX_PROPOSALS,
        )
    }

    pub fn with_max_attempts(
        store: Arc<dyn StoreOps>,
        session: Arc<dyn SessionResolver>,
        propose: Arc<dyn Propose>,
        verify: Arc<dyn VerifyOps>,
        is_current: Arc<dyn IsCurrent>,
        in_flight: Arc<Mutex<HashSet<String>>>,
        max_attempts: usize,
    ) -> Self {
        // Two proposals total. A caller cannot raise the ceiling.
        let max_attempts = max_attempts.clamp(1, MAX_PROPOSALS);
        Self {
            store,
            session,
            propose,
            verify,
            is_current,
            in_flight,
            max_attempts,
        }
    }

    async fn is_current_document(&self) -> bool {
        self.is_current.is_current().await
    }

    // The only source of identity. A None or an empty string is nobody.
    async fn resolve_owner(&self) -> Option<String> {
        self.session
            .resolve_owner()
            .await
            .filter(|owner| !owner.is_empty())
    }

    // The document check comes first and again after the gateway answers:
    // the gateway call is not made on behalf of a document that no longer
    // holds the bridge.
    async fn session(&self) -> Option<String> {
        if !self.is_current_document().await {
            return None;
        }
        let owner = self.resolve_owner().await?;
        if !self.is_current_document().await {
            return None;
        }
        Some(owner)
    }

    // Re-run inside the store's owner queue, immediately before the active
    // rename: the exact document must still be registered, and the gateway
    // must still name the same owner. Passed to the store, never rendered.
    fn promotion_guard(&self, owner: &str) -> PromotionGuard {
        let is_current = Arc::clone(&self.is_current);
        let session = Arc::clone(&self.session);
        let owner = owner.to_string();
        Box::new(move || {
            let is_current = Arc::clone(&is_current);
            let session = Arc::clone(&session);
            let owner = owner.clone();
            Box::pin(async move {
                if !is_current.is_current().await {
                    return false;
                }
                session
                    .resolve_owner()
                    .await
                    .filter(|resolved| !resolved.is_empty())
                    == Some(owner)
            })
        })
    }

    pub async fn open(&self, request: Option<&Value>) -> Value {
        // RC3: any argument at all is unsupported. In Tauri a missing or
        // null payload is no argument; any object is unsupported.
        if let Some(request) = request
            && !request.is_null()
        {
            return fail("unsupported-input");
        }
        let Some(owner) = self.session().await else {
            return fail("not-authenticated");
        };
        let snapshot = match self.store.open(owner).await {
            Ok(snapshot) => snapshot,
            Err(error) => return store_failure(&error),
        };
        if !self.is_current_document().await {
            return fail("not-authenticated");
        }
        ok_snapshot(snapshot)
    }

    pub async fn save(&self, request: Option<&Value>) -> Value {
        let Some(request) = request else {
            return fail("unsupported-input");
        };
        if !has_exact_keys(request, &["snapshotId", "record"]) {
            return fail("unsupported-input");
        }
        let (Some(snapshot_id), Some(record)) = (
            request.get("snapshotId").and_then(snapshot_id),
            request.get("record").and_then(parse_record),
        ) else {
            return fail("unsupported-input");
        };
        let Some(owner) = self.session().await else {
            return fail("not-authenticated");
        };
        // A fresh pair, so nothing rides along on the caller's object.
        let record = Record {
            student: record.student,
            status: record.status,
        };
        let snapshot = match self.store.save(owner, snapshot_id, record).await {
            Ok(snapshot) => snapshot,
            Err(error) => return store_failure(&error),
        };
        if !self.is_current_document().await {
            return fail("not-authenticated");
        }
        ok_snapshot(snapshot)
    }

    pub async fn edit(&self, request: Option<&Value>) -> Value {
        let Some(request) = request else {
            return fail("unsupported-input");
        };
        if !has_exact_keys(request, &["snapshotId", "brief"]) {
            return fail("unsupported-input");
        }
        let brief = request.get("brief").and_then(Value::as_str);
        let snapshot_id = request.get("snapshotId").and_then(snapshot_id);
        let (Some(snapshot_id), Some(brief)) = (snapshot_id, brief) else {
            return fail("unsupported-input");
        };
        if brief.trim().is_empty() || utf16_units(brief) > MAX_BRIEF_UNITS {
            return fail("unsupported-input");
        }

        let Some(owner) = self.session().await else {
            return fail("not-authenticated");
        };
        // One edit per owner at a time. `busy` is a stable answer, not a
        // queue, so a second click cannot silently produce a revision.
        {
            let mut editing = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if editing.contains(&owner) {
                return fail("busy");
            }
            editing.insert(owner.clone());
        }
        // Held across the run: removal happens on every exit path —
        // normal return, early return, drop/abort, panic — never wedging
        // the owner at `busy`.
        let _in_flight = InFlight {
            set: Arc::clone(&self.in_flight),
            owner: owner.clone(),
        };
        self.run_edit(&owner, &snapshot_id, brief).await
    }

    async fn run_edit(&self, owner: &str, snapshot_id: &str, brief: &str) -> Value {
        // The edit is tied to the snapshot the renderer saw. An older one
        // is stale before the worker is even asked.
        let active = match self.store.open(owner.to_string()).await {
            Ok(active) => active,
            Err(error) => return store_failure(&error),
        };
        if active.snapshot_id != snapshot_id {
            return fail("stale-snapshot");
        }
        if !self.is_current_document().await {
            return fail("not-authenticated");
        }

        let mut feedback: Option<Vec<String>> = None;
        let mut checks: Option<Vec<Check>> = None;
        for _attempt in 0..self.max_attempts {
            let proposal: Value = match self
                .propose
                .propose(brief.to_string(), feedback.clone())
                .await
            {
                Ok(proposal) => proposal,
                Err(WorkerError) => {
                    // The pinned worker is unavailable. No second provider.
                    return fail("verification-unavailable");
                }
            };
            if !self.is_current_document().await {
                return fail("not-authenticated");
            }
            let Some(status) = parse_proposal(&proposal) else {
                feedback = Some(vec![INVALID_OPERATION.to_string()]);
                continue;
            };

            // The candidate is stamped from the reviewed template only; the
            // proposal merely selects one reviewed operation.
            let candidate = render(Some(status));
            let verdict = self
                .verify
                .verify(candidate.clone(), active.records.clone())
                .await;
            if !self.is_current_document().await {
                return fail("not-authenticated");
            }

            if verdict.status == VerdictStatus::Blocked {
                return fail_with_checks("verification-unavailable", Some(verdict.checks));
            }
            if verdict.status != VerdictStatus::Passed {
                feedback = Some(failed_identifiers(&verdict));
                checks = Some(verdict.checks);
                continue;
            }

            let snapshot = match self
                .store
                .promote(
                    owner.to_string(),
                    snapshot_id.to_string(),
                    candidate,
                    self.promotion_guard(owner),
                )
                .await
            {
                Ok(snapshot) => snapshot,
                Err(error) => return store_failure(&error),
            };
            // A true race after the rename cannot be undone; the queue
            // guard is the authoritative gate. This last read only keeps a
            // page that navigated away during the commit from learning the
            // outcome.
            if !self.is_current_document().await {
                return fail("not-authenticated");
            }
            let mut result = ok_snapshot(snapshot);
            result["checks"] = sanitize_checks(&verdict.checks);
            return result;
        }
        fail_with_checks("verification-failed", checks)
    }
}
