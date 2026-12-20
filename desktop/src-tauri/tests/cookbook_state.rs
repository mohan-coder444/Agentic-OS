// The Cookbook's on-disk state (Task 5): the project-scoped paths and their
// name rules, the atomic JSON writer, the registry / active / history store and
// the per-key locks, plus the display-name and resolution rules from the
// identity section of the design.
//
// Python is the oracle: `app.py:52-53` for the repo-id and include patterns,
// `app.py:635-643` for the registry, `app.py:918-932` for the active model and
// `app.py:1095-1102` for the history cap and row shape. Every test works in its
// own temp directory; the real %LOCALAPPDATA% profile is never touched.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nexus_desktop::core::cookbook::identity::{Resolution, display_names, resolve};
use nexus_desktop::core::cookbook::paths::{
    CookbookPaths, PathError, project_id, valid_include, valid_repo_id,
};
use nexus_desktop::core::cookbook::state::{KeyedLocks, Store, write_atomic};
use serde_json::json;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temp directory removed when the test ends, so a failing assertion cannot
/// leave Cookbook-shaped state behind.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("nexus-t5-{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, rest: impl AsRef<Path>) -> PathBuf {
        self.0.join(rest)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A state root under the temp directory, as `for_project` would hand it over
/// without a runtime folder to fingerprint.
fn fresh_paths(temp: &TempDir) -> CookbookPaths {
    CookbookPaths::new(temp.join("state")).unwrap()
}

fn runtime_folders(temp: &TempDir) -> (PathBuf, PathBuf) {
    let local = temp.join("local-app-data");
    let runtime = temp.join("Runtime");
    fs::create_dir_all(&local).unwrap();
    fs::create_dir_all(&runtime).unwrap();
    (local, runtime)
}

