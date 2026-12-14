// Owner-scoped attendance snapshot store: a byte-compatible Rust port of
// RC3's desktop/attendance/project.mjs (`createAttendanceStore`).
//
// Layout on disk is RC3's exactly, so one profile works with both apps:
//   <root>/owners/<sha256(owner)>/active.json
//   <root>/owners/<sha256(owner)>/revisions/<revisionId>.mjs
// where <root> is `<userData>/attendance`. Writes are serialized per owner,
// revisions are write-once, and active.json is published by writing an
// exclusive sibling temp file and renaming it over the old one. Corrupt
// persisted state fails closed. Record contents and owner ids are never
// logged; errors carry only a code and a fixed message.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex as TokioMutex;

use crate::attendance::template::{
    BASE_REVISION_ID, BASE_SHA256, Revision, render, sha256_hex, trusted,
};

/// RC3's Electron userData directory name under %APPDATA%.
pub const RC3_PROFILE: &str = "nexus-ai-desktop";

const STORE_VERSION: u32 = 1;
const STUDENTS: [&str; 2] = ["Alex Demo", "Blair Demo"];
const STATUSES: [&str; 2] = ["present", "absent"];
const MAX_SOURCE_BYTES: usize = 256 * 1024;

/// `<userData>/attendance`: the store root for a given user-data directory.
pub fn attendance_root(user_data: impl Into<PathBuf>) -> PathBuf {
    user_data.into().join("attendance")
}

/// The store root for this machine's profile: `$NEXUS_USER_DATA/attendance`
/// when that variable is set (tests), otherwise
/// `%APPDATA%/nexus-ai-desktop/attendance`. Computing the path touches
/// nothing on disk; no command is wired to it yet.
pub fn default_root() -> PathBuf {
    if let Ok(root) = std::env::var("NEXUS_USER_DATA")
        && !root.is_empty()
    {
        return attendance_root(root);
    }
    if let Ok(appdata) = std::env::var("APPDATA")
        && !appdata.is_empty()
    {
        return attendance_root(PathBuf::from(appdata).join(RC3_PROFILE));
    }
    attendance_root(RC3_PROFILE)
}

/// One attendance row. Exactly these two keys are accepted when parsing, and
/// both values are constrained to the reviewed schema.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub student: String,
    pub status: String,
}

/// A snapshot as returned to callers and (later) serialized to the renderer
/// as `{snapshotId, revisionId, records, source}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub snapshot_id: String,
    pub revision_id: String,
    pub records: Vec<Record>,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    UnsupportedInput,
    StoreCorrupt,
    StaleSnapshot,
    NotAuthenticated,
    /// An unexpected fault (disk, randomness). Task 6 maps this to
    /// `verification-unavailable`; it is never a validation outcome.
    Io,
}

impl StoreError {
    pub fn code(&self) -> &'static str {
        match self {
            StoreError::UnsupportedInput => "unsupported-input",
            StoreError::StoreCorrupt => "store-corrupt",
            StoreError::StaleSnapshot => "stale-snapshot",
            StoreError::NotAuthenticated => "not-authenticated",
            StoreError::Io => "verification-unavailable",
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            StoreError::UnsupportedInput => "invalid attendance input",
            StoreError::StoreCorrupt => "attendance store is corrupt",
            StoreError::StaleSnapshot => "attendance snapshot changed",
            StoreError::NotAuthenticated => "attendance session is no longer current",
            StoreError::Io => "attendance store unavailable",
        };
        f.write_str(message)
    }
}

impl std::error::Error for StoreError {}

type Result<T> = std::result::Result<T, StoreError>;

// --- validation (ported from project.mjs) --------------------------------------

fn is_valid_owner(owner: &str) -> bool {
    !owner.is_empty() && owner.encode_utf16().count() <= 512
}

fn check_owner(owner: &str) -> Result<()> {
    if is_valid_owner(owner) {
        Ok(())
    } else {
        Err(StoreError::UnsupportedInput)
    }
}

fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_snapshot_id(value: &str) -> bool {
    value
        .strip_prefix("snap-")
        .is_some_and(|rest| is_lower_hex(rest, 32))
}

fn check_snapshot_id(value: &str) -> Result<()> {
    if is_snapshot_id(value) {
        Ok(())
    } else {
        Err(StoreError::UnsupportedInput)
    }
}

fn is_revision_id(value: &str) -> bool {
    value == BASE_REVISION_ID || is_lower_hex(value, 64)
}

fn is_valid_record(record: &Record) -> bool {
    STUDENTS.contains(&record.student.as_str()) && STATUSES.contains(&record.status.as_str())
}

fn check_record(record: &Record) -> Result<()> {
    if is_valid_record(record) {
        Ok(())
    } else {
        Err(StoreError::UnsupportedInput)
    }
}

