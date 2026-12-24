//! One-time, offline import of the legacy Cookbook state.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub struct Pins {
    pub qwen_repo: &'static str,
    pub qwen_file: &'static str,
    pub qwen_len: u64,
    pub qwen_sha256: &'static str,
}

pub const PINS: Pins = Pins {
    qwen_repo: "Qwen/Qwen2.5-0.5B-Instruct-GGUF",
    qwen_file: "qwen2.5-0.5b-instruct-q4_0.gguf",
    qwen_len: 428730208,
    qwen_sha256: "7671c0c304e6ce5a7fc577bcb12aba01e2c155cc2efd29b2213c95b18edaf6ed",
};

#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    Invalid,
    LowSpace,
    Conflict,
    Io,
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "export or staged state is invalid",
            Self::LowSpace => "free space is below the configured floor",
            Self::Conflict => "destination conflicts with an existing import",
            Self::Io => "import could not be completed",
        })
    }
}

impl std::error::Error for ImportError {}

#[derive(Debug)]
pub struct ImportPlan {
    state_dir: PathBuf,
    staging_dir: PathBuf,
    registry: Value,
    active: Value,
    jobs: Value,
    blob: Option<PathBuf>,
    marker: Option<String>,
}

impl ImportPlan {
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }
}

#[derive(Debug)]
pub struct ImportReport {
    pub already_imported: bool,
    pub jobs: usize,
    pub registry_entries: usize,
}

pub fn plan(
    export_dir: &Path,
    state_dir: &Path,
    free_bytes: u64,
    floor: u64,
) -> Result<ImportPlan, ImportError> {
    plan_internal(export_dir, state_dir, free_bytes, floor, None)
}

pub fn plan_for_project(
    export_dir: &Path,
    local_app_data: &Path,
    runtime_folder: &Path,
    free_bytes: u64,
    floor: u64,
) -> Result<(ImportPlan, String), ImportError> {
    let (root, marker) = super::paths::project_root_and_marker(local_app_data, runtime_folder)
        .map_err(|_| ImportError::Invalid)?;
    let id = root
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_string();
    let plan = plan_internal(export_dir, &root, free_bytes, floor, Some(marker))?;
    Ok((plan, id))
}

fn plan_internal(
    export_dir: &Path,
    state_dir: &Path,
    free_bytes: u64,
    floor: u64,
    marker: Option<String>,
) -> Result<ImportPlan, ImportError> {
    if free_bytes < floor.saturating_mul(1024 * 1024 * 1024) {
        return Err(ImportError::LowSpace);
    }
    refuse_links(export_dir)?;
    refuse_links(state_dir)?;
    let registry_path = export_dir.join("serve_registry.json");
    let active_path = export_dir.join("active_model.json");
    let jobs_path = export_dir.join("download_jobs.json");
    let registry: Value = read_json(&registry_path)?;
    let mut active: Value = read_json(&active_path)?;
    let mut jobs: Value = read_json(&jobs_path)?;
    if !registry.is_object() || !active.is_object() || !jobs.is_array() {
        return Err(ImportError::Invalid);
    }
    let blob_path = export_dir.join("blobs/qwen.gguf");
    let blob = match fs::symlink_metadata(&blob_path) {
        Ok(meta) if meta.file_type().is_file() && !is_link(&meta) => {
            verify_blob(&blob_path, PINS.qwen_len, PINS.qwen_sha256)?;
            Some(blob_path)
        }
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && registry.as_object().is_some_and(Map::is_empty)
                && active.get("name").is_none_or(Value::is_null)
                && jobs.as_array().is_some_and(Vec::is_empty) =>
        {
            None
        }
        _ => return Err(ImportError::Invalid),
    };
    let reg = registry.as_object().ok_or(ImportError::Invalid)?;
    let mut out_registry = reg.clone();
    if let Some(entry) = out_registry.get_mut("cb-qwen2.5-0.5b-instruct-q4-0") {
        if let Some(object) = entry.as_object_mut() {
            object.insert(
                "local_sha256".into(),
                Value::String(PINS.qwen_sha256.into()),
            );
        }
    }
    active = json!({"name": active.get("name").and_then(Value::as_str)});
    let rows = jobs.as_array_mut().ok_or(ImportError::Invalid)?;
    for row in rows.iter_mut() {
        let obj = row.as_object_mut().ok_or(ImportError::Invalid)?;
        let status = obj.get("status").and_then(Value::as_str).unwrap_or("");
        if !matches!(status, "complete" | "completed" | "error" | "cancelled") {
            obj.insert("status".into(), Value::String("error".into()));
            obj.insert(
                "error".into(),
                Value::String("Interrupted during legacy import".into()),
            );
        }
        if let Some(path) = obj.get("path").and_then(Value::as_str).map(str::to_owned) {
            if path.starts_with('/') {
                obj.insert("path".into(), Value::Null);
            }
        }
        if let Some(error) = obj.get("error").and_then(Value::as_str).map(str::to_owned) {
            obj.insert("error".into(), Value::String(sanitize(&error)));
        }
    }
    if rows.len() > 50 {
        rows.truncate(50);
    }
    let parent = state_dir.parent().ok_or(ImportError::Invalid)?;
    let staging_dir = parent.join(format!(".cookbook-import-{}", std::process::id()));
    Ok(ImportPlan {
        state_dir: state_dir.to_path_buf(),
        staging_dir,
        registry: Value::Object(out_registry),
        active,
        jobs,
        blob,
        marker,
    })
}