/// `cmd /c mklink /J <link> <target>`, the only way to make a junction without
/// a separate API crate.
#[cfg(windows)]
fn junction(link: &Path, target: &Path) -> bool {
    std::process::Command::new("cmd")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// `cmd /c rmdir <link>`: removes a junction itself, never what it points at.
#[cfg(windows)]
fn remove_junction(link: &Path) -> bool {
    std::process::Command::new("cmd")
        .arg("/c")
        .arg("rmdir")
        .arg(link)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Every entry below `dir`, relative, sorted, with file bytes: a test can then
/// prove that a refused call changed nothing.
fn tree(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                out.push((format!("{relative}/"), None));
                walk(root, &path, out);
            } else {
                out.push((relative, Some(fs::read(&path).unwrap_or_default())));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

#[test]
fn repo_dir_rejects_hostile_names() {
    let temp = TempDir::new("hostile");
    let paths = fresh_paths(&temp);
    // The exact-case folder exists, so a case-folded spelling is a collision.
    fs::create_dir_all(paths.downloads_dir().join("org--name")).unwrap();

    let cases: &[(&str, PathError)] = &[
        // escape attempts
        ("..", PathError::Traversal),
        ("a/../b", PathError::Traversal),
        ("a/./b", PathError::Traversal),
        ("org//name", PathError::Traversal),
        ("/org/name", PathError::Traversal),
        (r"org\name", PathError::Traversal),
        // Windows device names, in any case and with any extension
        ("CON/x", PathError::Reserved),
        ("org/aux", PathError::Reserved),
        ("org/nul.txt", PathError::Reserved),
        ("org/aux.gguf", PathError::Reserved),
        ("org/Com1", PathError::Reserved),
        ("org/lpt9.q4_k_m.gguf", PathError::Reserved),
        // trailing dot or space: Windows silently strips both
        ("org/name.", PathError::Reserved),
        ("org/name ", PathError::Reserved),
        // characters a managed name may not carry
        ("org/na*me", PathError::Reserved),
        ("org/na?me", PathError::Reserved),
        // alternate data streams, drive letters, verbatim paths
        ("org/a:b", PathError::Alias),
        ("org/a::$DATA", PathError::Alias),
        (r"\\?\C:\x", PathError::Alias),
        ("C:/x", PathError::Alias),
        // a case-folded duplicate of a folder that already exists
        ("ORG/Name", PathError::Collision),
        // a folder name that does not split back to the id: `a--b/c` and
        // `a/b--c` would both own `a--b--c`, `a-/b` and `a/-b` both `a---b`
        ("a--b/c", PathError::Alias),
        ("a-/b", PathError::Alias),
        // not an org/name pair at all: a part starts alphanumeric
        ("org", PathError::Reserved),
        ("a/b/c", PathError::Reserved),
        ("a/-b", PathError::Reserved),
    ];
    for (name, expected) in cases {
        assert_eq!(
            paths.repo_dir(name).unwrap_err(),
            *expected,
            "repo_id {name:?}"
        );
    }

    // The same folder in the stored case is the one existing directory, not a
    // collision, and `new` created the layout before anything else.
    assert_eq!(
        paths.repo_dir("org/name").unwrap(),
        paths.downloads_dir().join("org--name")
    );
    assert!(paths.downloads_dir().is_dir());
    assert!(paths.tls_dir().is_dir());

    // `a/b--c` splits back to itself, so it is accepted and owns `a--b--c`.
    assert_eq!(
        paths.repo_dir("a/b--c").unwrap(),
        paths.downloads_dir().join("a--b--c")
    );
    assert_eq!(
        paths.file_path("foo/bar--model", "model.gguf").unwrap(),
        paths
            .downloads_dir()
            .join("foo--bar--model")
            .join("model.gguf")
    );

    // `file_path` applies the same rules one level below the repo folder.
    let hostile: &[(&str, PathError)] = &[
        ("../x", PathError::Traversal),
        ("a/../b", PathError::Traversal),
        ("/abs", PathError::Traversal),
        (r"a\b", PathError::Traversal),
        ("", PathError::Traversal),
        ("a/CON", PathError::Reserved),
        ("aux.gguf", PathError::Reserved),
        ("name.", PathError::Reserved),
        ("x:y", PathError::Alias),
        ("a::$DATA", PathError::Alias),
    ];
    for (relative, expected) in hostile {
        assert_eq!(
            paths.file_path("org/name", relative).unwrap_err(),
            *expected,
            "relative {relative:?}"
        );
    }
}

#[test]
fn repo_dir_maps_slash_to_double_dash() {
    let temp = TempDir::new("layout");
    let paths = fresh_paths(&temp);

    assert_eq!(
        paths.repo_dir("Qwen/Qwen2.5-0.5B-Instruct-GGUF").unwrap(),
        paths
            .downloads_dir()
            .join("Qwen--Qwen2.5-0.5B-Instruct-GGUF")
    );
    assert_eq!(
        paths
            .file_path(
                "bartowski/arcee-ai_Trinity-Nano-Preview-GGUF",
                "Q4_K_M/arcee-trinity.Q4_K_M.gguf"
            )
            .unwrap(),
        paths
            .downloads_dir()
            .join("bartowski--arcee-ai_Trinity-Nano-Preview-GGUF")
            .join("Q4_K_M")
            .join("arcee-trinity.Q4_K_M.gguf")
    );
    // Partial files keep the layout the download manager uses.
    assert_eq!(
        paths.file_path("org/name", ".partial/x.gguf.part").unwrap(),
        paths
            .downloads_dir()
            .join("org--name")
            .join(".partial")
            .join("x.gguf.part")
    );
    assert!(
        !paths.repo_dir("org/name").unwrap().exists(),
        "nothing is created"
    );

    // The state files sit in the root, next to the downloads folder.
    assert_eq!(
        paths.registry_file(),
        paths.root().join("serve_registry.json")
    );
    assert_eq!(paths.active_file(), paths.root().join("active_model.json"));
    assert_eq!(paths.jobs_file(), paths.root().join("download_jobs.json"));
    assert_eq!(
        paths.import_manifest(),
        paths.root().join("import-manifest.json")
    );
    assert_eq!(paths.tls_dir(), paths.root().join("tls"));
}

#[cfg(windows)]
#[test]
fn repo_dir_refuses_junction() {
    let temp = TempDir::new("junction");
    let paths = fresh_paths(&temp);
    let outside = temp.join("outside");
    fs::create_dir_all(&outside).unwrap();

    // A repo folder that is itself a junction is never managed.
    let linked_repo = paths.downloads_dir().join("org--junction");
    assert!(junction(&linked_repo, &outside), "mklink /J failed");
    assert_eq!(
        paths.repo_dir("org/junction").unwrap_err(),
        PathError::Reparse
    );
    assert_eq!(
        paths.file_path("org/junction", "model.gguf").unwrap_err(),
        PathError::Reparse
    );
    assert!(remove_junction(&linked_repo), "rmdir failed");

    // A junction below an otherwise ordinary repo folder is refused too.
    let repo = paths.downloads_dir().join("org--name");
    fs::create_dir_all(&repo).unwrap();
    let deep_target = temp.join("deep-target");
    fs::create_dir_all(&deep_target).unwrap();
    let nested = repo.join("sub");
    assert!(junction(&nested, &deep_target), "mklink /J failed");
    assert_eq!(
        paths.repo_dir("org/name").unwrap(),
        repo,
        "the folder itself is fine"
    );
    assert_eq!(
        paths.file_path("org/name", "sub/model.gguf").unwrap_err(),
        PathError::Reparse
    );
    assert!(remove_junction(&nested), "rmdir failed");
}

#[cfg(windows)]
#[test]
fn file_path_refuses_a_linked_file() {
    let temp = TempDir::new("linked-file");
    let paths = fresh_paths(&temp);
    let repo = paths.downloads_dir().join("org--name");
    fs::create_dir_all(&repo).unwrap();
    let target = temp.join("elsewhere.gguf");
    fs::write(&target, b"bytes").unwrap();
    let link = repo.join("model.gguf");
    if let Err(error) = std::os::windows::fs::symlink_file(&target, &link) {
        println!(
            "SKIP linked-file test: creating a symlink failed ({error}); developer mode required"
        );
        return;
    }

    assert_eq!(
        paths.file_path("org/name", "model.gguf").unwrap_err(),
        PathError::Reparse
    );
    fs::remove_file(&link).unwrap();
}

#[cfg(windows)]
#[test]
fn root_junction_is_refused_and_nothing_is_written_outside() {
    let temp = TempDir::new("root-junction");
    let (local, runtime) = runtime_folders(&temp);
    let outside = temp.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let root = local
        .join("Nexus AI")
        .join("Cookbook")
        .join(project_id(&runtime).unwrap());
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    assert!(junction(&root, &outside), "mklink /J failed");

    let error = CookbookPaths::for_project(&local, &runtime).expect_err("a linked root is refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        fs::read_dir(&outside).unwrap().count(),
        0,
        "nothing is written through the junction"
    );
    assert!(remove_junction(&root), "rmdir failed");
    assert!(outside.is_dir(), "the junction target is untouched");

    // The same rule holds for `downloads` and `tls` when the layout is opened.
    // The root exists with a junction where `downloads` belongs and nothing
    // else; opening it must create nothing and write nothing through the link.
    let root = temp.join("plain").join("state");
    fs::create_dir_all(&root).unwrap();
    let downloads_target = temp.join("downloads-target");
    fs::create_dir_all(&downloads_target).unwrap();
    assert!(
        junction(&root.join("downloads"), &downloads_target),
        "mklink /J failed"
    );
    let error = CookbookPaths::new(root.clone()).expect_err("a linked downloads folder is refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(!root.join("tls").exists(), "nothing is created");
    assert_eq!(fs::read_dir(&downloads_target).unwrap().count(), 0);
    assert!(remove_junction(&root.join("downloads")), "rmdir failed");
}

#[test]
fn root_with_state_but_no_marker_is_refused_untouched() {
    let temp = TempDir::new("orphan-state");
    let (local, runtime) = runtime_folders(&temp);
    let root = local
        .join("Nexus AI")
        .join("Cookbook")
        .join(project_id(&runtime).unwrap());
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("serve_registry.json"),
        b"{\"cb-m\":{\"repo_id\":\"org/name\"}}",
    )
    .unwrap();
    fs::write(root.join("download_jobs.json"), b"[]").unwrap();
    let before = tree(&root);

    let error = CookbookPaths::for_project(&local, &runtime)
        .expect_err("state without a marker is refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(tree(&root), before, "the refusal changes nothing");
    assert!(!root.join("runtime-folder.txt").exists());

    // A downloads folder holding anything is state too, not a fresh layout.
    let other = temp.join("other");
    fs::create_dir_all(&other).unwrap();
    let second_runtime = other.join("Runtime");
    fs::create_dir_all(&second_runtime).unwrap();
    let second_root = local
        .join("Nexus AI")
        .join("Cookbook")
        .join(project_id(&second_runtime).unwrap());
    fs::create_dir_all(second_root.join("downloads").join("org--name")).unwrap();
    fs::write(
        second_root
            .join("downloads")
            .join("org--name")
            .join("x.gguf"),
        b"bytes",
    )
    .unwrap();
    let before = tree(&second_root);
    let error = CookbookPaths::for_project(&local, &second_runtime)
        .expect_err("a populated downloads folder without a marker is refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(tree(&second_root), before, "the refusal changes nothing");
    assert!(!second_root.join("runtime-folder.txt").exists());
}

#[test]
fn empty_root_without_marker_is_adopted() {
    let temp = TempDir::new("empty-root");
    let (local, runtime) = runtime_folders(&temp);
    let root = local
        .join("Nexus AI")
        .join("Cookbook")
        .join(project_id(&runtime).unwrap());
    // A partial start left the empty folders behind: still a fresh root.
    fs::create_dir_all(root.join("downloads")).unwrap();
    fs::create_dir_all(root.join("tls")).unwrap();

    let paths = CookbookPaths::for_project(&local, &runtime).expect("an empty root is adopted");
    assert_eq!(paths.root(), root);
    assert!(root.join("runtime-folder.txt").is_file());
    assert_eq!(
        fs::read_to_string(root.join("runtime-folder.txt")).unwrap(),
        runtime.canonicalize().unwrap().to_string_lossy()
    );
    assert!(paths.downloads_dir().is_dir() && paths.tls_dir().is_dir());
    assert_eq!(tree(&root.join("downloads")), Vec::new());
}

#[test]
fn accepted_repo_ids_round_trip_through_the_folder_name() {
    let temp = TempDir::new("round-trip");
    let paths = fresh_paths(&temp);
    let ids = [
        "org/name",
        "a/b",
        "a/b-c",
        "0rg/n_a.me-1",
        "Qwen/Qwen2.5-0.5B-Instruct-GGUF",
        "bartowski/arcee-ai_Trinity-Nano-Preview-GGUF",
        "a/b--c",
        "a/b--",
        "Qwen/Qwen2.5-0.5B-Instruct-GGUF-q4_0",
        "TheBloke/Mistral-7B-Instruct-v0.2-GGUF",
        "microsoft/Phi-3-mini-4k-instruct-gguf",
        "nomic-ai/nomic-embed-text-v1.5-GGUF",
        "google/gemma-2-2b-it-GGUF",
        "meta-llama/Llama-3.2-3B-Instruct",
        "unsloth/Qwen2.5-Coder-7B-Instruct-bnb-4bit",
        "lmstudio-community/Meta-Llama-3.1-8B-Instruct-GGUF",
        "x/y-z",
        "9/8",
        "a.b/c.d",
        "a_b/c_d",
    ];
    assert_eq!(ids.len(), 20, "the table is the contract");
    for id in ids {
        let dir = paths
            .repo_dir(id)
            .unwrap_or_else(|error| panic!("{id}: {error}"));
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let (org, rest) = name
            .split_once("--")
            .unwrap_or_else(|| panic!("{id}: the folder name has no `--`"));
        // `/cached` reverses the mapping exactly this way.
        assert_eq!(format!("{org}/{rest}"), id, "folder {name} under {id}");
        assert_eq!(
            paths.repo_dir(&format!("{org}/{rest}")).unwrap(),
            dir,
            "the reversed id owns the same folder"
        );
    }
}

#[test]
// Windows: clearing the read-only attribute restores the file to its normal
// state; there is no permission mask (the Unix caveat the lint warns about).
#[allow(clippy::permissions_set_readonly_false)]
fn write_atomic_leaves_old_file_on_failure() {
    let temp = TempDir::new("atomic");
    // A directory where the state file belongs: the temp file can be written,
    // the rename cannot replace it.
    let destination = temp.join("serve_registry.json");
    fs::create_dir_all(destination.join("kept")).unwrap();

    let result = write_atomic(&destination, b"{\"new\":true}");
    assert!(result.is_err(), "a directory destination must fail");
    assert!(destination.is_dir(), "the old destination is untouched");
    assert!(destination.join("kept").is_dir());

    // A read-only destination fails the rename too and keeps its bytes.
    let read_only = temp.join("active_model.json");
    fs::write(&read_only, b"old").unwrap();
    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&read_only, permissions).unwrap();
    let result = write_atomic(&read_only, b"new");
    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_readonly(false);
    fs::set_permissions(&read_only, permissions).unwrap();
    assert!(result.is_err(), "a read-only destination must fail");
    assert_eq!(fs::read(&read_only).unwrap(), b"old");

    // No temp file outlives a failed write.
    let mut names: Vec<String> = fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "active_model.json".to_string(),
            "serve_registry.json".to_string()
        ],
        "no temp files survive a failed write"
    );

    // A successful write replaces the bytes and leaves nothing else behind.
    let ok = temp.join("download_jobs.json");
    fs::write(&ok, b"old").unwrap();
    write_atomic(&ok, b"new").unwrap();
    assert_eq!(fs::read(&ok).unwrap(), b"new");
    assert_eq!(
        fs::read_dir(temp.path()).unwrap().count(),
        3,
        "the successful write leaves no temp file"
    );
}

#[tokio::test]
async fn jobs_history_caps_at_50_newest_first() {
    let temp = TempDir::new("history");
    let store = Store::open(fresh_paths(&temp)).unwrap();
    assert!(
        store.jobs_history().await.is_empty(),
        "a fresh store is empty"
    );

    for index in 0..55 {
        store
            .record_job(json!({
                "job_id": format!("job-{index:02}"),
                "repo_id": "org/name",
                "status": "done",
                "kind": "download",
                "bytes_done": 10,
                "bytes_total": 10,
                "speed_bps": 0.0,
                "started_at": 1.0,
                "files_total": 1,
                "files_done": 1,
                "current_file": "x.gguf",
                "elapsed_s": 1.0,
                "path": "downloads\\org--name\\x.gguf",
                "ollama_name": "",
                "run_note": "",
                "error": null,
            }))
            .await
            .unwrap();
    }

    let history = store.jobs_history().await;
    assert_eq!(history.len(), 50);
    assert_eq!(history[0]["job_id"], "job-54", "newest first");
    assert_eq!(history[49]["job_id"], "job-05", "the newest 50 survive");

    // `_record_job` keeps a bounded field set, in Python's key order, and null
    // for anything the job did not carry.
    let keys: Vec<&str> = history[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "job_id",
            "repo_id",
            "status",
            "kind",
            "error",
            "path",
            "ollama_name",
            "run_note",
            "bytes_done",
            "bytes_total",
            "elapsed_s",
        ],
        "history rows are narrowed exactly like _record_job"
    );

    // Re-recording an existing job moves it to the front without duplicating.
    store
        .record_job(json!({
            "job_id": "job-10",
            "repo_id": "org/name",
            "status": "error",
            "kind": "download",
            "error": "interrupted",
        }))
        .await
        .unwrap();
    let history = store.jobs_history().await;
    assert_eq!(history.len(), 50);
    assert_eq!(history[0]["job_id"], "job-10");
    assert_eq!(history[0]["status"], "error");
    assert_eq!(history[0]["error"], "interrupted");
    assert_eq!(history[0]["bytes_done"], json!(null));
    assert_eq!(
        history
            .iter()
            .filter(|row| row["job_id"] == "job-10")
            .count(),
        1
    );
}

#[tokio::test]
async fn active_selection_roundtrip_and_clear() {
    let temp = TempDir::new("active");
    let paths = fresh_paths(&temp);
    let store = Store::open(paths.clone()).unwrap();
    assert_eq!(store.active().await, None, "no selection yet");

    store
        .set_active(Some("cb-qwen2.5-0.5b-instruct-q4-0"))
        .await
        .unwrap();
    assert_eq!(
        store.active().await.as_deref(),
        Some("cb-qwen2.5-0.5b-instruct-q4-0")
    );
    let raw = fs::read_to_string(paths.active_file()).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw).unwrap(),
        json!({"name": "cb-qwen2.5-0.5b-instruct-q4-0"})
    );

    // A full tag is stored verbatim, never shortened.
    store.set_active(Some("m:7b")).await.unwrap();
    assert_eq!(store.active().await.as_deref(), Some("m:7b"));

    store.set_active(None).await.unwrap();
    assert_eq!(store.active().await, None);
    assert!(!paths.active_file().exists());
    // Clearing twice is not an error.
    store.set_active(None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_registry_updates_serialize() {
    let temp = TempDir::new("registry");
    let paths = fresh_paths(&temp);
    let store = Arc::new(Store::open(paths.clone()).unwrap());

    let mut tasks = Vec::new();
    for index in 0..50 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            store
                .update_registry(|registry| {
                    registry.0.insert(
                        format!("model-{index:02}"),
                        json!({
                            "repo_id": "org/name",
                            "gguf": "x.gguf",
                            "size_bytes": 1024,
                            "blob_digest": "sha256:00",
                        }),
                    );
                })
                .await
                .unwrap();
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }

    let registry = store.registry().await;
    assert_eq!(registry.0.len(), 50, "no update was lost");
    for index in 0..50 {
        let entry = registry.0.get(&format!("model-{index:02}")).unwrap();
        assert_eq!(entry["repo_id"], "org/name");
        assert_eq!(entry["size_bytes"], 1024);
    }
    // The file on disk is valid JSON with Python's two-space indent.
    let raw = fs::read_to_string(paths.registry_file()).unwrap();
    assert!(raw.starts_with("{\n  \""), "pretty JSON: {raw:?}");
}

