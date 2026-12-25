// The collection file: `<collection>.json` plus `<collection>.json.sha256`
// (lowercase hex of the JSON bytes). A write goes to `.tmp` siblings first,
// both are fsynced, then the JSON is renamed and the hash is renamed. A crash
// between the two renames leaves a new JSON, an old hash, and a hash `.tmp`
// that matches the JSON; `load` finishes that rename (roll forward).

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{NewRecord, VectorError, validate_new_records};

const VERSION: u64 = 1;
const DISTANCE: &str = "l2";

#[derive(Serialize)]
struct FileOut<'a> {
    version: u64,
    collection: &'a str,
    embedder: &'a str,
    dimension: usize,
    distance: &'a str,
    records: &'a [NewRecord],
}

#[derive(Deserialize)]
struct FileIn {
    version: u64,
    collection: String,
    embedder: String,
    dimension: usize,
    distance: String,
    records: Vec<NewRecord>,
}

pub(super) struct Loaded {
    pub embedder: String,
    pub dimension: usize,
    pub records: Vec<NewRecord>,
    /// Digest of the JSON bytes that were read.
    pub hash: String,
}

struct Paths {
    json: PathBuf,
    hash: PathBuf,
    json_tmp: PathBuf,
    hash_tmp: PathBuf,
}

fn paths(dir: &Path, collection: &str) -> Paths {
    Paths {
        json: dir.join(format!("{collection}.json")),
        hash: dir.join(format!("{collection}.json.sha256")),
        json_tmp: dir.join(format!("{collection}.json.tmp")),
        hash_tmp: dir.join(format!("{collection}.json.sha256.tmp")),
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_hash(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_ascii_lowercase())
}

/// Like `Path::exists`, but a failed stat is `Unavailable`, not "absent".
fn present(path: &Path) -> Result<bool, VectorError> {
    path.try_exists().map_err(|_| VectorError::Unavailable)
}

/// The JSON is missing. That is "no file yet" only when nothing committed
/// remains: no hash file, and no hash `.tmp` unless it belongs to a
/// `json.tmp` that was never renamed (a first write cut short before its
/// commit point, which the caller never saw succeed). Both temp files must be
/// readable and agree. Anything else means a collection that was deleted or
/// lost, or cannot be told apart from one, so it is `Unavailable` and nothing
/// is removed.
fn load_missing(paths: &Paths) -> Result<Option<Loaded>, VectorError> {
    if present(&paths.hash)? {
        return Err(VectorError::Unavailable);
    }
    if present(&paths.hash_tmp)? {
        let pending = fs::read(&paths.json_tmp)
            .ok()
            .map(|bytes| hex_digest(&bytes));
        match (read_hash(&paths.hash_tmp), pending) {
            (Some(hash), Some(digest)) if hash == digest => {}
            _ => return Err(VectorError::Unavailable),
        }
        let _ = fs::remove_file(&paths.hash_tmp);
    }
    let _ = fs::remove_file(&paths.json_tmp);
    Ok(None)
}

/// Reads the collection. `Ok(None)` means there is no file yet. Any file that
/// is present but unreadable, unhashed, mismatched or malformed is
/// `Unavailable`, never an empty store.
pub(super) fn load(dir: &Path, collection: &str) -> Result<Option<Loaded>, VectorError> {
    let paths = paths(dir, collection);
    let bytes = match fs::read(&paths.json) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return load_missing(&paths),
        Err(_) => return Err(VectorError::Unavailable),
    };
    let digest = hex_digest(&bytes);
    if read_hash(&paths.hash).as_deref() != Some(digest.as_str()) {
        if read_hash(&paths.hash_tmp).as_deref() != Some(digest.as_str()) {
            return Err(VectorError::Unavailable);
        }
        fs::rename(&paths.hash_tmp, &paths.hash).map_err(|_| VectorError::Unavailable)?;
    }
    let parsed: FileIn = serde_json::from_slice(&bytes).map_err(|_| VectorError::Unavailable)?;
    if parsed.version != VERSION
        || parsed.distance != DISTANCE
        || parsed.collection != collection
        || validate_new_records(&parsed.records, parsed.dimension).is_err()
    {
        return Err(VectorError::Unavailable);
    }
    let _ = fs::remove_file(&paths.json_tmp);
    let _ = fs::remove_file(&paths.hash_tmp);
    Ok(Some(Loaded {
        embedder: parsed.embedder,
        dimension: parsed.dimension,
        records: parsed.records,
        hash: digest,
    }))
}

