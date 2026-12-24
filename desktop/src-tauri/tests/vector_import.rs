// nexus-vector-import: a Chroma export (cortex_docs.export.json plus
// manifest.json) into the embedded vector store. Every case uses synthetic
// records in temp folders; the real Chroma and the user's store are never
// read.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SECRET_TEXT: &str = "SYNTHETIC-DOCUMENT-TEXT-7f3a";

fn temp_dir(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "nexus-vector-import-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn records() -> Value {
    json!([
        {"id": "doc-1#0", "document": SECRET_TEXT, "metadata": {"userId": "u1", "source": "a.md"}, "embedding": [0.1, 0.2, 0.3]},
        {"id": "doc-1#1", "document": SECRET_TEXT, "metadata": {"userId": "u1"}, "embedding": [0.4, 0.5, 0.6]},
        {"id": "doc-2#0", "document": "other", "metadata": {"userId": "u2"}, "embedding": [0.7, 0.8, 0.9]},
    ])
}

fn export_body(collection: &str, dimension: usize, records: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "collection": collection,
        "embedder": "mistral",
        "dimension": dimension,
        "records": records,
    }))
    .unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Writes an export folder; the manifest describes `body` unless overridden.
fn write_export(name: &str, body: &[u8], manifest: Option<Value>) -> PathBuf {
    let dir = temp_dir(name);
    std::fs::write(dir.join("cortex_docs.export.json"), body).unwrap();
    let count = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["records"].as_array().map(Vec::len))
        .unwrap_or(0);
    let manifest = manifest.unwrap_or_else(|| {
        json!({"count": count, "dimension": 3, "embedder": "mistral", "sha256": sha256_hex(body)})
    });
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    dir
}

fn good_export(name: &str) -> PathBuf {
    write_export(name, &export_body("cortex_docs", 3, records()), None)
}

fn run(export: &Path, vectors: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nexus-vector-import"))
        .arg("--export")
        .arg(export)
        .arg("--vectors-dir")
        .arg(vectors)
        .env_remove("LOCALAPPDATA")
        .output()
        .unwrap()
}

fn assert_quiet(output: &Output) {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    for secret in [SECRET_TEXT, "doc-1#0", "u1", "0.1", "a.md"] {
        assert!(!text.contains(secret), "output leaks {secret:?}: {text}");
    }
}

fn store_bytes(vectors: &Path) -> Option<Vec<u8>> {
    std::fs::read(vectors.join("cortex_docs.json")).ok()
}

#[test]
fn import_fresh_store_exit_0() {
    let export = good_export("fresh");
    let vectors = temp_dir("fresh-vectors").join("Vectors");
    let output = run(&export, &vectors);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "imported 3 records"
    );
    assert_quiet(&output);
    let store = nexus_desktop::core::vectors::VectorStore::open(&vectors, "cortex_docs").unwrap();
    assert_eq!(store.count("u1"), Ok(2));
    assert_eq!(
        store.query_ids(&[0.4, 0.5, 0.6], "u1", 3),
        Ok(vec!["doc-1#1".to_string(), "doc-1#0".to_string()])
    );
}

#[test]
fn import_identical_is_noop() {
    let export = good_export("identical");
    let vectors = temp_dir("identical-vectors");
    assert_eq!(run(&export, &vectors).status.code(), Some(0));
    let before = store_bytes(&vectors).unwrap();
    let output = run(&export, &vectors);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "already imported: 3 records, nothing changed"
    );
    assert_quiet(&output);
    assert_eq!(store_bytes(&vectors).unwrap(), before);
}

#[test]
fn import_conflict_exit_3() {
    let vectors = temp_dir("conflict-vectors");
    assert_eq!(
        run(&good_export("conflict-a"), &vectors).status.code(),
        Some(0)
    );
    let before = store_bytes(&vectors).unwrap();
    let mut changed = records();
    changed[2]["document"] = json!("changed");
    let other = write_export("conflict-b", &export_body("cortex_docs", 3, changed), None);
    let output = run(&other, &vectors);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_quiet(&output);
    assert_eq!(store_bytes(&vectors).unwrap(), before, "nothing changed");
}

#[test]
fn import_into_corrupt_store_exit_3_and_unchanged() {
    let vectors = temp_dir("corrupt-vectors");
    std::fs::write(vectors.join("cortex_docs.json"), b"not json").unwrap();
    let output = run(&good_export("corrupt"), &vectors);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_quiet(&output);
    assert_eq!(store_bytes(&vectors).unwrap(), b"not json");
}