#[test]
fn marker_is_written_once_and_a_different_folder_is_refused() {
    let temp = TempDir::new("marker");
    let (local, runtime) = runtime_folders(&temp);

    let first = CookbookPaths::for_project(&local, &runtime).unwrap();
    let id = project_id(&runtime).unwrap();
    assert_eq!(
        first.root(),
        local.join("Nexus AI").join("Cookbook").join(&id)
    );
    let marker = first.root().join("runtime-folder.txt");
    let written = fs::read_to_string(&marker).unwrap();
    assert_eq!(
        written,
        runtime.canonicalize().unwrap().to_string_lossy(),
        "the marker holds the canonical runtime folder, no trailing separator"
    );

    // The second call agrees with the first and never rewrites the marker.
    let second = CookbookPaths::for_project(&local, &runtime).unwrap();
    assert_eq!(second.root(), first.root());
    assert_eq!(fs::read_to_string(&marker).unwrap(), written);

    // A root whose marker names another folder is refused: the app and the
    // importer must provably agree on one runtime folder.
    let elsewhere = temp.join("Elsewhere").display().to_string();
    fs::write(&marker, &elsewhere).unwrap();
    let error = CookbookPaths::for_project(&local, &runtime)
        .expect_err("a marker naming another folder is refused");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        elsewhere,
        "the refused marker is left alone"
    );

    // A marker that is a link is never followed.
    fs::write(&marker, &written).unwrap();
    let link_target = temp.join("other-marker.txt");
    fs::write(&link_target, written.as_bytes()).unwrap();
    fs::remove_file(&marker).unwrap();
    match std::os::windows::fs::symlink_file(&link_target, &marker) {
        Ok(()) => {
            let error = CookbookPaths::for_project(&local, &runtime)
                .expect_err("a linked marker is refused");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            fs::remove_file(&marker).unwrap();
        }
        Err(error) => println!("SKIP linked-marker check: creating a symlink failed ({error})"),
    }
    fs::write(&marker, &written).unwrap();
    assert!(CookbookPaths::for_project(&local, &runtime).is_ok());
}

