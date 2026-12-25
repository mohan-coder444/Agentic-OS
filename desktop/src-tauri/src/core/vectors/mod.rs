// The embedded vector store: one JSON file per collection, exact search by
// squared L2 distance over `f32`. Replaces ChromaDB in the Tauri app. The
// whole collection lives in memory behind one mutex; every `add` rewrites the
// file atomically (see `file`). The owner of a record is `metadata["userId"]`.

mod file;
pub mod routes;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const OWNER_KEY: &str = "userId";
const DEFAULT_EMBEDDER: &str = "unknown";
const MAX_COLLECTION_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewRecord {
    pub id: String,
    pub document: String,
    pub metadata: Map<String, Value>,
    pub embedding: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ImportFile {
    pub collection: String,
    pub embedder: String,
    pub dimension: usize,
    pub records: Vec<NewRecord>,
}

/// Errors carry fixed text only, never file contents or record data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VectorError {
    /// The collection file cannot be read or trusted, or a write failed.
    Unavailable,
    DimensionMismatch {
        expected: usize,
        got: usize,
    },
    InvalidMetadata(&'static str),
    /// A duplicate record id, or an import into a store that already has records.
    Conflict,
}

impl fmt::Display for VectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VectorError::Unavailable => f.write_str("vector store unavailable"),
            VectorError::DimensionMismatch { expected, got } => {
                write!(
                    f,
                    "embedding dimension mismatch: expected {expected}, got {got}"
                )
            }
            VectorError::InvalidMetadata(reason) => write!(f, "invalid record: {reason}"),
            VectorError::Conflict => f.write_str("vector store conflict"),
        }
    }
}

impl std::error::Error for VectorError {}

struct State {
    embedder: String,
    dimension: Option<usize>,
    records: Vec<NewRecord>,
    /// The hash file's content when this state last read or wrote the file
    /// (`None`: no file yet). A write is refused if the disk no longer matches.
    disk_hash: Option<String>,
}

/// The one in-memory copy of a collection, shared by every handle and by
/// `import` for the same (directory, collection) in this process.
struct Shared {
    dir: PathBuf,
    collection: String,
    /// `None` when the file could not be trusted when it was loaded; every
    /// call then answers `Unavailable` instead of pretending the store is empty.
    state: Mutex<Option<State>>,
}

pub struct VectorStore {
    shared: Arc<Shared>,
}

type RegistryKey = (PathBuf, String);

fn registry() -> &'static Mutex<HashMap<RegistryKey, Weak<Shared>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<RegistryKey, Weak<Shared>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// An absolute path with the nearest existing ancestor canonicalized, so the
/// same directory gets the same key before and after it is created.
fn canonical_key(dir: &Path) -> PathBuf {
    let absolute = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut tail = Vec::new();
    let mut current = absolute.as_path();
    loop {
        if let Ok(base) = fs::canonicalize(current) {
            return tail.iter().rev().fold(base, |path, part| path.join(part));
        }
        match (current.file_name(), current.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_owned());
                current = parent;
            }
            _ => return absolute,
        }
    }
}

fn load_state(dir: &Path, collection: &str) -> Option<State> {
    match file::load(dir, collection) {
        Ok(None) => Some(State {
            embedder: DEFAULT_EMBEDDER.to_string(),
            dimension: None,
            records: Vec::new(),
            disk_hash: None,
        }),
        Ok(Some(loaded)) => Some(State {
            embedder: loaded.embedder,
            dimension: Some(loaded.dimension),
            records: loaded.records,
            disk_hash: Some(loaded.hash),
        }),
        Err(_) => None,
    }
}

/// The live shared state for (dir, collection), loaded from disk only when no
/// handle holds it.
fn shared_for(dir: &Path, collection: &str) -> Result<Arc<Shared>, VectorError> {
    check_collection(collection)?;
    let key = (canonical_key(dir), collection.to_string());
    let mut map = registry().lock().map_err(|_| VectorError::Unavailable)?;
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return Ok(existing);
    }
    let shared = Arc::new(Shared {
        dir: dir.to_path_buf(),
        collection: collection.to_string(),
        state: Mutex::new(load_state(dir, collection)),
    });
    map.retain(|_, weak| weak.strong_count() > 0);
    map.insert(key, Arc::downgrade(&shared));
    Ok(shared)
}

