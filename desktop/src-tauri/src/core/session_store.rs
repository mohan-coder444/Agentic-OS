// The session store (Stage 5, Task 4): the keyed, expiring records Redis held
// (`session:<sid>` → `{"userId","createdAt"}`, 7-day TTL). The desktop app
// runs core and gateway in one process, so one in-memory map backed by one
// file replaces the RESP client; both halves share an `Arc<SessionStore>`.
//
// Hygiene: keys are session ids and values hold user ids, so nothing here
// ever logs or formats either. Failures are reported by a fixed label.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How often the process that owns the store drops expired entries.
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// `%LOCALAPPDATA%\Nexus AI\Sessions\sessions.json`, derived from the given
/// value of `LOCALAPPDATA` (never hard-coded); `None` when it is unset or
/// empty. The desktop app and `nexus-core` both resolve the default here.
pub fn default_sessions_file(local_app_data: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let base = local_app_data.filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(base)
            .join("Nexus AI")
            .join("Sessions")
            .join("sessions.json"),
    )
}

/// The session file could not be written. Carries nothing: the path, keys and
/// values are not for logs or response bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreError;

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("session store unavailable")
    }
}

impl std::error::Error for StoreError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    value: String,
    expires_at: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct FileShape {
    version: u32,
    entries: BTreeMap<String, Entry>,
}

const FILE_VERSION: u32 = 1;

/// Keyed string records with an expiry, held in memory and mirrored to one
/// JSON file.
///
/// # File format (stable; the replay starter seeds sessions by writing it)
///
/// ```json
/// {
///   "version": 1,
///   "entries": {
///     "session:<sid>": { "value": "<string>", "expires_at": <unix seconds> }
///   }
/// }
/// ```
///
/// * `version` is the number `1`.
/// * `entries` maps each key to its record. The key is `session:` followed by
///   the session id. The `value` is the record as a string: for a session,
///   the JSON text `{"userId":"<id>","createdAt":"<ISO-8601 UTC>"}`.
/// * `expires_at` is an absolute expiry in whole seconds since the Unix
///   epoch (a non-negative integer). An entry is live while `now <
///   expires_at`; at or after it, the entry is a miss and is removed.
/// * Writes are atomic: a temp file `sessions.json.tmp` in the same
///   directory is written and fsynced, then renamed over the file. Every
///   `set_ex` and `del` writes. A file that is not valid JSON of this shape
///   (or has another `version`) is renamed to
///   `sessions.json.corrupt-<unix seconds>` at open and the store starts
///   empty. A missing file is an empty store. A file that cannot be read at
///   all, or cannot be renamed aside, closes the store: every operation
///   returns `StoreError` until it is reopened, and the file is not touched.
/// * A `del` whose write fails still revokes the record in memory, and keeps
///   returning `StoreError` (even for an absent key) until a write succeeds.
pub struct SessionStore {
    path: PathBuf,
    /// Set at construction and never cleared: the file could not be read or
    /// set aside (or there is no file at all), so every operation fails
    /// until a new store is opened. Nothing is ever written in this state.
    closed: bool,
    state: Mutex<State>,
}

struct State {
    entries: BTreeMap<String, Entry>,
    /// A change (a `del`, an expiry removal) is in memory but not yet in the
    /// file. The file may still hold a revoked session, so `del` keeps
    /// failing until a write succeeds.
    pending: bool,
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionStore { .. }")
    }
}

impl SessionStore {
    /// Opens the store at `path`: loads the file, then drops expired
    /// entries. A missing file is an empty store. A file that is not valid
    /// JSON of the documented shape (or has another `version`) is renamed
    /// aside and the store starts empty. A file that cannot be read, or a
    /// set-aside that fails, leaves the store closed: every operation
    /// returns `StoreError` until it is reopened, and the unseen file is
    /// never overwritten. Never panics; logs fixed labels only.
    pub fn open(path: impl Into<PathBuf>) -> SessionStore {
        let path = path.into();
        let (entries, closed) = match load(&path) {
            Ok(entries) => (entries, false),
            Err(()) => (BTreeMap::new(), true),
        };
        let store = SessionStore {
            path,
            closed,
            state: Mutex::new(State {
                entries,
                pending: false,
            }),
        };
        store.prune_expired();
        store
    }