#[test]
fn project_id_is_stable_across_path_spellings_and_differs_per_folder() {
    let temp = TempDir::new("project-id");
    let runtime = temp.join("Runtime");
    fs::create_dir_all(&runtime).unwrap();
    let sibling = temp.join("Sibling");
    fs::create_dir_all(&sibling).unwrap();

    let id = project_id(&runtime).unwrap();
    assert_eq!(id.len(), 16);
    assert!(
        id.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "lowercase hex: {id}"
    );

    // D:\x\Runtime and d:/x/runtime/ are the same folder and must give the
    // same id; a trailing separator changes nothing.
    let plain = runtime.display().to_string();
    let spellings = [
        plain.clone(),
        plain.to_ascii_uppercase(),
        plain.replace('\\', "/"),
        format!("{}/", plain.replace('\\', "/")),
        format!("{}\\", plain.to_ascii_lowercase()),
        runtime
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    ];
    for spelling in &spellings {
        assert_eq!(
            project_id(Path::new(spelling)).unwrap(),
            id,
            "spelling {spelling:?}"
        );
    }

    assert_ne!(
        project_id(&sibling).unwrap(),
        id,
        "a sibling folder differs"
    );
    assert!(
        project_id(&temp.join("missing")).is_err(),
        "a folder that does not exist has no id"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keyed_locks_serialize_same_key_and_not_different_keys() {
    let locks = Arc::new(KeyedLocks::new());
    let held = locks.lock("repo:org/name").await;

    // The same key waits for the guard to be dropped.
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (same_tx, same_rx) = tokio::sync::oneshot::channel();
    let same = tokio::spawn({
        let locks = Arc::clone(&locks);
        async move {
            let _ = started_tx.send(());
            let _guard = locks.lock("repo:org/name").await;
            let _ = same_tx.send(());
        }
    });
    started_rx.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(150), same_rx)
            .await
            .is_err(),
        "the same key is held until the guard is dropped"
    );

    // A different key never waits for it.
    let (other_tx, other_rx) = tokio::sync::oneshot::channel();
    let other = tokio::spawn({
        let locks = Arc::clone(&locks);
        async move {
            let _guard = locks.lock("model:m:7b").await;
            let _ = other_tx.send(());
        }
    });
    tokio::time::timeout(Duration::from_secs(5), other_rx)
        .await
        .expect("a different key is free")
        .unwrap();
    other.await.unwrap();

    drop(held);
    tokio::time::timeout(Duration::from_secs(5), same)
        .await
        .expect("the same key is released")
        .unwrap();

    // The key is free again after release.
    let _again = locks.lock("repo:org/name").await;
}

