// Attendance snapshot store and reviewed templates (Task 4).
//
// The first nine tests port desktop/attendance/project.test.mjs 1:1. The rest
// cover byte compatibility with RC3 on disk, stale ids, duplicate revisions,
// corrupted bytes and concurrent saves, as task-4-detail.md requires. Every
// test uses a fresh temp directory; the real %APPDATA% profile is never touched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_desktop::attendance::store::{Record, Snapshot, Store, StoreError, attendance_root};
use nexus_desktop::attendance::template::{
    ABSENT_SHA256, BASE_REVISION_ID, BASE_SHA256, PRESENT_SHA256, Revision, Status, render,
    sha256_hex, trusted,
};

const ACCEPTED_ABSENT: &str = "03d1efa8f79934a54bd9877283754febb232ff0e8d0084bd376102fc518a608c";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_root(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("nexus-t4-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn record(student: &str, status: &str) -> Record {
    Record {
        student: student.to_string(),
        status: status.to_string(),
    }
}

fn pairs(snapshot: &Snapshot) -> Vec<(String, String)> {
    snapshot
        .records
        .iter()
        .map(|r| (r.student.clone(), r.status.clone()))
        .collect()
}

fn pairs_of(records: &[Record]) -> Vec<(String, String)> {
    records
        .iter()
        .map(|r| (r.student.clone(), r.status.clone()))
        .collect()
}

async fn seeded(name: &str) -> (PathBuf, Store, Snapshot, Snapshot) {
    let base = temp_root(name);
    let store = Store::new(base.clone());
    let opened_a = store.open("owner-a").await.unwrap();
    store.open("owner-b").await.unwrap();
    let a = store
        .save(
            "owner-a",
            &opened_a.snapshot_id,
            &record("Alex Demo", "present"),
        )
        .await
        .unwrap();
    let b = store
        .save("owner-a", &a.snapshot_id, &record("Blair Demo", "absent"))
        .await
        .unwrap();
    (base, store, a, b)
}

fn owner_directory(base: &Path, owner: &str) -> PathBuf {
    let directory = base.join("owners").join(sha256_hex(owner));
    assert!(
        directory.is_dir(),
        "owner directory exists: {}",
        directory.display()
    );
    directory
}

fn active_bytes(base: &Path, owner: &str) -> Vec<u8> {
    std::fs::read(owner_directory(base, owner).join("active.json")).unwrap()
}

// --- the 9 ported RC3 tests ---------------------------------------------------

#[tokio::test]
async fn saved_rows_reopen_only_for_their_authenticated_owner() {
    let (base, _store, _a, b) = seeded("saved-rows").await;
    assert_eq!(b.records.len(), 2);
    let reopened = Store::new(&base);
    let a = reopened.open("owner-a").await.unwrap();
    assert_eq!(
        pairs(&a),
        vec![
            ("Alex Demo".to_string(), "present".to_string()),
            ("Blair Demo".to_string(), "absent".to_string()),
        ]
    );
    assert_eq!(a.revision_id, BASE_REVISION_ID);
    assert_eq!(a, {
        let mut expected = b.clone();
        expected.snapshot_id = a.snapshot_id.clone();
        expected
    });
    let other = reopened.open("owner-b").await.unwrap();
    assert_eq!(other.records.len(), 0);
    assert_ne!(other.snapshot_id, a.snapshot_id);
    let serialized = serde_json::to_string(&a).unwrap();
    assert!(!serialized.contains(&base.to_string_lossy().replace('\\', "/")));
    assert!(!serialized.contains(&base.display().to_string()));
    assert!(!serialized.contains("owner-a"));
}

#[tokio::test]
async fn a_competing_save_wins_over_a_promotion_holding_the_old_snapshot() {
    let (_base, store, _a, _b) = seeded("competing-save").await;
    let before = store.open("owner-a").await.unwrap();
    let candidate = render(Some(Status::Absent));
    let competing = store
        .save(
            "owner-a",
            &before.snapshot_id,
            &record("Alex Demo", "absent"),
        )
        .await
        .unwrap();
    let error = store
        .promote("owner-a", &before.snapshot_id, &candidate, || async {
            true
        })
        .await
        .unwrap_err();
    assert_eq!(error, StoreError::StaleSnapshot);
    assert_eq!(error.code(), "stale-snapshot");
    let active = store.open("owner-a").await.unwrap();
    assert_eq!(active.revision_id, BASE_REVISION_ID);
    assert_eq!(active.snapshot_id, competing.snapshot_id);
    assert_eq!(
        pairs(&active),
        vec![
            ("Alex Demo".to_string(), "absent".to_string()),
            ("Blair Demo".to_string(), "absent".to_string()),
        ]
    );
}

#[tokio::test]
async fn a_session_that_stopped_being_current_retains_the_active_snapshot() {
    let (_base, store, _a, _b) = seeded("stopped-current").await;
    let before = store.open("owner-a").await.unwrap();
    let candidate = render(Some(Status::Absent));
    let error = store
        .promote("owner-a", &before.snapshot_id, &candidate, || async {
            false
        })
        .await
        .unwrap_err();
    assert_eq!(error, StoreError::NotAuthenticated);
    assert_eq!(error.code(), "not-authenticated");
    let active = store.open("owner-a").await.unwrap();
    assert_eq!(active.snapshot_id, before.snapshot_id);
    assert_eq!(active.revision_id, BASE_REVISION_ID);
}

#[tokio::test]
async fn an_unverified_revision_cannot_replace_the_active_source() {
    let (_base, store, _a, _b) = seeded("unverified").await;
    let before = store.open("owner-a").await.unwrap();
    let forged = Revision {
        source: "export default 1;\n",
        revision_id: sha256_hex("something else"),
    };
    let error = store
        .promote("owner-a", &before.snapshot_id, &forged, || async { true })
        .await
        .unwrap_err();
    assert_eq!(error, StoreError::UnsupportedInput);
    assert_eq!(error.code(), "unsupported-input");
    let active = store.open("owner-a").await.unwrap();
    assert_eq!(active.snapshot_id, before.snapshot_id);
    assert_eq!(active.source, before.source);
}

#[tokio::test]
async fn a_verified_change_advances_exactly_once_and_persists_its_bytes() {
    let (base, store, _a, _b) = seeded("verified-change").await;
    let before = store.open("owner-a").await.unwrap();
    let candidate = render(Some(Status::Absent));
    let advanced = store
        .promote("owner-a", &before.snapshot_id, &candidate, || async {
            true
        })
        .await
        .unwrap();
    assert_eq!(advanced.revision_id, candidate.revision_id);
    assert_eq!(sha256_hex(candidate.source), ACCEPTED_ABSENT);
    assert_ne!(advanced.snapshot_id, before.snapshot_id);
    assert_eq!(advanced.records, before.records);
    let error = store
        .promote("owner-a", &before.snapshot_id, &candidate, || async {
            true
        })
        .await
        .unwrap_err();
    assert_eq!(error, StoreError::StaleSnapshot);
    let reopened = Store::new(&base).open("owner-a").await.unwrap();
    assert_eq!(reopened.revision_id, candidate.revision_id);
    assert_eq!(reopened.source, candidate.source);
}

#[tokio::test]
async fn records_are_validated_strictly_and_a_refused_save_changes_nothing() {
    let (_base, store, _a, _b) = seeded("strict-records").await;
    let before = store.open("owner-a").await.unwrap();
    for invalid in [record("Casey Demo", "present"), record("Alex Demo", "late")] {
        let error = store
            .save("owner-a", &before.snapshot_id, &invalid)
            .await
            .unwrap_err();
        assert_eq!(error, StoreError::UnsupportedInput);
    }
    // The remaining JS cases (extra key, missing key) are JSON-level: the
    // Record type refuses them at parse time.
    assert!(
        serde_json::from_value::<Record>(serde_json::json!({
            "student": "Alex Demo", "status": "present", "owner": "owner-b"
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<Record>(serde_json::json!({
            "student": "Alex Demo"
        }))
        .is_err()
    );
    let error = store
        .save("", &before.snapshot_id, &record("Alex Demo", "present"))
        .await
        .unwrap_err();
    assert_eq!(error, StoreError::UnsupportedInput);
    let active = store.open("owner-a").await.unwrap();
    assert_eq!(active.snapshot_id, before.snapshot_id);
    assert_eq!(active.records, before.records);
}

#[tokio::test]
async fn a_corrupt_active_snapshot_fails_closed() {
    let (base, store, _a, _b) = seeded("corrupt-active").await;
    let directory = owner_directory(&base, "owner-a");
    let file = directory.join("active.json");
    std::fs::write(
        &file,
        serde_json::json!({ "snapshotId": "snap-x", "revisionId": "base" }).to_string(),
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(parsed["snapshotId"], "snap-x");
    let error = Store::new(&base).open("owner-a").await.unwrap_err();
    assert_eq!(error, StoreError::StoreCorrupt);
    assert_eq!(error.code(), "store-corrupt");
    assert_eq!(
        store.open("owner-a").await.unwrap_err(),
        StoreError::StoreCorrupt
    );
}

#[test]
fn the_base_is_the_reviewed_source_and_filtering_changes_only_the_get_handler() {
    let base = render(None);
    assert_eq!(base.revision_id, BASE_REVISION_ID);
    assert_eq!(
        sha256_hex(base.source),
        "d2adfe2530993e02827655b528226ca2c21e0302eba920cb3fe4fc55797c375a"
    );
    let absent = render(Some(Status::Absent));
    let present = render(Some(Status::Present));
    assert_ne!(absent.source, present.source);
    let start = base
        .source
        .find("    if (request.method === \"GET\") {")
        .unwrap();
    let end = base.source[start..]
        .find("    const fields = await form(request);")
        .unwrap()
        + start;
    assert_eq!(&absent.source[..start], &base.source[..start]);
    assert!(absent.source.ends_with(&base.source[end..]));
    assert!(present.source.ends_with(&base.source[end..]));
    assert!(absent.source[start..end].contains("const filterStatus = \"absent\";"));
    assert!(present.source[start..end].contains("const filterStatus = \"present\";"));
}

#[test]
fn operations_are_restricted_to_the_reviewed_schema() {
    // JS throws unsupported-input for malformed operation objects. In Rust
    // those shapes are unrepresentable: Status parses only the two reviewed
    // values and trusted() accepts only the three reviewed sources.
    assert!(serde_json::from_value::<Status>(serde_json::json!("late")).is_err());
    assert!(serde_json::from_value::<Status>(serde_json::json!("rewrite-handler")).is_err());
    assert_eq!(
        serde_json::from_value::<Status>(serde_json::json!("absent")).unwrap(),
        Status::Absent
    );
    assert_eq!(
        serde_json::from_value::<Status>(serde_json::json!("present")).unwrap(),
        Status::Present
    );
    assert_eq!(trusted(""), None);
    assert_eq!(trusted("export default 1;\n"), None);
    assert_eq!(trusted(render(None).source), Some(render(None)));
    assert_eq!(
        trusted(render(Some(Status::Absent)).source),
        Some(render(Some(Status::Absent)))
    );
    assert_eq!(
        trusted(render(Some(Status::Present)).source),
        Some(render(Some(Status::Present)))
    );
    let almost = format!("{}x", render(None).source);
    assert_eq!(trusted(&almost), None);
}

// --- golden hashes --------------------------------------------------------------

#[test]
fn reviewed_sources_hash_to_the_golden_constants() {
    assert_eq!(render(None).id(), "base");
    assert_eq!(render(None).revision_id, BASE_REVISION_ID);
    assert_eq!(sha256_hex(render(None).source), BASE_SHA256);

    let absent = render(Some(Status::Absent));
    assert_eq!(absent.revision_id, ABSENT_SHA256);
    assert_eq!(absent.id(), ABSENT_SHA256);
    assert_eq!(sha256_hex(absent.source), ABSENT_SHA256);

    let present = render(Some(Status::Present));
    assert_eq!(present.revision_id, PRESENT_SHA256);
    assert_eq!(present.id(), PRESENT_SHA256);
    assert_eq!(sha256_hex(present.source), PRESENT_SHA256);

    assert_ne!(absent.source, present.source);
    assert_ne!(absent.source, render(None).source);
}

// --- byte compatibility with RC3 ------------------------------------------------

fn js_file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    }
}

fn run_node(script: &str) -> Option<(String, String)> {
    match Command::new("node")
        .args(["--input-type=module", "-e", script])
        .output()
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(
                output.status.success(),
                "node failed: {stderr}\nscript: {script}"
            );
            Some((stdout, stderr))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("running node: {error}"),
    }
}

fn js_paths() -> (String, String) {
    let desktop = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("manifest in desktop/src-tauri")
        .to_path_buf();
    (
        js_file_url(&desktop.join("attendance").join("project.mjs")),
        js_file_url(&desktop.join("attendance").join("template.mjs")),
    )
}

#[tokio::test]
async fn js_to_rust_and_rust_to_js_are_byte_compatible() {
    let (project_url, template_url) = js_paths();
    let root = temp_root("byte-compat");
    let root_js = root.to_string_lossy().replace('\\', "/");
    let write_script = format!(
        "import {{ createAttendanceStore }} from {project:?};\n\
         import {{ renderAttendance }} from {template:?};\n\
         import {{ createHash }} from 'node:crypto';\n\
         const store = createAttendanceStore({root:?});\n\
         let snap = await store.open('owner-a');\n\
         snap = await store.save('owner-a', snap.snapshotId, {{ student: 'Alex Demo', status: 'present' }});\n\
         snap = await store.save('owner-a', snap.snapshotId, {{ student: 'Blair Demo', status: 'absent' }});\n\
         snap = await store.promote('owner-a', snap.snapshotId, renderAttendance({{ operation: 'add-status-filter', status: 'absent' }}), () => true);\n\
         console.log(JSON.stringify({{ snapshotId: snap.snapshotId, revisionId: snap.revisionId, records: snap.records, sourceSha256: createHash('sha256').update(snap.source).digest('hex') }}));\n",
        project = project_url,
        template = template_url,
        root = root_js,
    );
    let Some((stdout, _)) = run_node(&write_script) else {
        eprintln!("node not on PATH: skipping JS->Rust byte compatibility");
        return;
    };
    let js_written: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();

    // Rust reads exactly what RC3 wrote.
    let store = Store::new(&root);
    let rust_read = store.open("owner-a").await.unwrap();
    assert_eq!(
        rust_read.snapshot_id,
        js_written["snapshotId"].as_str().unwrap()
    );
    assert_eq!(rust_read.revision_id, ABSENT_SHA256);
    assert_eq!(
        rust_read.revision_id,
        js_written["revisionId"].as_str().unwrap()
    );
    assert_eq!(
        pairs(&rust_read),
        vec![
            ("Alex Demo".to_string(), "present".to_string()),
            ("Blair Demo".to_string(), "absent".to_string()),
        ]
    );
    assert_eq!(rust_read.source, render(Some(Status::Absent)).source);
    assert_eq!(
        sha256_hex(&rust_read.source),
        js_written["sourceSha256"].as_str().unwrap()
    );

    // Rust writes; RC3 reads it back.
    let saved = store
        .save(
            "owner-a",
            &rust_read.snapshot_id,
            &record("Alex Demo", "absent"),
        )
        .await
        .unwrap();
    let read_script = format!(
        "import {{ createAttendanceStore }} from {project:?};\n\
         import {{ createHash }} from 'node:crypto';\n\
         const snap = await createAttendanceStore({root:?}).open('owner-a');\n\
         console.log(JSON.stringify({{ snapshotId: snap.snapshotId, revisionId: snap.revisionId, records: snap.records, sourceSha256: createHash('sha256').update(snap.source).digest('hex') }}));\n",
        project = project_url,
        root = root_js,
    );
    let Some((stdout, _)) = run_node(&read_script) else {
        eprintln!("node not on PATH: skipping Rust->JS byte compatibility");
        return;
    };
    let js_read: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(js_read["snapshotId"].as_str().unwrap(), saved.snapshot_id);
    assert_eq!(js_read["revisionId"].as_str().unwrap(), ABSENT_SHA256);
    let js_records: Vec<(String, String)> = js_read["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["student"].as_str().unwrap().to_string(),
                r["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(js_records, pairs(&saved));
    assert_eq!(
        js_read["sourceSha256"].as_str().unwrap(),
        sha256_hex(&saved.source)
    );

    // And the bytes on disk are exactly JSON.stringify's for the same object.
    let on_disk = String::from_utf8(active_bytes(&root, "owner-a")).unwrap();
    let expected = format!(
        "{{\"version\":1,\"snapshotId\":{},\"revisionId\":{},\"records\":{}}}",
        serde_json::to_string(&saved.snapshot_id).unwrap(),
        serde_json::to_string(&saved.revision_id).unwrap(),
        serde_json::to_string(&saved.records).unwrap(),
    );
    assert_eq!(on_disk, expected);
}

#[tokio::test]
async fn active_json_written_by_rust_equals_json_stringify_bytes() {
    let (base, _store, _a, b) = seeded("active-bytes").await;
    let on_disk = String::from_utf8(active_bytes(&base, "owner-a")).unwrap();
    let expected = format!(
        "{{\"version\":1,\"snapshotId\":{},\"revisionId\":\"base\",\"records\":[{{\"student\":\"Alex Demo\",\"status\":\"present\"}},{{\"student\":\"Blair Demo\",\"status\":\"absent\"}}]}}",
        serde_json::to_string(&b.snapshot_id).unwrap(),
    );
    assert_eq!(on_disk, expected);
    assert!(!on_disk.ends_with('\n'));
}

// --- stale ids, duplicates, corruption ------------------------------------------

#[tokio::test]
async fn stale_snapshot_id_is_refused_on_save_and_on_promote() {
    let (_base, store, _a, _b) = seeded("stale-id").await;
    let before = store.open("owner-a").await.unwrap();
    let stale_id = format!("snap-{}", "0".repeat(32));
    assert_ne!(stale_id, before.snapshot_id);
    assert_eq!(
        store
            .save("owner-a", &stale_id, &record("Alex Demo", "absent"))
            .await
            .unwrap_err(),
        StoreError::StaleSnapshot
    );
    assert_eq!(
        store
            .promote(
                "owner-a",
                &stale_id,
                &render(Some(Status::Present)),
                || async { true }
            )
            .await
            .unwrap_err(),
        StoreError::StaleSnapshot
    );
    // A malformed id is unsupported input, never stale.
    assert_eq!(
        store
            .save("owner-a", "snap-x", &record("Alex Demo", "absent"))
            .await
            .unwrap_err(),
        StoreError::UnsupportedInput
    );
    let active = store.open("owner-a").await.unwrap();
    assert_eq!(active.snapshot_id, before.snapshot_id);
}

#[tokio::test]
async fn duplicate_revision_content_repromotion_is_fine() {
    let (_base, store, _a, _b) = seeded("duplicate-revision").await;
    let before = store.open("owner-a").await.unwrap();
    let candidate = render(Some(Status::Absent));
    let first = store
        .promote("owner-a", &before.snapshot_id, &candidate, || async {
            true
        })
        .await
        .unwrap();
    // Identical bytes under the same id: write-once storage accepts it.
    let second = store
        .promote("owner-a", &first.snapshot_id, &candidate, || async { true })
        .await
        .unwrap();
    assert_eq!(second.revision_id, candidate.revision_id);
    assert_eq!(second.source, candidate.source);
    assert_eq!(second.records, before.records);
    assert_ne!(second.snapshot_id, first.snapshot_id);
}

#[tokio::test]
async fn a_tampered_revision_file_fails_closed_on_open() {
    let (base, store, _a, _b) = seeded("tampered-revision").await;
    let revision_file = owner_directory(&base, "owner-a")
        .join("revisions")
        .join("base.mjs");
    let mut bytes = std::fs::read(&revision_file).unwrap();
    bytes.push(b'\n');
    std::fs::write(&revision_file, &bytes).unwrap();
    assert_eq!(
        Store::new(&base).open("owner-a").await.unwrap_err(),
        StoreError::StoreCorrupt
    );
    assert_eq!(
        store.open("owner-a").await.unwrap_err(),
        StoreError::StoreCorrupt
    );
}

#[tokio::test]
async fn an_extra_top_level_key_in_active_json_is_accepted() {
    let (base, _store, _a, b) = seeded("extra-key").await;
    let file = owner_directory(&base, "owner-a").join("active.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    value["extra"] = serde_json::json!(123);
    std::fs::write(&file, value.to_string()).unwrap();
    let opened = Store::new(&base).open("owner-a").await.unwrap();
    assert_eq!(opened.snapshot_id, b.snapshot_id);
    assert_eq!(opened.records, b.records);
}

#[tokio::test]
async fn invalid_records_in_active_json_fail_closed() {
    let (base, _store, _a, b) = seeded("invalid-persisted").await;
    let file = owner_directory(&base, "owner-a").join("active.json");
    let original = std::fs::read(&file).unwrap();
    for records in [
        serde_json::json!([{ "student": "Casey Demo", "status": "present" }]),
        serde_json::json!([{ "student": "Alex Demo", "status": "late" }]),
        serde_json::json!([{ "student": "Alex Demo", "status": "present", "owner": "x" }]),
        serde_json::json!([{ "student": "Alex Demo" }]),
        serde_json::json!("not-an-array"),
    ] {
        let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        value["records"] = records;
        std::fs::write(&file, value.to_string()).unwrap();
        assert_eq!(
            Store::new(&base).open("owner-a").await.unwrap_err(),
            StoreError::StoreCorrupt,
            "records: {value}"
        );
    }
    std::fs::write(&file, &original).unwrap();
    assert_eq!(
        Store::new(&base).open("owner-a").await.unwrap().records,
        b.records
    );
}

#[tokio::test]
async fn a_guard_that_returns_false_leaves_active_json_byte_identical() {
    let (base, store, _a, _b) = seeded("guard-false-bytes").await;
    let before = store.open("owner-a").await.unwrap();
    let bytes_before = active_bytes(&base, "owner-a");
    let error = store
        .promote(
            "owner-a",
            &before.snapshot_id,
            &render(Some(Status::Present)),
            || async { false },
        )
        .await
        .unwrap_err();
    assert_eq!(error, StoreError::NotAuthenticated);
    assert_eq!(active_bytes(&base, "owner-a"), bytes_before);
}

// --- concurrency ------------------------------------------------------------------

#[tokio::test]
async fn concurrent_saves_for_the_same_owner_exactly_one_wins() {
    let (base, store, _a, _b) = seeded("concurrent-same").await;
    let before = store.open("owner-a").await.unwrap();
    let store = Arc::new(store);
    let mut handles = Vec::new();
    for _ in 0..20 {
        let store = Arc::clone(&store);
        let snapshot_id = before.snapshot_id.clone();
        handles.push(tokio::spawn(async move {
            store
                .save("owner-a", &snapshot_id, &record("Alex Demo", "absent"))
                .await
        }));
    }
    let mut successes = 0;
    let mut stale = 0;
    let mut winner: Option<Snapshot> = None;
    for handle in handles {
        match handle.await.unwrap() {
            Ok(snapshot) => {
                successes += 1;
                winner = Some(snapshot);
            }
            Err(StoreError::StaleSnapshot) => stale += 1,
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert_eq!(successes, 1);
    assert_eq!(stale, 19);
    // The winner's snapshot is what persisted, and the file is valid JSON.
    let on_disk: serde_json::Value =
        serde_json::from_slice(&active_bytes(&base, "owner-a")).unwrap();
    assert_eq!(
        on_disk["snapshotId"].as_str().unwrap(),
        winner.unwrap().snapshot_id
    );
    let active = Store::new(&base).open("owner-a").await.unwrap();
    assert_eq!(
        pairs(&active),
        vec![
            ("Alex Demo".to_string(), "absent".to_string()),
            ("Blair Demo".to_string(), "absent".to_string()),
        ]
    );
}

#[tokio::test]
async fn concurrent_saves_for_two_different_owners_both_succeed() {
    let (_base, store, _a, _b) = seeded("concurrent-owners").await;
    let a_before = store.open("owner-a").await.unwrap();
    let b_before = store.open("owner-b").await.unwrap();
    let store = Arc::new(store);
    let store_a = Arc::clone(&store);
    let a_id = a_before.snapshot_id.clone();
    let task_a = tokio::spawn(async move {
        store_a
            .save("owner-a", &a_id, &record("Blair Demo", "present"))
            .await
    });
    let store_b = Arc::clone(&store);
    let b_id = b_before.snapshot_id.clone();
    let task_b = tokio::spawn(async move {
        store_b
            .save("owner-b", &b_id, &record("Alex Demo", "absent"))
            .await
    });
    let saved_a = task_a.await.unwrap().unwrap();
    let saved_b = task_b.await.unwrap().unwrap();
    assert_eq!(
        pairs_of(&saved_a.records),
        vec![
            ("Alex Demo".to_string(), "present".to_string()),
            ("Blair Demo".to_string(), "present".to_string()),
        ]
    );
    assert_eq!(
        pairs_of(&saved_b.records),
        vec![("Alex Demo".to_string(), "absent".to_string())]
    );
}

#[tokio::test]
async fn promotion_guard_runs_while_the_owner_lock_is_held() {
    let (_base, store, _a, _b) = seeded("guard-holds-lock").await;
    let before = store.open("owner-a").await.unwrap();
    let candidate = render(Some(Status::Absent));
    let store = Arc::new(store);

    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    let promote_store = Arc::clone(&store);
    let before_id = before.snapshot_id.clone();
    let guard_started = Arc::clone(&started);
    let guard_release = Arc::clone(&release);
    let promote_order = Arc::clone(&order);
    let promote_task = tokio::spawn(async move {
        let result = promote_store
            .promote("owner-a", &before_id, &candidate, move || {
                let started = Arc::clone(&guard_started);
                let release = Arc::clone(&guard_release);
                async move {
                    started.notify_one();
                    release.notified().await;
                    true
                }
            })
            .await;
        promote_order.lock().unwrap().push("promote-done");
        result
    });

    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("guard started");

    let save_store = Arc::clone(&store);
    let save_id = before.snapshot_id.clone();
    let save_order = Arc::clone(&order);
    let save_task = tokio::spawn(async move {
        let result = save_store
            .save("owner-a", &save_id, &record("Alex Demo", "absent"))
            .await;
        save_order.lock().unwrap().push("save-done");
        result
    });

    // While the guard awaits, the save must still be queued behind the lock.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        order.lock().unwrap().is_empty(),
        "save completed while the promotion guard was awaiting: {:?}",
        order.lock().unwrap()
    );

    release.notify_one();
    let advanced = promote_task.await.unwrap().unwrap();
    assert_eq!(advanced.revision_id, ABSENT_SHA256);
    // The save held the pre-promotion snapshot id, so it is stale afterwards.
    assert_eq!(
        save_task.await.unwrap().unwrap_err(),
        StoreError::StaleSnapshot
    );
    assert_eq!(*order.lock().unwrap(), vec!["promote-done", "save-done"]);

    // Different owners are not serialized behind the guard: their saves land
    // while a promotion guard is still awaiting.
    let other_before = store.open("owner-b").await.unwrap();
    let started2 = Arc::new(tokio::sync::Notify::new());
    let release2 = Arc::new(tokio::sync::Notify::new());
    let store2 = Arc::clone(&store);
    let a_id = advanced.snapshot_id.clone();
    let s2 = Arc::clone(&started2);
    let r2 = Arc::clone(&release2);
    let candidate2 = render(Some(Status::Present));
    let promote2 = tokio::spawn(async move {
        store2
            .promote("owner-a", &a_id, &candidate2, move || {
                let started = Arc::clone(&s2);
                let release = Arc::clone(&r2);
                async move {
                    started.notify_one();
                    release.notified().await;
                    true
                }
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), started2.notified())
        .await
        .expect("second guard started");
    let saved_b = store
        .save(
            "owner-b",
            &other_before.snapshot_id,
            &record("Blair Demo", "present"),
        )
        .await
        .unwrap();
    assert_eq!(saved_b.records.len(), 1);
    release2.notify_one();
    promote2.await.unwrap().unwrap();
}

#[test]
fn attendance_root_is_the_user_data_attendance_directory() {
    // Pure path joining; default_root()'s env selection is not exercised here
    // so tests never depend on (or touch) the real profile.
    assert_eq!(
        attendance_root("some-user-data"),
        Path::new("some-user-data").join("attendance")
    );
}

#[test]
fn error_codes_match_rc3() {
    let mut seen: HashMap<&str, StoreError> = HashMap::new();
    for (error, code) in [
        (StoreError::UnsupportedInput, "unsupported-input"),
        (StoreError::StoreCorrupt, "store-corrupt"),
        (StoreError::StaleSnapshot, "stale-snapshot"),
        (StoreError::NotAuthenticated, "not-authenticated"),
    ] {
        assert_eq!(error.code(), code);
        seen.insert(code, error);
    }
    assert_eq!(seen.len(), 4);
    assert!(!StoreError::Io.code().is_empty());
}