impl Shared {
    /// Refuses a write when another process changed the file since this state
    /// read or wrote it. The check and the write are not atomic across
    /// processes; it catches stale state, not a simultaneous write.
    fn write(
        &self,
        expected_hash: &Option<String>,
        embedder: &str,
        dimension: usize,
        records: &[NewRecord],
    ) -> Result<String, VectorError> {
        if &file::current_hash(&self.dir, &self.collection) != expected_hash {
            return Err(VectorError::Unavailable);
        }
        file::write(&self.dir, &self.collection, embedder, dimension, records)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<State>>, VectorError> {
        self.state.lock().map_err(|_| VectorError::Unavailable)
    }
}

fn check_collection(collection: &str) -> Result<(), VectorError> {
    let valid = !collection.is_empty()
        && collection.len() <= MAX_COLLECTION_NAME
        && collection
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(VectorError::Unavailable)
    }
}

fn empty_embedding() -> VectorError {
    VectorError::InvalidMetadata("embedding must not be empty")
}

fn validate_metadata(metadata: &Map<String, Value>) -> Result<(), VectorError> {
    for value in metadata.values() {
        if !matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_)) {
            return Err(VectorError::InvalidMetadata(
                "metadata values must be string, number or bool",
            ));
        }
    }
    Ok(())
}

/// Checks a batch on its own: a positive dimension, embedding length, finite
/// values, metadata and unique ids. Nothing is stored here.
fn validate_new_records(records: &[NewRecord], dimension: usize) -> Result<(), VectorError> {
    if dimension == 0 {
        return Err(VectorError::InvalidMetadata("dimension must be positive"));
    }
    let mut seen = HashSet::with_capacity(records.len());
    for record in records {
        if record.embedding.len() != dimension {
            return Err(VectorError::DimensionMismatch {
                expected: dimension,
                got: record.embedding.len(),
            });
        }
        if record.embedding.iter().any(|value| !value.is_finite()) {
            return Err(VectorError::InvalidMetadata(
                "embedding values must be finite",
            ));
        }
        validate_metadata(&record.metadata)?;
        if !seen.insert(record.id.as_str()) {
            return Err(VectorError::Conflict);
        }
    }
    Ok(())
}

fn squared_l2(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let d = x - y;
            d * d
        })
        .sum()
}

fn owned_by(record: &NewRecord, user_id: &str) -> bool {
    matches!(record.metadata.get(OWNER_KEY), Some(Value::String(owner)) if owner == user_id)
}