#[cfg(debug_assertions)]
#[tokio::test]
#[should_panic(expected = "at most one Cookbook key")]
async fn nested_acquisition_panics_in_debug() {
    let locks = KeyedLocks::new();
    let _first = locks.lock("repo:org/name").await;
    let _second = locks.lock("model:m:7b").await;
}

// The same rule for a spawned task: there the holder is the task id, which has
// to survive the worker threads the task may move between.
#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_acquisition_in_a_spawned_task_panics_in_debug() {
    let locks = Arc::new(KeyedLocks::new());
    let task = tokio::spawn({
        let locks = Arc::clone(&locks);
        async move {
            let _first = locks.lock("repo:org/name").await;
            let _second = locks.lock("model:m:7b").await;
        }
    });
    let error = task.await.expect_err("the nested acquisition must panic");
    assert!(error.is_panic(), "a panic, not a cancellation: {error}");
}

#[test]
fn display_names_use_short_name_only_when_unique() {
    let tags: Vec<String> = vec![
        "qwen2.5-coder:3b".to_string(),
        "nomic-embed-text:latest".to_string(),
    ];
    assert_eq!(
        display_names(&tags),
        vec![
            ("qwen2.5-coder:3b".to_string(), "qwen2.5-coder".to_string()),
            (
                "nomic-embed-text:latest".to_string(),
                "nomic-embed-text".to_string()
            ),
        ]
    );

    // Two tags of one base name: every tag is shown in full, `:latest` too.
    let tags: Vec<String> = vec!["m:7b".to_string(), "m:14b".to_string()];
    assert_eq!(
        display_names(&tags),
        vec![
            ("m:7b".to_string(), "m:7b".to_string()),
            ("m:14b".to_string(), "m:14b".to_string()),
        ]
    );

    // A tag without a colon is its own short name, unique or not.
    assert_eq!(
        display_names(&["plain".to_string()]),
        vec![("plain".to_string(), "plain".to_string())]
    );
    assert_eq!(
        display_names(&["m".to_string(), "m:latest".to_string()]),
        vec![
            ("m".to_string(), "m".to_string()),
            ("m:latest".to_string(), "m:latest".to_string()),
        ]
    );
    assert!(display_names(&[]).is_empty());
}