// Source bytes come from the trusted renderer only. The store still checks
// the candidate against its own content hash and the reviewed set so a caller
// cannot smuggle arbitrary code into the active project.
fn check_revision(revision: &Revision) -> Result<()> {
    if revision.source.is_empty()
        || revision.source.len() > MAX_SOURCE_BYTES
        || !is_revision_id(&revision.revision_id)
    {
        return Err(StoreError::UnsupportedInput);
    }
    let expected = if revision.revision_id == BASE_REVISION_ID {
        BASE_SHA256
    } else {
        revision.revision_id.as_str()
    };
    if sha256_hex(revision.source) != expected {
        return Err(StoreError::UnsupportedInput);
    }
    match trusted(revision.source) {
        Some(reviewed) if reviewed.revision_id == revision.revision_id => Ok(()),
        _ => Err(StoreError::UnsupportedInput),
    }
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut buffer = vec![0_u8; bytes];
    getrandom::fill(&mut buffer).map_err(|_| StoreError::Io)?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

fn new_snapshot_id() -> Result<String> {
    Ok(format!("snap-{}", random_hex(16)?))
}

// --- paths -----------------------------------------------------------------------

struct OwnerPaths {
    active: PathBuf,
    revisions: PathBuf,
}

impl OwnerPaths {
    fn revision(&self, revision_id: &str) -> PathBuf {
        self.revisions.join(format!("{revision_id}.mjs"))
    }
}

// The on-disk active file. Field order is the serialization order, matching
// RC3's JSON.stringify({version, snapshotId, revisionId, records}). Extra
// top-level keys are ignored when reading, exactly as RC3 ignores them.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveFile {
    version: u32,
    snapshot_id: String,
    revision_id: String,
    records: Vec<Record>,
}