#[test]
fn import_bad_hash_exit_2() {
    let body = export_body("cortex_docs", 3, records());
    let wrong =
        json!({"count": 3, "dimension": 3, "embedder": "mistral", "sha256": sha256_hex(b"other")});
    let upper = json!({"count": 3, "dimension": 3, "embedder": "mistral", "sha256": sha256_hex(&body).to_uppercase()});
    for (name, manifest) in [("bad-hash", wrong), ("upper-hash", upper)] {
        let export = write_export(name, &body, Some(manifest));
        let vectors = temp_dir(&format!("{name}-vectors"));
        let output = run(&export, &vectors);
        assert_eq!(output.status.code(), Some(2), "{name}: {output:?}");
        assert_quiet(&output);
        assert!(store_bytes(&vectors).is_none(), "{name}: nothing written");
    }
}

#[test]
fn invalid_exports_exit_2_without_writing() {
    let body = export_body("cortex_docs", 3, records());
    let hash = sha256_hex(&body);
    let mut short = records();
    short[1]["embedding"] = json!([0.4, 0.5]);
    let mut duplicate = records();
    duplicate[1]["id"] = json!("doc-1#0");
    let wrong_collection = export_body("odysseus_memory", 3, records());
    let cases: Vec<(&str, Vec<u8>, Option<Value>)> = vec![
        (
            "count",
            body.clone(),
            Some(json!({"count": 4, "dimension": 3, "embedder": "mistral", "sha256": hash})),
        ),
        (
            "manifest-dimension",
            body.clone(),
            Some(json!({"count": 3, "dimension": 4, "embedder": "mistral", "sha256": hash})),
        ),
        (
            "embedder",
            body.clone(),
            Some(json!({"count": 3, "dimension": 3, "embedder": "other", "sha256": hash})),
        ),
        (
            "missing-field",
            body.clone(),
            Some(json!({"count": 3, "dimension": 3, "sha256": hash})),
        ),
        (
            "record-dimension",
            export_body("cortex_docs", 3, short),
            None,
        ),
        (
            "duplicate-id",
            export_body("cortex_docs", 3, duplicate),
            None,
        ),
        ("collection", wrong_collection, None),
        ("not-json", b"{ not json".to_vec(), None),
    ];
    for (name, body, manifest) in cases {
        let export = write_export(name, &body, manifest);
        let vectors = temp_dir(&format!("{name}-vectors"));
        let output = run(&export, &vectors);
        assert_eq!(output.status.code(), Some(2), "{name}: {output:?}");
        assert_quiet(&output);
        assert!(store_bytes(&vectors).is_none(), "{name}: nothing written");
    }
}

#[test]
fn empty_export_exit_2_before_store_access() {
    let export = write_export("zero", &export_body("cortex_docs", 3, json!([])), None);
    // A regular file where the store would be: touching it would exit 3.
    let vectors = temp_dir("zero-vectors").join("not-a-dir");
    std::fs::write(&vectors, b"keep").unwrap();
    let output = run(&export, &vectors);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_quiet(&output);
    assert_eq!(std::fs::read(&vectors).unwrap(), b"keep");
}

#[test]
fn vectors_dir_that_is_a_file_exit_3_and_unchanged() {
    let vectors = temp_dir("file-vectors").join("not-a-dir");
    std::fs::write(&vectors, b"keep").unwrap();
    let output = run(&good_export("file"), &vectors);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "the vector store is unavailable"
    );
    assert_quiet(&output);
    assert_eq!(std::fs::read(&vectors).unwrap(), b"keep");
}

#[test]
fn missing_files_and_bad_arguments_exit_2() {
    let empty = temp_dir("empty-export");
    let vectors = temp_dir("empty-vectors");
    assert_eq!(run(&empty, &vectors).status.code(), Some(2));
    let bin = env!("CARGO_BIN_EXE_nexus-vector-import");
    for args in [
        vec![],
        vec!["--export"],
        vec!["--export", "a"],
        vec!["--export", "a", "--vectors-dir", "b", "--extra"],
        vec!["--export", "a", "--export", "b", "--vectors-dir", "c"],
    ] {
        let output = Command::new(bin).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
}