#[test]
fn resolve_exact_beats_short() {
    let tags: Vec<String> = vec!["m:7b".to_string(), "m:14b".to_string()];
    assert_eq!(
        resolve(&tags, "m:7b"),
        Resolution::Exact("m:7b".to_string()),
        "an explicit tag is matched exactly, even when its base is ambiguous"
    );
    assert_eq!(
        resolve(&tags, "m:14b"),
        Resolution::Exact("m:14b".to_string())
    );

    // A short name resolves only against a unique live match.
    let single: Vec<String> = vec!["qwen2.5-coder:3b".to_string()];
    assert_eq!(
        resolve(&single, "qwen2.5-coder"),
        Resolution::Unique("qwen2.5-coder:3b".to_string())
    );
    // `:latest` is not special-cased: it is the only tag of its base.
    let latest: Vec<String> = vec!["nomic-embed-text:latest".to_string()];
    assert_eq!(
        resolve(&latest, "nomic-embed-text"),
        Resolution::Unique("nomic-embed-text:latest".to_string())
    );
}

#[test]
fn resolve_short_with_two_tags_is_ambiguous() {
    let tags: Vec<String> = vec!["m:7b".to_string(), "m:14b".to_string()];
    assert_eq!(
        resolve(&tags, "m"),
        Resolution::Ambiguous(vec!["m:7b".to_string(), "m:14b".to_string()]),
        "never silently choose the first tag"
    );
    let ordered: Vec<String> = vec!["m:14b".to_string(), "m:7b".to_string()];
    assert_eq!(
        resolve(&ordered, "m"),
        Resolution::Ambiguous(vec!["m:14b".to_string(), "m:7b".to_string()]),
        "the live order is preserved"
    );
}

