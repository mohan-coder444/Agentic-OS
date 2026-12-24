use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use nexus_desktop::core::cookbook::import::{ImportError, apply, plan};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        loop {
            let path = std::env::temp_dir().join(format!(
                "nexus-cookbook-cli-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test directory: {error}"),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn empty_export(root: &Path) -> PathBuf {
    let export = root.join("export");
    fs::create_dir_all(&export).unwrap();
    fs::write(export.join("serve_registry.json"), "{}").unwrap();
    fs::write(export.join("active_model.json"), "{}").unwrap();
    fs::write(export.join("download_jobs.json"), "[]").unwrap();
    export
}

fn run_cli(args: &[&str], local_app_data: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nexus-cookbook-import"))
        .args(args)
        .env("LOCALAPPDATA", local_app_data)
        .output()
        .unwrap()
}

#[test]
fn empty_fresh_install_imports_without_creating_state_during_planning() {
    let root = std::env::temp_dir().join(format!("nexus-import-red-{}", std::process::id()));
    let export = root.join("export");
    let state = root.join("state");
    fs::create_dir_all(&export).unwrap();
    fs::write(export.join("serve_registry.json"), "{}").unwrap();
    fs::write(export.join("active_model.json"), "{}").unwrap();
    fs::write(export.join("download_jobs.json"), "[]").unwrap();
    let result = plan(&export, &state, u64::MAX, 8);
    assert!(result.is_ok());
    assert!(
        !state.exists(),
        "planning must not adopt or create the destination"
    );
    let planned = result.unwrap();
    assert!(nexus_desktop::core::cookbook::import::apply(planned).is_ok());
    assert!(state.join("import-manifest.json").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn low_space_is_rejected_without_creating_destination() {
    let root = std::env::temp_dir().join(format!("nexus-import-space-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let error = plan(&root, &root.join("state"), 0, 8).unwrap_err();
    assert!(matches!(error, ImportError::LowSpace));
    assert!(!root.join("state").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn completed_import_is_noop_even_if_active_selection_changes() {
    let root = std::env::temp_dir().join(format!("nexus-import-repeat-{}", std::process::id()));
    let export = root.join("export");
    let state = root.join("state");
    fs::create_dir_all(&export).unwrap();
    fs::write(export.join("serve_registry.json"), "{}").unwrap();
    fs::write(export.join("active_model.json"), "{}").unwrap();
    fs::write(export.join("download_jobs.json"), "[]").unwrap();
    let first = plan(&export, &state, u64::MAX, 8).unwrap();
    apply(first).unwrap();
    fs::write(state.join("active_model.json"), r#"{"name":"user-choice"}"#).unwrap();
    let repeated = plan(&export, &state, u64::MAX, 8).unwrap();
    assert!(apply(repeated).unwrap().already_imported);
    assert_eq!(
        fs::read_to_string(state.join("active_model.json")).unwrap(),
        r#"{"name":"user-choice"}"#
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn conflicting_manifest_is_rejected_without_modification() {
    let root = std::env::temp_dir().join(format!("nexus-import-conflict-{}", std::process::id()));
    let export = root.join("export");
    let state = root.join("state");
    fs::create_dir_all(&export).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::write(export.join("serve_registry.json"), "{}").unwrap();
    fs::write(export.join("active_model.json"), "{}").unwrap();
    fs::write(export.join("download_jobs.json"), "[]").unwrap();
    fs::write(state.join("import-manifest.json"), "{}").unwrap();
    fs::write(state.join("sentinel"), "preserve").unwrap();
    let planned = plan(&export, &state, u64::MAX, 8).unwrap();
    assert_eq!(apply(planned).unwrap_err(), ImportError::Conflict);
    assert_eq!(
        fs::read_to_string(state.join("sentinel")).unwrap(),
        "preserve"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cli_runtime_destination_roundtrips_under_isolated_localappdata() {
    let temp = TestDir::new();
    let export = empty_export(temp.path());
    let local = temp.path().join("isolated-localappdata");
    let runtime = temp.path().join("runtime");
    fs::create_dir(&local).unwrap();
    fs::create_dir(&runtime).unwrap();
    let args = [
        "--export-dir",
        export.to_str().unwrap(),
        "--runtime-folder",
        runtime.to_str().unwrap(),
        "--floor-gib",
        "0",
    ];
    let first = run_cli(&args, &local);
    assert!(
        first.status.success(),
        "CLI failed with code {:?}",
        first.status.code()
    );
    let id = nexus_desktop::core::cookbook::paths::project_id(&runtime).unwrap();
    let state = local.join("Nexus AI").join("Cookbook").join(id);
    assert!(state.join("runtime-folder.txt").is_file());
    assert!(state.join("import-manifest.json").is_file());
    fs::write(
        state.join("active_model.json"),
        r#"{"name":"changed-by-user"}"#,
    )
    .unwrap();
    let second = run_cli(&args, &local);
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stdout).contains("already_imported=true"));
    assert_eq!(
        fs::read_to_string(state.join("active_model.json")).unwrap(),
        r#"{"name":"changed-by-user"}"#
    );
}

#[test]
fn cli_test_state_directory_is_debug_test_only_and_strict() {
    let temp = TestDir::new();
    let export = empty_export(temp.path());
    let local = temp.path().join("isolated-localappdata");
    let state = temp.path().join("state");
    fs::create_dir(&local).unwrap();
    let success = run_cli(
        &[
            "--export-dir",
            export.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--floor-gib",
            "0",
        ],
        &local,
    );
    assert!(success.status.success());
    let duplicate = run_cli(
        &[
            "--export-dir",
            export.to_str().unwrap(),
            "--export-dir",
            export.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ],
        &local,
    );
    assert_eq!(duplicate.status.code(), Some(2));
    let unknown = run_cli(
        &[
            "--export-dir",
            export.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--powershell",
        ],
        &local,
    );
    assert_eq!(unknown.status.code(), Some(2));
    let low_space = run_cli(
        &[
            "--export-dir",
            export.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--floor-gib",
            "99",
        ],
        &local,
    );
    assert_eq!(low_space.status.code(), Some(4));

    let conflict_state = temp.path().join("conflict-state");
    fs::create_dir(&conflict_state).unwrap();
    fs::write(conflict_state.join("user-data"), b"keep").unwrap();
    let conflict = run_cli(
        &[
            "--export-dir",
            export.to_str().unwrap(),
            "--state-dir",
            conflict_state.to_str().unwrap(),
            "--floor-gib",
            "0",
        ],
        &local,
    );
    assert_eq!(conflict.status.code(), Some(3));
    assert_eq!(fs::read(conflict_state.join("user-data")).unwrap(), b"keep");
}