impl VectorStore {
    /// Opens `<dir>/<collection>.json`. A missing file is an empty store with
    /// no dimension yet. A file that fails its hash or parse makes every later
    /// call return `Unavailable`.
    pub fn open(dir: &Path, collection: &str) -> Result<VectorStore, VectorError> {
        Ok(VectorStore {
            shared: shared_for(dir, collection)?,
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<State>>, VectorError> {
        self.shared.lock()
    }

    /// Adds the whole batch or none of it. The first add to an empty store
    /// sets its dimension.
    pub fn add(&self, records: Vec<NewRecord>) -> Result<(), VectorError> {
        let mut guard = self.lock()?;
        let state = guard.as_mut().ok_or(VectorError::Unavailable)?;
        let Some(first) = records.first() else {
            return Ok(());
        };
        let dimension = state.dimension.unwrap_or(first.embedding.len());
        if dimension == 0 {
            return Err(empty_embedding());
        }
        validate_new_records(&records, dimension)?;
        let existing: HashSet<&str> = state.records.iter().map(|r| r.id.as_str()).collect();
        if records.iter().any(|r| existing.contains(r.id.as_str())) {
            return Err(VectorError::Conflict);
        }
        let previous_len = state.records.len();
        let previous_dimension = state.dimension;
        state.records.extend(records);
        state.dimension = Some(dimension);
        let written =
            self.shared
                .write(&state.disk_hash, &state.embedder, dimension, &state.records);
        match written {
            Ok(hash) => {
                state.disk_hash = Some(hash);
                Ok(())
            }
            Err(error) => {
                state.records.truncate(previous_len);
                state.dimension = previous_dimension;
                Err(error)
            }
        }
    }
    /// Documents of `user_id`'s records, nearest first; equal distances keep
    /// insertion order.
    pub fn query(
        &self,
        embedding: &[f32],
        user_id: &str,
        k: usize,
    ) -> Result<Vec<String>, VectorError> {
        self.nearest(embedding, user_id, k, |record| record.document.clone())
    }

    /// The ids of the records `query` would return, in the same order. Two
    /// chunks with the same text are told apart only by id.
    pub fn query_ids(
        &self,
        embedding: &[f32],
        user_id: &str,
        k: usize,
    ) -> Result<Vec<String>, VectorError> {
        self.nearest(embedding, user_id, k, |record| record.id.clone())
    }

    fn nearest(
        &self,
        embedding: &[f32],
        user_id: &str,
        k: usize,
        project: fn(&NewRecord) -> String,
    ) -> Result<Vec<String>, VectorError> {
        let guard = self.lock()?;
        let state = guard.as_ref().ok_or(VectorError::Unavailable)?;
        if embedding.is_empty() {
            return Err(empty_embedding());
        }
        let Some(dimension) = state.dimension else {
            return Ok(Vec::new());
        };
        if embedding.len() != dimension {
            return Err(VectorError::DimensionMismatch {
                expected: dimension,
                got: embedding.len(),
            });
        }
        let mut scored: Vec<(f32, usize)> = state
            .records
            .iter()
            .enumerate()
            .filter(|(_, record)| owned_by(record, user_id))
            .map(|(index, record)| (squared_l2(&record.embedding, embedding), index))
            .collect();
        scored.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(scored
            .into_iter()
            .take(k)
            .map(|(_, index)| project(&state.records[index]))
            .collect())
    }

    pub fn count(&self, user_id: &str) -> Result<usize, VectorError> {
        let guard = self.lock()?;
        let state = guard.as_ref().ok_or(VectorError::Unavailable)?;
        Ok(state
            .records
            .iter()
            .filter(|record| owned_by(record, user_id))
            .count())
    }
}

/// Writes `file` as the collection `collection` in `dir` and returns the
/// record count. Refuses a store that already holds records (`Conflict`) and
/// one whose file cannot be trusted (`Unavailable`). Goes through the same
/// shared state as `VectorStore::open`, so an open handle sees the import.
/// `file.collection` is informational: the file is named by the `collection`
/// argument.
pub fn import(dir: &Path, collection: &str, file: ImportFile) -> Result<usize, VectorError> {
    check_collection(collection)?;
    validate_new_records(&file.records, file.dimension)?;
    let shared = shared_for(dir, collection)?;
    let mut guard = shared.lock()?;
    let state = guard.as_mut().ok_or(VectorError::Unavailable)?;
    if !state.records.is_empty() {
        return Err(VectorError::Conflict);
    }
    let hash = shared.write(
        &state.disk_hash,
        &file.embedder,
        file.dimension,
        &file.records,
    )?;
    let count = file.records.len();
    state.embedder = file.embedder;
    state.dimension = Some(file.dimension);
    state.records = file.records;
    state.disk_hash = Some(hash);
    Ok(count)
}

/// What [`import_or_verify`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportOutcome {
    /// The store was empty and now holds this many records.
    Imported(usize),
    /// The store already held exactly these records; nothing was written.
    Identical(usize),
}

/// Checks an export on its own: it must name `collection`, and its records
/// must fit its dimension with unique ids and flat metadata.
pub fn validate_import(file: &ImportFile, collection: &str) -> Result<(), VectorError> {
    check_collection(collection)?;
    if file.collection != collection {
        return Err(VectorError::InvalidMetadata("collection does not match"));
    }
    validate_new_records(&file.records, file.dimension)
}

/// The import the migration runs: [`validate_import`], then [`import`] into
/// an empty store. A store that already holds the same embedder, dimension
/// and records (in order) is `Identical` and left untouched; any other
/// non-empty store is `Conflict`, and an untrusted one `Unavailable`. Only
/// the empty-store case writes.
pub fn import_or_verify(
    dir: &Path,
    collection: &str,
    file: ImportFile,
) -> Result<ImportOutcome, VectorError> {
    validate_import(&file, collection)?;
    {
        let shared = shared_for(dir, collection)?;
        let guard = shared.lock()?;
        let state = guard.as_ref().ok_or(VectorError::Unavailable)?;
        if !state.records.is_empty() {
            let same = state.embedder == file.embedder
                && state.dimension == Some(file.dimension)
                && state.records == file.records;
            return if same {
                Ok(ImportOutcome::Identical(state.records.len()))
            } else {
                Err(VectorError::Conflict)
            };
        }
    }
    import(dir, collection, file).map(ImportOutcome::Imported)
}
#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    pub(crate) struct TestDir(PathBuf);

    impl TestDir {
        pub(crate) fn new(name: &str) -> TestDir {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "nexus-vectors-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            TestDir(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn rec(id: &str, document: &str, user: &str, embedding: Vec<f32>) -> NewRecord {
        let mut metadata = Map::new();
        metadata.insert(OWNER_KEY.to_string(), json!(user));
        NewRecord {
            id: id.to_string(),
            document: document.to_string(),
            metadata,
            embedding,
        }
    }

    fn open(dir: &TestDir) -> VectorStore {
        VectorStore::open(dir.path(), "notes").expect("open")
    }

    #[test]
    fn store_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<VectorStore>();
    }

    #[test]
    fn empty_embedding_is_rejected_and_leaves_the_dimension_unset() {
        let dir = TestDir::new("empty-embedding");
        let store = open(&dir);
        let refused = VectorError::InvalidMetadata("embedding must not be empty");
        assert_eq!(
            store.add(vec![rec("a", "a", "u1", Vec::new())]),
            Err(refused.clone())
        );
        assert_eq!(
            store.add(vec![
                rec("b", "b", "u1", vec![1.0, 0.0]),
                rec("c", "c", "u1", Vec::new()),
            ]),
            Err(VectorError::DimensionMismatch {
                expected: 2,
                got: 0
            })
        );
        assert_eq!(store.count("u1"), Ok(0));
        assert!(!dir.path().join("notes.json").exists());
        store
            .add(vec![rec("d", "d", "u1", vec![1.0, 0.0, 0.0])])
            .expect("a real add after the refusals sets the dimension");
        assert_eq!(store.count("u1"), Ok(1));
        assert_eq!(
            store.query(&[0.0, 0.0], "u1", 1),
            Err(VectorError::DimensionMismatch {
                expected: 3,
                got: 2
            })
        );
    }

    #[test]
    fn empty_query_embedding_is_rejected() {
        let dir = TestDir::new("empty-query");
        let store = open(&dir);
        let refused = Err(VectorError::InvalidMetadata("embedding must not be empty"));
        assert_eq!(store.query(&[], "u1", 1), refused);
        assert_eq!(store.query_ids(&[], "u1", 1), refused);
        store
            .add(vec![rec("a", "a", "u1", vec![1.0, 0.0])])
            .expect("add");
        assert_eq!(store.query(&[], "u1", 1), refused);
    }

    #[test]
    fn query_orders_by_squared_l2_f32() {
        let dir = TestDir::new("order");
        let store = open(&dir);
        store
            .add(vec![
                rec("far", "far", "u1", vec![3.0, 0.0]),
                rec("near", "near", "u1", vec![0.5, 0.0]),
                rec("mid", "mid", "u1", vec![1.0, 1.0]),
            ])
            .expect("add");
        assert_eq!(
            store.query(&[0.0, 0.0], "u1", 3),
            Ok(vec![
                "near".to_string(),
                "mid".to_string(),
                "far".to_string()
            ])
        );
        assert_eq!(
            store.query(&[3.0, 0.0], "u1", 1),
            Ok(vec!["far".to_string()])
        );
    }

    #[test]
    fn squared_distance_is_summed_in_f32() {
        let a = [0.1_f32, 0.2, 0.3];
        let b = [0.4_f32, 0.1, 0.9];
        let expected = (0.1_f32 - 0.4) * (0.1_f32 - 0.4)
            + (0.2_f32 - 0.1) * (0.2_f32 - 0.1)
            + (0.3_f32 - 0.9) * (0.3_f32 - 0.9);
        assert_eq!(squared_l2(&a, &b).to_bits(), expected.to_bits());
    }

    #[test]
    fn ties_keep_insertion_order() {
        let dir = TestDir::new("ties");
        let store = open(&dir);
        store
            .add(vec![
                rec("a", "first", "u1", vec![1.0, 1.0]),
                rec("b", "second", "u1", vec![1.0, 1.0]),
                rec("c", "third", "u1", vec![1.0, 1.0]),
                rec("d", "closer", "u1", vec![0.0, 0.0]),
            ])
            .expect("add");
        assert_eq!(
            store.query(&[0.0, 0.0], "u1", 4),
            Ok(vec![
                "closer".to_string(),
                "first".to_string(),
                "second".to_string(),
                "third".to_string()
            ])
        );
    }

    #[test]
    fn query_filters_by_user_id() {
        let dir = TestDir::new("filter");
        let store = open(&dir);
        let mut no_owner = rec("n", "nobody", "x", vec![0.0, 0.0]);
        no_owner.metadata.clear();
        let mut numeric_owner = rec("m", "numeric", "x", vec![0.0, 0.0]);
        numeric_owner
            .metadata
            .insert(OWNER_KEY.to_string(), json!(7));
        store
            .add(vec![
                rec("a", "mine", "u1", vec![5.0, 5.0]),
                rec("b", "theirs", "u2", vec![0.0, 0.0]),
                no_owner,
                numeric_owner,
            ])
            .expect("add");
        assert_eq!(
            store.query(&[0.0, 0.0], "u1", 10),
            Ok(vec!["mine".to_string()])
        );
        assert_eq!(
            store.query(&[0.0, 0.0], "u2", 10),
            Ok(vec!["theirs".to_string()])
        );
        assert_eq!(store.query(&[0.0, 0.0], "u3", 10), Ok(Vec::new()));
        assert_eq!(store.query(&[0.0, 0.0], "7", 10), Ok(Vec::new()));
    }

    #[test]
    fn k_larger_than_matches_returns_all() {
        let dir = TestDir::new("k");
        let store = open(&dir);
        store
            .add(vec![
                rec("a", "a", "u1", vec![1.0]),
                rec("b", "b", "u1", vec![2.0]),
            ])
            .expect("add");
        assert_eq!(store.query(&[0.0], "u1", 100).map(|v| v.len()), Ok(2));
        assert_eq!(store.query(&[0.0], "u1", 0), Ok(Vec::new()));
    }

    #[test]
    fn count_by_user() {
        let dir = TestDir::new("count");
        let store = open(&dir);
        assert_eq!(store.count("u1"), Ok(0));
        store
            .add(vec![
                rec("a", "a", "u1", vec![1.0]),
                rec("b", "b", "u1", vec![2.0]),
                rec("c", "c", "u2", vec![3.0]),
            ])
            .expect("add");
        assert_eq!(store.count("u1"), Ok(2));
        assert_eq!(store.count("u2"), Ok(1));
        assert_eq!(store.count("u3"), Ok(0));
    }

    #[test]
    fn empty_store_queries_empty_and_first_add_sets_dimension() {
        let dir = TestDir::new("empty");
        let store = open(&dir);
        assert_eq!(store.query(&[1.0, 2.0, 3.0], "u1", 5), Ok(Vec::new()));
        store
            .add(vec![rec("a", "a", "u1", vec![1.0, 2.0])])
            .expect("add");
        assert_eq!(
            store.query(&[1.0, 2.0, 3.0], "u1", 5),
            Err(VectorError::DimensionMismatch {
                expected: 2,
                got: 3
            })
        );
        assert_eq!(store.add(Vec::new()), Ok(()));
    }

    #[test]
    fn mismatched_dimension_refuses_whole_batch() {
        let dir = TestDir::new("mismatch");
        let store = open(&dir);
        let first = store.add(vec![
            rec("a", "a", "u1", vec![1.0, 2.0]),
            rec("b", "b", "u1", vec![1.0, 2.0, 3.0]),
        ]);
        assert_eq!(
            first,
            Err(VectorError::DimensionMismatch {
                expected: 2,
                got: 3
            })
        );
        assert_eq!(store.count("u1"), Ok(0));
        assert!(!dir.path().join("notes.json").exists());

        store
            .add(vec![rec("a", "a", "u1", vec![1.0, 2.0])])
            .expect("add");
        let later = store.add(vec![
            rec("c", "c", "u1", vec![1.0, 2.0]),
            rec("d", "d", "u1", vec![1.0]),
        ]);
        assert_eq!(
            later,
            Err(VectorError::DimensionMismatch {
                expected: 2,
                got: 1
            })
        );
        assert_eq!(store.count("u1"), Ok(1));
        assert_eq!(open(&dir).count("u1"), Ok(1));
    }

    #[test]
    fn nested_metadata_is_invalid() {
        let dir = TestDir::new("metadata");
        let store = open(&dir);
        for bad in [json!({"a": 1}), json!([1, 2]), Value::Null] {
            let mut record = rec("a", "a", "u1", vec![1.0]);
            record.metadata.insert("extra".to_string(), bad);
            assert!(matches!(
                store.add(vec![record]),
                Err(VectorError::InvalidMetadata(_))
            ));
        }
        assert_eq!(store.count("u1"), Ok(0));
        let mut fine = rec("a", "a", "u1", vec![1.0]);
        fine.metadata.insert("n".to_string(), json!(1.5));
        fine.metadata.insert("b".to_string(), json!(true));
        assert_eq!(store.add(vec![fine]), Ok(()));
    }

    #[test]
    fn non_finite_embedding_is_refused() {
        let dir = TestDir::new("nan");
        let store = open(&dir);
        let result = store.add(vec![rec("a", "a", "u1", vec![f32::NAN])]);
        assert!(matches!(result, Err(VectorError::InvalidMetadata(_))));
        assert_eq!(store.count("u1"), Ok(0));
    }

    #[test]
    fn duplicate_ids_conflict_and_store_nothing() {
        let dir = TestDir::new("dupes");
        let store = open(&dir);
        store
            .add(vec![rec("a", "a", "u1", vec![1.0])])
            .expect("add");
        assert_eq!(
            store.add(vec![
                rec("b", "b", "u1", vec![1.0]),
                rec("a", "again", "u1", vec![1.0])
            ]),
            Err(VectorError::Conflict)
        );
        assert_eq!(
            store.add(vec![
                rec("c", "c", "u1", vec![1.0]),
                rec("c", "c2", "u1", vec![1.0])
            ]),
            Err(VectorError::Conflict)
        );
        assert_eq!(store.count("u1"), Ok(1));
    }

    #[test]
    fn collection_names_cannot_escape_the_directory() {
        let dir = TestDir::new("names");
        for name in ["", "..", "a/b", "a\\b", "x.y", "con:"] {
            assert!(matches!(
                VectorStore::open(dir.path(), name),
                Err(VectorError::Unavailable)
            ));
        }
        assert!(VectorStore::open(dir.path(), "user_notes-1").is_ok());
    }

    #[test]
    fn concurrent_adds_lose_nothing() {
        let dir = TestDir::new("concurrent");
        let store = Arc::new(open(&dir));
        let handles: Vec<_> = (0..2)
            .map(|thread| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    for i in 0..50 {
                        let id = format!("t{thread}-{i}");
                        store
                            .add(vec![rec(&id, &id, "u1", vec![thread as f32, i as f32])])
                            .expect("add");
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("thread");
        }
        assert_eq!(store.count("u1"), Ok(100));
        drop(store);
        assert_eq!(open(&dir).count("u1"), Ok(100));
    }

    #[test]
    fn reopen_round_trips_f32_exactly() {
        let dir = TestDir::new("roundtrip");
        let values = vec![
            0.1_f32,
            -0.0,
            0.0,
            1.0e-45,
            f32::MIN_POSITIVE,
            f32::MAX,
            f32::MIN,
            16_777_217.0,
            std::f32::consts::PI,
            1.0 / 3.0,
            f32::from_bits(0x3f80_0001),
            f32::from_bits(0x7f7f_fffe),
            f32::from_bits(0x0080_0001),
        ];
        {
            let store = open(&dir);
            store
                .add(vec![rec("a", "a", "u1", values.clone())])
                .expect("add");
        }
        let store = open(&dir);
        let guard = store.lock().expect("lock");
        let stored = &guard.as_ref().expect("state").records[0].embedding;
        let got: Vec<u32> = stored.iter().map(|v| v.to_bits()).collect();
        let want: Vec<u32> = values.iter().map(|v| v.to_bits()).collect();
        assert_eq!(got, want);
    }

    fn import_file(records: Vec<NewRecord>) -> ImportFile {
        ImportFile {
            collection: "chroma_name".to_string(),
            embedder: "bge-m3".to_string(),
            dimension: 2,
            records,
        }
    }

    #[test]
    fn import_writes_records_and_reopens() {
        let dir = TestDir::new("import");
        let count = import(
            dir.path(),
            "notes",
            import_file(vec![
                rec("a", "a", "u1", vec![1.0, 2.0]),
                rec("b", "b", "u2", vec![3.0, 4.0]),
            ]),
        );
        assert_eq!(count, Ok(2));
        let store = open(&dir);
        assert_eq!(store.count("u1"), Ok(1));
        assert_eq!(store.query(&[3.0, 4.0], "u2", 1), Ok(vec!["b".to_string()]));
        let guard = store.lock().expect("lock");
        assert_eq!(guard.as_ref().expect("state").embedder, "bge-m3");
    }

    #[test]
    fn import_refuses_non_empty_store() {
        let dir = TestDir::new("import-conflict");
        let store = open(&dir);
        store
            .add(vec![rec("a", "a", "u1", vec![1.0, 2.0])])
            .expect("add");
        let result = import(
            dir.path(),
            "notes",
            import_file(vec![rec("z", "z", "u1", vec![9.0, 9.0])]),
        );
        assert_eq!(result, Err(VectorError::Conflict));
        assert_eq!(open(&dir).count("u1"), Ok(1));
    }

    #[test]
    fn import_into_empty_store_file_is_allowed() {
        let dir = TestDir::new("import-empty");
        assert_eq!(import(dir.path(), "notes", import_file(Vec::new())), Ok(0));
        let result = import(
            dir.path(),
            "notes",
            import_file(vec![rec("a", "a", "u1", vec![1.0, 2.0])]),
        );
        assert_eq!(result, Ok(1));
    }

    #[test]
    fn import_validates_dimension_and_metadata() {
        let dir = TestDir::new("import-invalid");
        let wrong = import(
            dir.path(),
            "notes",
            import_file(vec![rec("a", "a", "u1", vec![1.0])]),
        );
        assert_eq!(
            wrong,
            Err(VectorError::DimensionMismatch {
                expected: 2,
                got: 1
            })
        );
        let mut nested = rec("a", "a", "u1", vec![1.0, 2.0]);
        nested.metadata.insert("x".to_string(), json!({"y": 1}));
        let invalid = import(dir.path(), "notes", import_file(vec![nested]));
        assert!(matches!(invalid, Err(VectorError::InvalidMetadata(_))));
        assert!(!dir.path().join("notes.json").exists());
    }

    #[test]
    fn import_refuses_a_dimension_of_zero() {
        let dir = TestDir::new("import-zero");
        for records in [Vec::new(), vec![rec("a", "a", "u1", Vec::new())]] {
            let mut file = import_file(records);
            file.dimension = 0;
            assert_eq!(
                import(dir.path(), "notes", file),
                Err(VectorError::InvalidMetadata("dimension must be positive"))
            );
        }
        assert!(!dir.path().join("notes.json").exists());
    }

    #[test]
    fn import_into_corrupt_store_is_unavailable() {
        let dir = TestDir::new("import-corrupt");
        fs::create_dir_all(dir.path()).expect("dir");
        fs::write(dir.path().join("notes.json"), b"not json").expect("write");
        let result = import(dir.path(), "notes", import_file(Vec::new()));
        assert_eq!(result, Err(VectorError::Unavailable));
    }

    #[test]
    fn two_handles_share_state() {
        let dir = TestDir::new("shared");
        let first = open(&dir);
        let second = open(&dir);
        assert!(Arc::ptr_eq(&first.shared, &second.shared));
        first
            .add(vec![rec("a", "a", "u1", vec![1.0, 0.0])])
            .expect("add first");
        second
            .add(vec![rec("b", "b", "u1", vec![2.0, 0.0])])
            .expect("add second");
        assert_eq!(first.count("u1"), Ok(2));
        assert_eq!(second.count("u1"), Ok(2));
        drop((first, second));
        assert_eq!(open(&dir).count("u1"), Ok(2));
    }

    #[test]
    fn import_while_open_is_seen_or_refused() {
        let dir = TestDir::new("import-open");
        let store = open(&dir);
        let imported = import(
            dir.path(),
            "notes",
            import_file(vec![rec("a", "a", "u1", vec![1.0, 2.0])]),
        );
        assert_eq!(imported, Ok(1));
        assert_eq!(store.count("u1"), Ok(1));
        store
            .add(vec![rec("b", "b", "u1", vec![3.0, 4.0])])
            .expect("add after import");
        assert_eq!(store.count("u1"), Ok(2));
        let again = import(
            dir.path(),
            "notes",
            import_file(vec![rec("z", "z", "u1", vec![9.0, 9.0])]),
        );
        assert_eq!(again, Err(VectorError::Conflict));
        drop(store);
        assert_eq!(open(&dir).count("u1"), Ok(2));
    }

    #[test]
    fn query_ids_ranks_like_query_and_filters_by_owner() {
        let dir = TestDir::new("query-ids");
        let store = open(&dir);
        store
            .add(vec![
                rec("a#0", "same", "u1", vec![1.0, 1.0]),
                rec("a#1", "same", "u1", vec![1.0, 1.0]),
                rec("near", "near", "u1", vec![0.0, 0.0]),
                rec("theirs", "same", "u2", vec![0.0, 0.0]),
            ])
            .expect("add");
        assert_eq!(
            store.query_ids(&[0.0, 0.0], "u1", 3),
            Ok(vec![
                "near".to_string(),
                "a#0".to_string(),
                "a#1".to_string()
            ])
        );
        assert_eq!(
            store.query(&[0.0, 0.0], "u1", 3),
            Ok(vec![
                "near".to_string(),
                "same".to_string(),
                "same".to_string()
            ])
        );
        assert_eq!(
            store.query_ids(&[0.0, 0.0], "u2", 3),
            Ok(vec!["theirs".to_string()])
        );
        assert_eq!(
            store.query_ids(&[0.0], "u1", 3),
            Err(VectorError::DimensionMismatch {
                expected: 2,
                got: 1
            })
        );
    }

    fn cortex_file(records: Vec<NewRecord>) -> ImportFile {
        ImportFile {
            collection: "notes".to_string(),
            embedder: "mistral".to_string(),
            dimension: 2,
            records,
        }
    }

    #[test]
    fn import_or_verify_imports_then_reports_identical_without_writing() {
        let dir = TestDir::new("verify-identical");
        let records = vec![
            rec("a", "a", "u1", vec![1.0, 2.0]),
            rec("b", "b", "u2", vec![3.0, 4.0]),
        ];
        assert_eq!(
            import_or_verify(dir.path(), "notes", cortex_file(records.clone())),
            Ok(ImportOutcome::Imported(2))
        );
        let path = dir.path().join("notes.json");
        let before = fs::read(&path).expect("store file");
        let modified = fs::metadata(&path).and_then(|m| m.modified()).ok();
        assert_eq!(
            import_or_verify(dir.path(), "notes", cortex_file(records)),
            Ok(ImportOutcome::Identical(2))
        );
        assert_eq!(fs::read(&path).expect("store file"), before);
        assert_eq!(
            fs::metadata(&path).and_then(|m| m.modified()).ok(),
            modified
        );
    }

    #[test]
    fn import_or_verify_refuses_a_different_store_and_a_wrong_collection() {
        let dir = TestDir::new("verify-conflict");
        let original = vec![rec("a", "a", "u1", vec![1.0, 2.0])];
        import_or_verify(dir.path(), "notes", cortex_file(original.clone())).expect("import");
        let before = fs::read(dir.path().join("notes.json")).expect("store file");
        let mut other_embedder = cortex_file(original.clone());
        other_embedder.embedder = "other".to_string();
        for file in [
            cortex_file(vec![rec("a", "changed", "u1", vec![1.0, 2.0])]),
            cortex_file(vec![
                rec("a", "a", "u1", vec![1.0, 2.0]),
                rec("b", "b", "u1", vec![1.0, 2.0]),
            ]),
            other_embedder,
        ] {
            assert_eq!(
                import_or_verify(dir.path(), "notes", file),
                Err(VectorError::Conflict)
            );
        }
        let mut wrong = cortex_file(original);
        wrong.collection = "odysseus_memory".to_string();
        assert_eq!(
            validate_import(&wrong, "notes"),
            Err(VectorError::InvalidMetadata("collection does not match"))
        );
        assert_eq!(
            import_or_verify(dir.path(), "notes", wrong),
            Err(VectorError::InvalidMetadata("collection does not match"))
        );
        assert_eq!(
            fs::read(dir.path().join("notes.json")).expect("store file"),
            before
        );
    }

    #[test]
    fn import_or_verify_leaves_a_corrupt_store_alone() {
        let dir = TestDir::new("verify-corrupt");
        fs::create_dir_all(dir.path()).expect("dir");
        fs::write(dir.path().join("notes.json"), b"not json").expect("write");
        assert_eq!(
            import_or_verify(dir.path(), "notes", cortex_file(Vec::new())),
            Err(VectorError::Unavailable)
        );
        assert_eq!(
            fs::read(dir.path().join("notes.json")).expect("file"),
            b"not json"
        );
    }

    #[test]
    fn errors_have_fixed_text() {
        assert_eq!(
            VectorError::Unavailable.to_string(),
            "vector store unavailable"
        );
        assert_eq!(
            VectorError::DimensionMismatch {
                expected: 2,
                got: 3
            }
            .to_string(),
            "embedding dimension mismatch: expected 2, got 3"
        );
        assert_eq!(VectorError::Conflict.to_string(), "vector store conflict");
    }
}