#[test]
fn resolve_missing_returns_missing() {
    let tags: Vec<String> = vec!["m:7b".to_string(), "m:14b".to_string()];
    assert_eq!(resolve(&tags, "other"), Resolution::Missing);
    assert_eq!(resolve(&tags, "m:3b"), Resolution::Missing);
    assert_eq!(resolve(&[], "m"), Resolution::Missing);
    assert_eq!(resolve(&[], ""), Resolution::Missing);
}

#[test]
fn valid_repo_id_and_include_match_python_regexes() {
    // `_REPO_ID_RE` at app.py:52.
    for good in [
        "org/name",
        "a/b",
        "0rg/n_a.me-1",
        "Qwen/Qwen2.5-0.5B-Instruct-GGUF",
        "bartowski/arcee-ai_Trinity-Nano-Preview-GGUF",
        "org/name.",
    ] {
        assert!(valid_repo_id(good), "repo id {good:?}");
    }
    for bad in [
        "",
        "org",
        "org/",
        "/name",
        "a/b/c",
        "-a/b",
        ".a/b",
        "org/na me",
        r"org\name",
        "org/a:b",
        "org/name\n",
        "org/ñame",
    ] {
        assert!(!valid_repo_id(bad), "repo id {bad:?}");
    }

    // `_INCLUDE_RE` at app.py:53.
    for good in [
        "*.gguf",
        "Q4_K_M/*.gguf",
        "model[1-2].gguf",
        "a?c.gguf",
        "dir/sub/*.safetensors",
    ] {
        assert!(valid_include(good), "include {good:?}");
    }
    for bad in ["", "a b", r"a\b", "a:b", "a!b", "*.gguf\n", "ñ"] {
        assert!(!valid_include(bad), "include {bad:?}");
    }
}