    /// A store with no file behind it (no profile folder to put one in):
    /// every operation returns `StoreError`.
    pub fn unavailable() -> SessionStore {
        SessionStore {
            path: PathBuf::new(),
            closed: true,
            state: Mutex::new(State {
                entries: BTreeMap::new(),
                pending: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes the whole map; the pending flag follows the outcome.
    fn persist(&self, state: &mut State) -> Result<(), StoreError> {
        let result = write(&self.path, &state.entries);
        state.pending = result.is_err();
        result
    }

    /// The live value for `key`. An expired entry is a miss and is removed.
    pub async fn get(&self, key: &str) -> Result<Option<String>, StoreError> {
        if self.closed {
            return Err(StoreError);
        }
        let mut state = self.lock();
        match state.entries.get(key) {
            None => Ok(None),
            Some(entry) if entry.expires_at > now_seconds() => Ok(Some(entry.value.clone())),
            Some(_) => {
                state.entries.remove(key);
                // Already invisible; a failed write stays pending.
                let _ = self.persist(&mut state);
                Ok(None)
            }
        }
    }

    /// Stores `value` under `key` for `seconds`, replacing any record. The
    /// record is kept only if the file write succeeds.
    pub async fn set_ex(&self, key: &str, value: &str, seconds: u64) -> Result<(), StoreError> {
        if self.closed {
            return Err(StoreError);
        }
        let mut state = self.lock();
        let was_pending = state.pending;
        let previous = state.entries.insert(
            key.to_owned(),
            Entry {
                value: value.to_owned(),
                expires_at: now_seconds().saturating_add(seconds),
            },
        );
        if let Err(error) = self.persist(&mut state) {
            match previous {
                Some(previous) => state.entries.insert(key.to_owned(), previous),
                None => state.entries.remove(key),
            };
            state.pending = was_pending;
            return Err(error);
        }
        Ok(())
    }

    /// Removes `key`; an absent key is not an error unless an earlier
    /// removal is still waiting to reach the file, in which case this
    /// retries the write and reports its outcome. If a write fails the
    /// record is still gone from memory (revoked at once) and the error is
    /// returned.
    pub async fn del(&self, key: &str) -> Result<(), StoreError> {
        if self.closed {
            return Err(StoreError);
        }
        let mut state = self.lock();
        let removed = state.entries.remove(key).is_some();
        if !removed && !state.pending {
            return Ok(());
        }
        self.persist(&mut state)
    }

    /// Drops every expired entry and rewrites the file when any went.
    pub fn prune_expired(&self) {
        if self.closed {
            return;
        }
        let mut state = self.lock();
        let now = now_seconds();
        let before = state.entries.len();
        state.entries.retain(|_, entry| entry.expires_at > now);
        if (state.entries.len() != before || state.pending) && self.persist(&mut state).is_err() {
            eprintln!("nexus-core: session store prune write failed");
        }
    }
}

/// Runs `prune_expired` every `period` in the calling tokio runtime (the
/// store's owner). The first tick is a full period away: `open` already pruned.
pub fn spawn_pruner(store: Arc<SessionStore>, period: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(prune_loop(store, period))
}

/// The pruner's body, for owners that spawn on their own runtime (the
/// desktop app uses Tauri's).
pub async fn prune_loop(store: Arc<SessionStore>, period: Duration) {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    loop {
        interval.tick().await;
        store.prune_expired();
    }
}

/// `Err(())` means the file exists but could not be read, or could not be
/// set aside: the store must close rather than start empty over unseen data.
fn load(path: &Path) -> Result<BTreeMap<String, Entry>, ()> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeMap::new());
        }
        Err(_) => {
            eprintln!("nexus-core: session file unreadable, session store unavailable");
            return Err(());
        }
    };
    match serde_json::from_slice::<FileShape>(&bytes) {
        Ok(shape) if shape.version == FILE_VERSION => Ok(shape.entries),
        _ => set_aside(path),
    }
}