pub fn apply(plan: ImportPlan) -> Result<ImportReport, ImportError> {
    let has_blob = plan.blob.is_some();
    if plan.state_dir.exists() {
        let manifest = plan.state_dir.join("import-manifest.json");
        if manifest.is_file()
            && fs::read(&manifest)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|value| {
                    value.get("version") == Some(&Value::from(1))
                        && value.get("pins").and_then(|v| v.get("sha256"))
                            == Some(&Value::String(PINS.qwen_sha256.into()))
                })
        {
            return Ok(ImportReport {
                already_imported: true,
                jobs: 0,
                registry_entries: 0,
            });
        }
        return Err(ImportError::Conflict);
    }
    refuse_links(&plan.state_dir)?;
    if plan.staging_dir.exists() {
        fs::remove_dir_all(&plan.staging_dir).map_err(|_| ImportError::Io)?;
    }
    fs::create_dir_all(&plan.staging_dir).map_err(|_| ImportError::Io)?;
    for (name, value) in [
        ("serve_registry.json", &plan.registry),
        ("active_model.json", &plan.active),
        ("download_jobs.json", &plan.jobs),
    ] {
        write_sync(
            &plan.staging_dir.join(name),
            &serde_json::to_vec_pretty(value).map_err(|_| ImportError::Invalid)?,
        )?;
    }
    if let Some(marker) = &plan.marker {
        write_sync(
            &plan.staging_dir.join("runtime-folder.txt"),
            marker.as_bytes(),
        )?;
    }
    if let Some(source) = &plan.blob {
        let dest = plan
            .staging_dir
            .join("downloads/Qwen--Qwen2.5-0.5B-Instruct-GGUF")
            .join(PINS.qwen_file);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|_| ImportError::Io)?;
        }
        let mut input = File::open(source).map_err(|_| ImportError::Io)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|_| ImportError::Io)?;
        io::copy(&mut input, &mut output).map_err(|_| ImportError::Io)?;
        output.sync_all().map_err(|_| ImportError::Io)?;
        verify_blob(&dest, PINS.qwen_len, PINS.qwen_sha256)?;
    }
    let manifest = json!({"version": 1, "pins": {"repo": PINS.qwen_repo, "file": PINS.qwen_file, "length": PINS.qwen_len, "sha256": PINS.qwen_sha256}, "files": if has_blob { 1 } else { 0 }, "registry_count": plan.registry.as_object().map_or(0, Map::len), "job_count": plan.jobs.as_array().map_or(0, Vec::len)});
    write_sync(
        &plan.staging_dir.join("import-manifest.json"),
        &serde_json::to_vec_pretty(&manifest).map_err(|_| ImportError::Invalid)?,
    )?;
    let parent = plan.state_dir.parent().ok_or(ImportError::Invalid)?;
    fs::create_dir_all(parent).map_err(|_| ImportError::Io)?;
    fs::rename(&plan.staging_dir, &plan.state_dir).map_err(|_| ImportError::Conflict)?;
    Ok(ImportReport {
        already_imported: false,
        jobs: plan.jobs.as_array().map_or(0, Vec::len),
        registry_entries: plan.registry.as_object().map_or(0, Map::len),
    })
}

fn read_json(path: &Path) -> Result<Value, ImportError> {
    let meta = fs::symlink_metadata(path).map_err(|_| ImportError::Invalid)?;
    if is_link(&meta) || !meta.file_type().is_file() {
        return Err(ImportError::Invalid);
    }
    serde_json::from_slice(&fs::read(path).map_err(|_| ImportError::Invalid)?)
        .map_err(|_| ImportError::Invalid)
}
fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x400 != 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}
fn refuse_links(path: &Path) -> Result<(), ImportError> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        if let Ok(meta) = fs::symlink_metadata(&current) {
            if is_link(&meta) {
                return Err(ImportError::Invalid);
            }
        }
    }
    Ok(())
}
fn verify_blob(path: &Path, length: u64, digest: &str) -> Result<(), ImportError> {
    let meta = fs::metadata(path).map_err(|_| ImportError::Invalid)?;
    if meta.len() != length {
        return Err(ImportError::Invalid);
    }
    let mut file = File::open(path).map_err(|_| ImportError::Invalid)?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|_| ImportError::Invalid)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if format!("{:x}", hash.finalize()) != digest {
        return Err(ImportError::Invalid);
    }
    Ok(())
}
fn write_sync(path: &Path, bytes: &[u8]) -> Result<(), ImportError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| ImportError::Io)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| ImportError::Io)
}
fn sanitize(message: &str) -> String {
    message
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace('\\', "/")
        .split_whitespace()
        .map(|word| {
            if word.starts_with('/') {
                "[path]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(500)
        .collect()
}