/// The attendance snapshot store rooted at `root` (RC3: `<userData>/attendance`).
#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    locks: Arc<Mutex<HashMap<String, Arc<TokioMutex<()>>>>>,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        assert!(
            !root.as_os_str().is_empty(),
            "attendance store root required"
        );
        Self {
            root,
            locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn lock_for(&self, owner: &str) -> Arc<TokioMutex<()>> {
        let key = sha256_hex(owner);
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(TokioMutex::new(())))
            .clone()
    }

    fn owner_paths(&self, owner: &str) -> OwnerPaths {
        let directory = self.root.join("owners").join(sha256_hex(owner));
        let revisions = directory.join("revisions");
        let active = directory.join("active.json");
        OwnerPaths { active, revisions }
    }

    async fn ensure_revisions_dir(&self, paths: &OwnerPaths) -> Result<()> {
        fs::create_dir_all(&paths.revisions)
            .await
            .map_err(|_| StoreError::Io)
    }

    async fn publish(&self, path: &Path, data: &str) -> Result<()> {
        let temporary = PathBuf::from(format!("{}.{}.tmp", path.display(), random_hex(8)?));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .await
            .map_err(|_| StoreError::Io)?;
        if file.write_all(data.as_bytes()).await.is_err() {
            let _ = fs::remove_file(&temporary).await;
            return Err(StoreError::Io);
        }
        drop(file);
        if fs::rename(&temporary, path).await.is_err() {
            let _ = fs::remove_file(&temporary).await;
            return Err(StoreError::Io);
        }
        Ok(())
    }

    async fn read_source(&self, paths: &OwnerPaths, revision_id: &str) -> Result<String> {
        if !is_revision_id(revision_id) {
            return Err(StoreError::StoreCorrupt);
        }
        let bytes = match fs::read(paths.revision(revision_id)).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::StoreCorrupt);
            }
            Err(_) => return Err(StoreError::Io),
        };
        let source = String::from_utf8(bytes).map_err(|_| StoreError::StoreCorrupt)?;
        let expected = if revision_id == BASE_REVISION_ID {
            BASE_SHA256
        } else {
            revision_id
        };
        if sha256_hex(&source) != expected {
            return Err(StoreError::StoreCorrupt);
        }
        Ok(source)
    }

    // Write-once revision storage. Re-publishing identical bytes is allowed;
    // a different payload under the same id means persisted state cannot be
    // trusted.
    async fn keep_revision(
        &self,
        paths: &OwnerPaths,
        revision_id: &str,
        source: &str,
    ) -> Result<()> {
        let target = paths.revision(revision_id);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .await
        {
            Ok(mut file) => {
                file.write_all(source.as_bytes())
                    .await
                    .map_err(|_| StoreError::Io)?;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = fs::read(&target)
                    .await
                    .map_err(|_| StoreError::StoreCorrupt)?;
                if existing != source.as_bytes() {
                    return Err(StoreError::StoreCorrupt);
                }
                Ok(())
            }
            Err(_) => Err(StoreError::Io),
        }
    }

    async fn read_active(&self, paths: &OwnerPaths) -> Result<Option<Snapshot>> {
        let bytes = match fs::read(&paths.active).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StoreError::Io),
        };
        let parsed: ActiveFile =
            serde_json::from_slice(&bytes).map_err(|_| StoreError::StoreCorrupt)?;
        if parsed.version != STORE_VERSION || !is_snapshot_id(&parsed.snapshot_id) {
            return Err(StoreError::StoreCorrupt);
        }
        if parsed.records.iter().any(|record| !is_valid_record(record)) {
            return Err(StoreError::StoreCorrupt);
        }
        let records: Vec<Record> = parsed
            .records
            .iter()
            .map(|record| Record {
                student: record.student.clone(),
                status: record.status.clone(),
            })
            .collect();
        let source = self.read_source(paths, &parsed.revision_id).await?;
        Ok(Some(Snapshot {
            snapshot_id: parsed.snapshot_id,
            revision_id: parsed.revision_id,
            records,
            source,
        }))
    }

    async fn write_active(&self, paths: &OwnerPaths, snapshot: &Snapshot) -> Result<()> {
        let data = serde_json::to_string(&ActiveFile {
            version: STORE_VERSION,
            snapshot_id: snapshot.snapshot_id.clone(),
            revision_id: snapshot.revision_id.clone(),
            records: snapshot.records.clone(),
        })
        .map_err(|_| StoreError::Io)?;
        self.publish(&paths.active, &data).await
    }

    async fn load_or_create(&self, paths: &OwnerPaths) -> Result<Snapshot> {
        if let Some(existing) = self.read_active(paths).await? {
            return Ok(existing);
        }
        let initial = render(None);
        if initial.revision_id != BASE_REVISION_ID || sha256_hex(initial.source) != BASE_SHA256 {
            return Err(StoreError::StoreCorrupt);
        }
        self.ensure_revisions_dir(paths).await?;
        self.keep_revision(paths, &initial.revision_id, initial.source)
            .await?;
        let created = Snapshot {
            snapshot_id: new_snapshot_id()?,
            revision_id: BASE_REVISION_ID.to_string(),
            records: Vec::new(),
            source: initial.source.to_string(),
        };
        self.write_active(paths, &created).await?;
        Ok(created)
    }

    pub async fn open(&self, owner: &str) -> Result<Snapshot> {
        check_owner(owner)?;
        let lock = self.lock_for(owner);
        let _guard = lock.lock().await;
        let paths = self.owner_paths(owner);
        self.ensure_revisions_dir(&paths).await?;
        self.load_or_create(&paths).await
    }

    pub async fn save(
        &self,
        owner: &str,
        expected_snapshot_id: &str,
        record: &Record,
    ) -> Result<Snapshot> {
        check_owner(owner)?;
        check_snapshot_id(expected_snapshot_id)?;
        check_record(record)?;
        let lock = self.lock_for(owner);
        let _guard = lock.lock().await;
        let paths = self.owner_paths(owner);
        self.ensure_revisions_dir(&paths).await?;
        let active = self.load_or_create(&paths).await?;
        if active.snapshot_id != expected_snapshot_id {
            return Err(StoreError::StaleSnapshot);
        }
        let mut records = active.records.clone();
        match records.iter().position(|row| row.student == record.student) {
            Some(index) => records[index] = record.clone(),
            None => records.push(record.clone()),
        }
        let next = Snapshot {
            snapshot_id: new_snapshot_id()?,
            revision_id: active.revision_id,
            records,
            source: active.source,
        };
        self.write_active(&paths, &next).await?;
        Ok(next)
    }

    pub async fn promote<F, Fut>(
        &self,
        owner: &str,
        expected_snapshot_id: &str,
        revision: &Revision,
        guard: F,
    ) -> Result<Snapshot>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = bool>,
    {
        check_owner(owner)?;
        check_snapshot_id(expected_snapshot_id)?;
        check_revision(revision)?;
        let lock = self.lock_for(owner);
        let _guard = lock.lock().await;
        let paths = self.owner_paths(owner);
        self.ensure_revisions_dir(&paths).await?;
        let active = self.load_or_create(&paths).await?;
        if active.snapshot_id != expected_snapshot_id {
            return Err(StoreError::StaleSnapshot);
        }
        if !guard().await {
            return Err(StoreError::NotAuthenticated);
        }
        self.keep_revision(&paths, &revision.revision_id, revision.source)
            .await?;
        let next = Snapshot {
            snapshot_id: new_snapshot_id()?,
            revision_id: revision.revision_id.clone(),
            records: active.records,
            source: revision.source.to_string(),
        };
        self.write_active(&paths, &next).await?;
        Ok(next)
    }
}