fn set_aside(path: &Path) -> Result<BTreeMap<String, Entry>, ()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".corrupt-{}", now_seconds()));
    if fs::rename(path, path.with_file_name(name)).is_err() {
        eprintln!(
            "nexus-core: session file invalid and could not be set aside, session store unavailable"
        );
        return Err(());
    }
    eprintln!("nexus-core: session file invalid, set aside, started empty");
    Ok(BTreeMap::new())
}
fn write(path: &Path, entries: &BTreeMap<String, Entry>) -> Result<(), StoreError> {
    let body = serde_json::to_vec(&FileShape {
        version: FILE_VERSION,
        entries: entries.clone(),
    })
    .map_err(|_| StoreError)?;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let result = (|| {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = File::create(&tmp)?;
        file.write_all(&body)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(StoreError);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    pub(crate) struct TestDir(PathBuf);

    impl TestDir {
        pub(crate) fn new(name: &str) -> TestDir {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "nexus-sessions-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            TestDir(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }

        pub(crate) fn file(&self) -> PathBuf {
            self.0.join("sessions.json")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A store in a fresh temp dir, for tests in other modules.
    pub(crate) fn temp_store(name: &str) -> (TestDir, Arc<SessionStore>) {
        let dir = TestDir::new(name);
        let store = Arc::new(SessionStore::open(dir.file()));
        (dir, store)
    }

    fn file_json(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(path).expect("read file")).expect("file is json")
    }

    #[tokio::test]
    async fn set_get_del_round_trip() {
        let (dir, store) = temp_store("round-trip");
        assert_eq!(store.get("session:a").await, Ok(None));
        store.set_ex("session:a", "v1", 60).await.expect("set");
        assert_eq!(store.get("session:a").await, Ok(Some("v1".into())));
        store.set_ex("session:a", "v2", 60).await.expect("replace");
        assert_eq!(store.get("session:a").await, Ok(Some("v2".into())));
        store.del("session:a").await.expect("del");
        assert_eq!(store.get("session:a").await, Ok(None));
        store.del("session:a").await.expect("del of an absent key");
        assert_eq!(file_json(&dir.file())["entries"], serde_json::json!({}));
    }

    #[tokio::test]
    async fn expired_entry_is_a_miss() {
        let (dir, store) = temp_store("expired");
        store.set_ex("session:old", "x", 0).await.expect("set");
        store.set_ex("session:new", "y", 60).await.expect("set");
        assert_eq!(store.get("session:old").await, Ok(None));
        let json = file_json(&dir.file());
        assert!(json["entries"].get("session:old").is_none());
        assert!(json["entries"].get("session:new").is_some());
        assert_eq!(store.get("session:new").await, Ok(Some("y".into())));
    }

    #[tokio::test]
    async fn survives_reopen() {
        let (dir, store) = temp_store("reopen");
        store.set_ex("session:a", "kept", 3600).await.expect("set");
        drop(store);
        let reopened = SessionStore::open(dir.file());
        assert_eq!(reopened.get("session:a").await, Ok(Some("kept".into())));
    }

    #[tokio::test]
    async fn file_format_is_the_documented_shape() {
        let (dir, store) = temp_store("shape");
        let before = now_seconds();
        store
            .set_ex("session:s1", "{\"userId\":\"u\"}", 100)
            .await
            .expect("set");
        let json = file_json(&dir.file());
        assert_eq!(json["version"], 1);
        let entry = &json["entries"]["session:s1"];
        assert_eq!(entry["value"], "{\"userId\":\"u\"}");
        let expires = entry["expires_at"].as_u64().expect("unix seconds");
        assert!(expires >= before + 100 && expires <= now_seconds() + 100);
        // A file written by hand in this shape is read back.
        let seeded = TestDir::new("seeded");
        fs::create_dir_all(seeded.path()).unwrap();
        fs::write(
            seeded.file(),
            format!(
                "{{\"version\":1,\"entries\":{{\"session:z\":{{\"value\":\"v\",\"expires_at\":{}}}}}}}",
                now_seconds() + 500
            ),
        )
        .unwrap();
        let seeded_store = SessionStore::open(seeded.file());
        assert_eq!(seeded_store.get("session:z").await, Ok(Some("v".into())));
    }

    #[tokio::test]
    async fn prune_runs_on_open_and_hourly() {
        assert_eq!(PRUNE_INTERVAL, Duration::from_secs(3600));
        let dir = TestDir::new("prune");
        fs::create_dir_all(dir.path()).unwrap();
        let now = now_seconds();
        fs::write(
            dir.file(),
            format!(
                "{{\"version\":1,\"entries\":{{\
                 \"session:dead\":{{\"value\":\"a\",\"expires_at\":{}}},\
                 \"session:live\":{{\"value\":\"b\",\"expires_at\":{}}}}}}}",
                now - 10,
                now + 1000
            ),
        )
        .unwrap();
        let store = Arc::new(SessionStore::open(dir.file()));
        let json = file_json(&dir.file());
        assert!(
            json["entries"].get("session:dead").is_none(),
            "pruned at open"
        );
        assert!(json["entries"].get("session:live").is_some());

        store.set_ex("session:soon", "c", 0).await.expect("set");
        store.prune_expired();
        assert!(
            file_json(&dir.file())["entries"]
                .get("session:soon")
                .is_none()
        );

        // The periodic task calls the same method (short period, real time).
        store.set_ex("session:later", "d", 0).await.expect("set");
        let task = spawn_pruner(store.clone(), Duration::from_millis(20));
        let mut gone = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if file_json(&dir.file())["entries"]
                .get("session:later")
                .is_none()
            {
                gone = true;
                break;
            }
        }
        task.abort();
        assert!(gone, "the pruner dropped the expired entry");
    }

    #[tokio::test]
    async fn corrupt_session_file_is_set_aside() {
        let dir = TestDir::new("corrupt");
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.file(), b"{ not json").unwrap();
        let store = SessionStore::open(dir.file());
        assert_eq!(store.get("session:a").await, Ok(None));
        let aside: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("sessions.json.corrupt-"))
            .collect();
        assert_eq!(aside.len(), 1, "one set-aside file: {aside:?}");
        assert_eq!(fs::read(dir.path().join(&aside[0])).unwrap(), b"{ not json");
        store
            .set_ex("session:a", "ok", 60)
            .await
            .expect("usable after");
        assert_eq!(store.get("session:a").await, Ok(Some("ok".into())));
    }

    #[tokio::test]
    async fn wrong_version_is_set_aside_too() {
        let dir = TestDir::new("version");
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.file(), b"{\"version\":2,\"entries\":{}}").unwrap();
        let _store = SessionStore::open(dir.file());
        assert!(!dir.file().exists());
    }

    #[tokio::test]
    async fn write_is_atomic_temp_then_rename() {
        let (dir, store) = temp_store("atomic");
        // A stale temp file from a crashed write is overwritten, not read.
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.path().join("sessions.json.tmp"), b"junk").unwrap();
        store.set_ex("session:a", "v", 60).await.expect("set");
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["sessions.json".to_owned()],
            "no temp left behind"
        );
        assert_eq!(file_json(&dir.file())["entries"]["session:a"]["value"], "v");
    }

    /// Makes every write fail: a directory sits where the temp file goes.
    fn block_writes(dir: &TestDir) -> PathBuf {
        let blocker = dir.path().join("sessions.json.tmp");
        fs::create_dir_all(&blocker).unwrap();
        blocker
    }

    #[tokio::test]
    async fn failed_write_is_a_store_error_and_keeps_memory_honest() {
        let (dir, store) = temp_store("unwritable");
        block_writes(&dir);
        assert_eq!(store.set_ex("session:a", "v", 60).await, Err(StoreError));
        assert_eq!(
            store.get("session:a").await,
            Ok(None),
            "failed set left no record"
        );
    }

    #[tokio::test]
    async fn a_failed_del_revokes_in_memory_and_keeps_failing_until_persisted() {
        let (dir, store) = temp_store("del-retry");
        store.set_ex("session:a", "v", 60).await.expect("set");
        let blocker = block_writes(&dir);

        assert_eq!(store.del("session:a").await, Err(StoreError));
        assert_eq!(
            store.get("session:a").await,
            Ok(None),
            "revoked at once in memory"
        );
        assert_eq!(
            store.del("session:a").await,
            Err(StoreError),
            "a retry must not report success while the stale file survives"
        );
        assert_eq!(
            file_json(&dir.file())["entries"]["session:a"]["value"],
            "v",
            "the stale record is still on disk"
        );

        fs::remove_dir_all(&blocker).unwrap();
        assert_eq!(store.del("session:a").await, Ok(()), "retry persists");
        let reopened = SessionStore::open(dir.file());
        assert_eq!(reopened.get("session:a").await, Ok(None), "gone for good");
        assert_eq!(store.del("session:a").await, Ok(()), "now truly a no-op");
    }

    #[tokio::test]
    async fn a_failed_del_is_persisted_by_the_next_successful_write() {
        let (dir, store) = temp_store("del-next-write");
        store.set_ex("session:a", "v", 60).await.expect("set");
        let blocker = block_writes(&dir);
        assert_eq!(store.del("session:a").await, Err(StoreError));
        fs::remove_dir_all(&blocker).unwrap();
        store.set_ex("session:b", "w", 60).await.expect("set b");
        let reopened = SessionStore::open(dir.file());
        assert_eq!(reopened.get("session:a").await, Ok(None));
        assert_eq!(reopened.get("session:b").await, Ok(Some("w".into())));
    }

    #[tokio::test]
    async fn an_unreadable_file_fails_closed_and_is_never_overwritten() {
        let dir = TestDir::new("unreadable");
        // A directory where the file belongs: not NotFound, not parseable.
        fs::create_dir_all(dir.file()).unwrap();
        let store = SessionStore::open(dir.file());
        assert_eq!(store.get("session:a").await, Err(StoreError));
        assert_eq!(store.set_ex("session:a", "v", 60).await, Err(StoreError));
        assert_eq!(store.del("session:a").await, Err(StoreError));
        store.prune_expired();
        assert!(dir.file().is_dir(), "nothing replaced the unseen data");
        let aside = fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".corrupt-")
            })
            .count();
        assert_eq!(aside, 0, "an I/O error is not quarantined");
        fs::remove_dir_all(dir.file()).unwrap();
        let reopened = SessionStore::open(dir.file());
        assert_eq!(reopened.get("session:a").await, Ok(None), "usable again");
    }

    #[tokio::test]
    async fn a_failed_quarantine_fails_closed_and_keeps_the_file() {
        let dir = TestDir::new("quarantine-fails");
        fs::create_dir_all(dir.path()).unwrap();
        fs::write(dir.file(), b"{ not json").unwrap();
        // Occupy every set-aside name the open can pick with a directory.
        let now = now_seconds();
        for stamp in now.saturating_sub(1)..now + 30 {
            fs::create_dir_all(dir.path().join(format!("sessions.json.corrupt-{stamp}"))).unwrap();
        }
        let store = SessionStore::open(dir.file());
        assert_eq!(store.set_ex("session:a", "v", 60).await, Err(StoreError));
        assert_eq!(store.get("session:a").await, Err(StoreError));
        assert_eq!(
            fs::read(dir.file()).unwrap(),
            b"{ not json",
            "the unseen data is untouched"
        );
    }

    #[tokio::test]
    async fn an_unavailable_store_refuses_everything() {
        let store = SessionStore::unavailable();
        assert_eq!(store.get("session:a").await, Err(StoreError));
        assert_eq!(store.set_ex("session:a", "v", 60).await, Err(StoreError));
        assert_eq!(store.del("session:a").await, Err(StoreError));
        store.prune_expired();
    }

    #[test]
    fn default_file_is_under_local_app_data() {
        let local = std::ffi::OsStr::new("C:\\Users\\x\\AppData\\Local");
        assert_eq!(
            default_sessions_file(Some(local)),
            Some(
                PathBuf::from(local)
                    .join("Nexus AI")
                    .join("Sessions")
                    .join("sessions.json")
            )
        );
        assert_eq!(default_sessions_file(None), None);
        assert_eq!(default_sessions_file(Some(std::ffi::OsStr::new(""))), None);
    }

    #[test]
    fn debug_and_errors_show_no_data() {
        let dir = TestDir::new("debug");
        let store = SessionStore::open(dir.file());
        assert_eq!(format!("{store:?}"), "SessionStore { .. }");
        assert_eq!(StoreError.to_string(), "session store unavailable");
    }
}