/// The hash file's current content, or None when there is none. Used to
/// notice that another process changed the collection since this one read it.
pub(super) fn current_hash(dir: &Path, collection: &str) -> Option<String> {
    read_hash(&paths(dir, collection).hash)
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Replaces the collection file as described at the top of this file and
/// returns the digest of the JSON it wrote.
pub(super) fn write(
    dir: &Path,
    collection: &str,
    embedder: &str,
    dimension: usize,
    records: &[NewRecord],
) -> Result<String, VectorError> {
    let paths = paths(dir, collection);
    let body = serde_json::to_vec(&FileOut {
        version: VERSION,
        collection,
        embedder,
        dimension,
        distance: DISTANCE,
        records,
    })
    .map_err(|_| VectorError::Unavailable)?;
    let hash = hex_digest(&body);
    let result = (|| {
        fs::create_dir_all(dir)?;
        write_synced(&paths.json_tmp, &body)?;
        write_synced(&paths.hash_tmp, hash.as_bytes())?;
        fs::rename(&paths.json_tmp, &paths.json)?;
        fs::rename(&paths.hash_tmp, &paths.hash)
    })();
    result.map_err(|_| VectorError::Unavailable)?;
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{TestDir, rec};
    use super::super::{VectorError, VectorStore};
    use super::*;

    fn store_with(dir: &TestDir, count: usize) -> VectorStore {
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        let records = (0..count)
            .map(|i| {
                rec(
                    &format!("id{i}"),
                    &format!("doc{i}"),
                    "u1",
                    vec![i as f32, 0.0],
                )
            })
            .collect();
        store.add(records).expect("add");
        store
    }

    #[test]
    fn interrupted_write_keeps_previous_file() {
        let dir = TestDir::new("interrupted");
        drop(store_with(&dir, 2));
        let paths = paths(dir.path(), "notes");
        fs::write(&paths.json_tmp, b"{ half written").expect("stray");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Ok(2));
        assert!(!paths.json_tmp.exists());
    }

    #[test]
    fn stray_tmp_without_a_file_is_removed() {
        let dir = TestDir::new("stray-first");
        fs::create_dir_all(dir.path()).expect("dir");
        let paths = paths(dir.path(), "notes");
        fs::write(&paths.json_tmp, b"junk").expect("stray");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Ok(0));
        assert!(!paths.json_tmp.exists());
    }

    #[test]
    fn corrupt_file_is_unavailable_not_empty() {
        let dir = TestDir::new("corrupt");
        drop(store_with(&dir, 2));
        let paths = paths(dir.path(), "notes");
        let mut bytes = fs::read(&paths.json).expect("read");
        bytes[20] ^= 1;
        fs::write(&paths.json, &bytes).expect("flip");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(
            store.query(&[0.0, 0.0], "u1", 5),
            Err(VectorError::Unavailable)
        );
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
        let added = store.add(vec![rec("x", "x", "u1", vec![0.0, 0.0])]);
        assert_eq!(added, Err(VectorError::Unavailable));
        assert_eq!(fs::read(&paths.json).expect("read"), bytes);
    }

    #[test]
    fn missing_hash_file_is_unavailable() {
        let dir = TestDir::new("no-hash");
        drop(store_with(&dir, 1));
        let paths = paths(dir.path(), "notes");
        fs::remove_file(&paths.hash).expect("remove");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
    }

    #[test]
    fn missing_json_beside_a_hash_is_unavailable() {
        let dir = TestDir::new("json-gone");
        drop(store_with(&dir, 2));
        let paths = paths(dir.path(), "notes");
        fs::remove_file(&paths.json).expect("remove json");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
        assert_eq!(
            store.query(&[0.0, 0.0], "u1", 5),
            Err(VectorError::Unavailable)
        );
        let added = store.add(vec![rec("x", "x", "u1", vec![0.0, 0.0])]);
        assert_eq!(added, Err(VectorError::Unavailable));
        assert!(!paths.json.exists());
    }

    #[test]
    fn missing_json_beside_a_hash_tmp_is_unavailable() {
        let dir = TestDir::new("json-gone-tmp");
        drop(store_with(&dir, 1));
        let paths = paths(dir.path(), "notes");
        fs::rename(&paths.hash, &paths.hash_tmp).expect("move hash");
        fs::remove_file(&paths.json).expect("remove json");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
        assert!(paths.hash_tmp.exists());
    }

    #[test]
    fn interrupted_first_write_before_the_json_rename_is_empty() {
        let dir = TestDir::new("first-write-cut");
        fs::create_dir_all(dir.path()).expect("dir");
        let paths = paths(dir.path(), "notes");
        let body = br#"{"half":"committed"}"#;
        fs::write(&paths.json_tmp, body).expect("json tmp");
        fs::write(&paths.hash_tmp, hex_digest(body)).expect("hash tmp");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Ok(0));
        assert!(!paths.json_tmp.exists());
        assert!(!paths.hash_tmp.exists());
        store
            .add(vec![rec("a", "a", "u1", vec![1.0, 0.0])])
            .expect("add after the cut");
        assert_eq!(store.count("u1"), Ok(1));
    }

    #[test]
    fn stray_hash_tmp_that_matches_no_json_tmp_is_unavailable() {
        let dir = TestDir::new("stray-hash-tmp");
        fs::create_dir_all(dir.path()).expect("dir");
        let paths = paths(dir.path(), "notes");
        fs::write(&paths.hash_tmp, "00").expect("hash tmp");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
        assert!(paths.hash_tmp.exists());
    }

    #[test]
    fn unreadable_or_invalid_hash_tmp_without_a_json_tmp_is_unavailable() {
        for case in ["not-utf8", "directory"] {
            let dir = TestDir::new(&format!("hash-tmp-{case}"));
            fs::create_dir_all(dir.path()).expect("dir");
            let paths = paths(dir.path(), "notes");
            if case == "directory" {
                fs::create_dir(&paths.hash_tmp).expect("hash tmp dir");
            } else {
                fs::write(&paths.hash_tmp, [0xff, 0xfe]).expect("hash tmp");
            }
            let store = VectorStore::open(dir.path(), "notes").expect("open");
            assert_eq!(store.count("u1"), Err(VectorError::Unavailable), "{case}");
            assert!(paths.hash_tmp.exists(), "{case}");
        }
    }

    #[test]
    fn unreadable_temp_files_are_not_a_matching_pair() {
        let dir = TestDir::new("temps-unreadable");
        fs::create_dir_all(dir.path()).expect("dir");
        let paths = paths(dir.path(), "notes");
        fs::create_dir(&paths.json_tmp).expect("json tmp dir");
        fs::write(&paths.hash_tmp, [0xff, 0xfe]).expect("hash tmp");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
        assert!(paths.hash_tmp.exists());
    }

    #[test]
    fn first_write_cut_inside_the_hash_tmp_is_unavailable() {
        let body = br#"{"half":"committed"}"#;
        let digest = hex_digest(body);
        for (name, partial) in [("empty", ""), ("truncated", &digest[..10])] {
            let dir = TestDir::new(&format!("hash-cut-{name}"));
            fs::create_dir_all(dir.path()).expect("dir");
            let paths = paths(dir.path(), "notes");
            fs::write(&paths.json_tmp, body).expect("json tmp");
            fs::write(&paths.hash_tmp, partial).expect("hash tmp");
            let store = VectorStore::open(dir.path(), "notes").expect("open");
            assert_eq!(store.count("u1"), Err(VectorError::Unavailable), "{name}");
            assert!(paths.json_tmp.exists(), "{name}");
            assert!(paths.hash_tmp.exists(), "{name}");
        }
    }

    #[test]
    fn a_stat_error_on_a_hash_file_is_unavailable() {
        let dir = TestDir::new("stat-error");
        for broken in ["hash", "hash_tmp"] {
            let mut paths = paths(dir.path(), "notes");
            // A NUL byte makes the stat fail with something other than NotFound.
            let bad = dir.path().join("bad\0name");
            if broken == "hash" {
                paths.hash = bad;
            } else {
                paths.hash_tmp = bad;
            }
            assert!(
                matches!(load_missing(&paths), Err(VectorError::Unavailable)),
                "{broken}"
            );
        }
    }

    #[test]
    fn a_stored_dimension_of_zero_is_unavailable() {
        let dir = TestDir::new("zero-dimension");
        fs::create_dir_all(dir.path()).expect("dir");
        let paths = paths(dir.path(), "notes");
        let body = br#"{"version":1,"collection":"notes","embedder":"e","dimension":0,"distance":"l2","records":[]}"#;
        fs::write(&paths.json, body).expect("json");
        fs::write(&paths.hash, hex_digest(body)).expect("hash");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
        assert_eq!(fs::read(&paths.json).expect("json"), body);
    }

    #[test]
    fn malformed_json_with_matching_hash_is_unavailable() {
        let dir = TestDir::new("malformed");
        fs::create_dir_all(dir.path()).expect("dir");
        let paths = paths(dir.path(), "notes");
        let body = br#"{"version":2}"#;
        fs::write(&paths.json, body).expect("json");
        fs::write(&paths.hash, hex_digest(body)).expect("hash");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
    }

    #[test]
    fn interrupted_hash_rename_rolls_forward() {
        let dir = TestDir::new("roll-forward");
        let store = store_with(&dir, 1);
        let paths = paths(dir.path(), "notes");
        let old_hash = fs::read(&paths.hash).expect("old hash");
        store
            .add(vec![rec("more", "more", "u1", vec![9.0, 9.0])])
            .expect("second add");
        drop(store);
        let new_hash = fs::read(&paths.hash).expect("new hash");
        assert_ne!(old_hash, new_hash);
        fs::write(&paths.hash, &old_hash).expect("restore old");
        fs::write(&paths.hash_tmp, &new_hash).expect("tmp");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Ok(2));
        assert_eq!(fs::read(&paths.hash).expect("hash"), new_hash);
        assert!(!paths.hash_tmp.exists());
    }

    #[test]
    fn interrupted_first_write_rolls_forward() {
        let dir = TestDir::new("roll-forward-first");
        drop(store_with(&dir, 1));
        let paths = paths(dir.path(), "notes");
        fs::rename(&paths.hash, &paths.hash_tmp).expect("move hash");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Ok(1));
        assert!(paths.hash.exists());
    }

    #[test]
    fn mismatched_hash_tmp_does_not_roll_forward() {
        let dir = TestDir::new("bad-tmp");
        drop(store_with(&dir, 1));
        let paths = paths(dir.path(), "notes");
        fs::write(&paths.hash, "00").expect("bad hash");
        fs::write(&paths.hash_tmp, "11").expect("bad tmp");
        let store = VectorStore::open(dir.path(), "notes").expect("open");
        assert_eq!(store.count("u1"), Err(VectorError::Unavailable));
    }

    #[test]
    fn external_change_refuses_add() {
        let dir = TestDir::new("external");
        let store = store_with(&dir, 1);
        let other = vec![
            rec("id0", "doc0", "u1", vec![0.0, 0.0]),
            rec("other", "other", "u1", vec![5.0, 5.0]),
        ];
        write(dir.path(), "notes", "unknown", 2, &other).expect("external write");
        let paths = paths(dir.path(), "notes");
        let json = fs::read(&paths.json).expect("json");
        let hash = fs::read(&paths.hash).expect("hash");
        let added = store.add(vec![rec("mine", "mine", "u1", vec![1.0, 1.0])]);
        assert_eq!(added, Err(VectorError::Unavailable));
        assert_eq!(fs::read(&paths.json).expect("json"), json);
        assert_eq!(fs::read(&paths.hash).expect("hash"), hash);
        assert_eq!(store.count("u1"), Ok(1));
    }

    #[test]
    fn file_shape_and_hash_are_as_documented() {
        let dir = TestDir::new("shape");
        drop(store_with(&dir, 1));
        let paths = paths(dir.path(), "notes");
        let bytes = fs::read(&paths.json).expect("read");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["version"], 1);
        assert_eq!(value["collection"], "notes");
        assert_eq!(value["embedder"], "unknown");
        assert_eq!(value["dimension"], 2);
        assert_eq!(value["distance"], "l2");
        assert_eq!(value["records"][0]["id"], "id0");
        assert_eq!(
            fs::read_to_string(&paths.hash).expect("hash"),
            hex_digest(&bytes)
        );
    }
}
