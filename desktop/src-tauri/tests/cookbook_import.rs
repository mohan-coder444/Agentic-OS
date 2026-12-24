use std::fs;

use nexus_desktop::core::cookbook::import::{ImportError, apply, plan};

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
