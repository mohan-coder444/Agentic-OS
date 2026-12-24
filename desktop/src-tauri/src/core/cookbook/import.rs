//! One-time, offline import of the legacy Cookbook state.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy)]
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

pub fn free_space_for(path: &Path) -> u64 {
    super::downloads::disk_free(path)
}

const GIB: u64 = 1024 * 1024 * 1024;
const ORPHAN_ERROR: &str = "interrupted (service restarted?) — safe to retry, partial files resume";
const JOB_FIELDS: &[&str] = &[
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
];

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
    manifest: Value,
    owner: String,
    reserve_bytes: u64,
    resume_stage: bool,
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
    plan_with_pins(export_dir, state_dir, free_bytes, floor, None, &PINS)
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
    let plan = plan_with_pins(export_dir, &root, free_bytes, floor, Some(marker), &PINS)?;
    Ok((plan, id))
}

fn plan_with_pins(
    export_dir: &Path,
    state_dir: &Path,
    free_bytes: u64,
    floor: u64,
    marker: Option<String>,
    pins: &Pins,
) -> Result<ImportPlan, ImportError> {
    let reserve_bytes = floor.checked_mul(GIB).ok_or(ImportError::LowSpace)?;
    if free_bytes < reserve_bytes {
        return Err(ImportError::LowSpace);
    }
    require_directory(export_dir)?;
    refuse_links(state_dir)?;
    let registry_path = export_dir.join("serve_registry.json");
    let active_path = export_dir.join("active_model.json");
    let jobs_path = export_dir.join("download_jobs.json");
    let registry_input = read_json(&registry_path)?;
    let active_input = read_json(&active_path)?;
    let jobs_input = read_json(&jobs_path)?;
    if !registry_input.is_object() || !active_input.is_object() || !jobs_input.is_array() {
        return Err(ImportError::Invalid);
    }
    let mut registry = filter_registry(&registry_input)?;
    let active = filter_active(&active_input)?;
    let mut jobs = filter_jobs(&jobs_input)?;
    let blob_dir = export_dir.join("blobs");
    refuse_links(&blob_dir)?;
    if blob_dir.exists() {
        require_directory(&blob_dir)?;
    }
    let blob_path = blob_dir.join("qwen.gguf");
    let blob = match fs::symlink_metadata(&blob_path) {
        Ok(meta) if meta.file_type().is_file() && !is_link(&meta) => {
            verify_blob(&blob_path, pins.qwen_len, pins.qwen_sha256)?;
            Some(blob_path)
        }
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && registry_input.as_object().is_some_and(Map::is_empty)
                && (active_input.as_object().is_some_and(Map::is_empty)
                    || active_input.get("name").is_some_and(Value::is_null))
                && jobs_input.as_array().is_some_and(Vec::is_empty) =>
        {
            None
        }
        _ => return Err(ImportError::Invalid),
    };
    if blob.is_none() && !registry_input.as_object().is_some_and(Map::is_empty) {
        return Err(ImportError::Invalid);
    }
    if let Some(entry) = registry
        .as_object_mut()
        .and_then(|map| map.get_mut("cb-qwen2.5-0.5b-instruct-q4-0"))
    {
        if let Some(object) = entry.as_object_mut() {
            object.insert(
                "local_sha256".into(),
                Value::String(pins.qwen_sha256.into()),
            );
        }
    }
    let rows = jobs.as_array_mut().ok_or(ImportError::Invalid)?;
    if rows.len() > 50 {
        rows.truncate(50);
    }
    let required = reserve_bytes.saturating_add(blob.as_ref().map_or(0, |_| pins.qwen_len));
    if free_bytes < required {
        return Err(ImportError::LowSpace);
    }
    let parent = state_dir.parent().ok_or(ImportError::Invalid)?;
    refuse_links(parent)?;
    let identity = destination_identity(state_dir)?;
    let staging_dir = parent.join(format!(".nexus-cookbook-import-{identity}"));
    let owner = format!("nexus-cookbook-import-v1:{identity}");
    let mut staged_files = Map::new();
    for (name, value) in [
        ("serve_registry.json", &registry),
        ("active_model.json", &active),
        ("download_jobs.json", &jobs),
    ] {
        let bytes = serde_json::to_vec_pretty(value).map_err(|_| ImportError::Invalid)?;
        staged_files.insert(name.into(), Value::String(sha256(&bytes)));
    }
    if let Some(marker) = &marker {
        staged_files.insert(
            "runtime-folder.txt".into(),
            Value::String(sha256(marker.as_bytes())),
        );
    }
    if blob.is_some() {
        staged_files.insert(
            format!(
                "downloads/Qwen--Qwen2.5-0.5B-Instruct-GGUF/{}",
                pins.qwen_file
            ),
            Value::String(pins.qwen_sha256.into()),
        );
    }
    let source_sha256 = source_fingerprint(
        &[&registry_input, &active_input, &jobs_input],
        pins,
        blob.is_some(),
    )?;
    let manifest = json!({
        "version": 1,
        "source_sha256": source_sha256,
        "pins": {
            "repo": pins.qwen_repo,
            "file": pins.qwen_file,
            "length": pins.qwen_len,
            "sha256": pins.qwen_sha256,
        },
        "files": staged_files,
        "counts": {
            "registry": registry.as_object().map_or(0, Map::len),
            "jobs": jobs.as_array().map_or(0, Vec::len),
            "blob": usize::from(blob.is_some()),
        },
        "runtime_marker_sha256": marker.as_ref().map(|value| sha256(value.as_bytes())),
    });
    let resume_stage = inspect_pending_stage(&staging_dir, &owner, &manifest)?;
    Ok(ImportPlan {
        state_dir: state_dir.to_path_buf(),
        staging_dir,
        registry,
        active,
        jobs,
        blob,
        marker,
        manifest,
        owner,
        reserve_bytes,
        resume_stage,
    })
}

pub fn apply(plan: ImportPlan) -> Result<ImportReport, ImportError> {
    let path = plan
        .state_dir
        .parent()
        .ok_or(ImportError::Invalid)?
        .to_path_buf();
    apply_with(
        plan,
        || super::downloads::disk_free(&path),
        FaultPoint::None,
    )
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultPoint {
    None,
    BeforePublish,
}

#[cfg(not(test))]
#[derive(Clone, Copy)]
enum FaultPoint {
    None,
}

fn apply_with(
    plan: ImportPlan,
    mut free_space: impl FnMut() -> u64,
    fault: FaultPoint,
) -> Result<ImportReport, ImportError> {
    refuse_links(&plan.state_dir)?;
    if plan.state_dir.exists() {
        require_directory(&plan.state_dir)?;
        let manifest_path = plan.state_dir.join("import-manifest.json");
        let found = read_json(&manifest_path).map_err(|_| ImportError::Conflict)?;
        if found == plan.manifest {
            return Ok(ImportReport {
                already_imported: true,
                jobs: plan.jobs.as_array().map_or(0, Vec::len),
                registry_entries: plan.registry.as_object().map_or(0, Map::len),
            });
        }
        return Err(ImportError::Conflict);
    }
    let blob_len = plan.blob.as_ref().map_or(0, |_| {
        plan.manifest["pins"]["length"].as_u64().unwrap_or(u64::MAX)
    });
    if free_space() < plan.reserve_bytes.saturating_add(blob_len) {
        return Err(ImportError::LowSpace);
    }
    let parent = plan.state_dir.parent().ok_or(ImportError::Invalid)?;
    refuse_links(parent)?;
    fs::create_dir_all(parent).map_err(|_| ImportError::Io)?;
    refuse_links(parent)?;
    if !plan.resume_stage {
        if plan.staging_dir.exists() {
            remove_owned_stage(&plan.staging_dir, &plan.owner, &plan.manifest)?;
        }
        refuse_links(&plan.staging_dir)?;
        fs::create_dir(&plan.staging_dir).map_err(|_| ImportError::Io)?;
        write_sync(
            &plan.staging_dir.join(".nexus-import-owner"),
            plan.owner.as_bytes(),
        )?;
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
            let dest = plan.staging_dir.join(
                plan.manifest["files"]
                    .as_object()
                    .and_then(|files| files.keys().find(|name| name.starts_with("downloads/")))
                    .ok_or(ImportError::Invalid)?,
            );
            let parent = dest.parent().ok_or(ImportError::Invalid)?;
            refuse_links(parent)?;
            fs::create_dir_all(parent).map_err(|_| ImportError::Io)?;
            copy_verified(
                source,
                &dest,
                plan.manifest["pins"]["length"]
                    .as_u64()
                    .ok_or(ImportError::Invalid)?,
                plan.manifest["pins"]["sha256"]
                    .as_str()
                    .ok_or(ImportError::Invalid)?,
                plan.reserve_bytes,
                &mut free_space,
            )?;
        }
        let manifest_bytes =
            serde_json::to_vec_pretty(&plan.manifest).map_err(|_| ImportError::Invalid)?;
        write_sync(
            &plan.staging_dir.join("import-manifest.json"),
            &manifest_bytes,
        )?;
    }
    if !stage_matches(&plan.staging_dir, &plan.owner, &plan.manifest)? {
        return Err(ImportError::Conflict);
    }
    if fault_is_before_publish(fault) {
        return Err(ImportError::Io);
    }
    if free_space() < plan.reserve_bytes {
        return Err(ImportError::LowSpace);
    }
    let parent = plan.state_dir.parent().ok_or(ImportError::Invalid)?;
    refuse_links(parent)?;
    refuse_links(&plan.state_dir)?;
    fs::rename(&plan.staging_dir, &plan.state_dir).map_err(|_| ImportError::Conflict)?;
    Ok(ImportReport {
        already_imported: false,
        jobs: plan.jobs.as_array().map_or(0, Vec::len),
        registry_entries: plan.registry.as_object().map_or(0, Map::len),
    })
}

fn fault_is_before_publish(fault: FaultPoint) -> bool {
    #[cfg(test)]
    {
        fault == FaultPoint::BeforePublish
    }
    #[cfg(not(test))]
    {
        let _ = fault;
        false
    }
}

fn filter_registry(input: &Value) -> Result<Value, ImportError> {
    let source = input.as_object().ok_or(ImportError::Invalid)?;
    let mut registry = Map::new();
    for (name, value) in source {
        let object = value.as_object().ok_or(ImportError::Invalid)?;
        let mut entry = Map::new();
        for field in [
            "repo_id",
            "gguf",
            "size_bytes",
            "blob_digest",
            "local_sha256",
        ] {
            if let Some(value) = object.get(field) {
                entry.insert(field.into(), value.clone());
            }
        }
        if let Some(config) = object.get("config") {
            let config = config.as_object().ok_or(ImportError::Invalid)?;
            let mut output = Map::new();
            for field in ["backend", "port", "options"] {
                if let Some(value) = config.get(field) {
                    output.insert(field.into(), value.clone());
                }
            }
            entry.insert("config".into(), Value::Object(output));
        }
        registry.insert(name.clone(), Value::Object(entry));
    }
    Ok(Value::Object(registry))
}

fn filter_active(input: &Value) -> Result<Value, ImportError> {
    let object = input.as_object().ok_or(ImportError::Invalid)?;
    let name = match object.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(Value::String(name.clone())),
        _ => return Err(ImportError::Invalid),
    };
    let mut active = Map::new();
    if let Some(name) = name {
        active.insert("name".into(), name);
    }
    Ok(Value::Object(active))
}

fn filter_jobs(input: &Value) -> Result<Value, ImportError> {
    let rows = input.as_array().ok_or(ImportError::Invalid)?;
    let mut output = Vec::with_capacity(rows.len().min(50));
    for row in rows {
        let source = row.as_object().ok_or(ImportError::Invalid)?;
        let mut job = Map::new();
        for field in JOB_FIELDS {
            if let Some(value) = source.get(*field) {
                job.insert((*field).into(), value.clone());
            }
        }
        let status = job
            .get("status")
            .and_then(Value::as_str)
            .ok_or(ImportError::Invalid)?;
        if !matches!(status, "done" | "error" | "cancelled") {
            job.insert("status".into(), Value::String("error".into()));
            job.insert("error".into(), Value::String(ORPHAN_ERROR.into()));
        } else if let Some(Value::String(error)) = job.get("error") {
            job.insert("error".into(), Value::String(sanitize(error)));
        } else if job.contains_key("error") {
            job.insert("error".into(), Value::Null);
        }
        if source.contains_key("path") {
            job.insert("path".into(), Value::Null);
        }
        output.push(Value::Object(job));
        if output.len() == 50 {
            break;
        }
    }
    Ok(Value::Array(output))
}

fn is_foreign_path(value: &str) -> bool {
    value.starts_with('/')
        || value.starts_with('\\')
        || value.starts_with('~')
        || value.as_bytes().get(1).is_some_and(|colon| *colon == b':')
            && value.as_bytes()[0].is_ascii_alphabetic()
}

fn inspect_pending_stage(stage: &Path, owner: &str, manifest: &Value) -> Result<bool, ImportError> {
    match fs::symlink_metadata(stage) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ImportError::Io),
        Ok(meta) if is_link(&meta) || !meta.is_dir() => Err(ImportError::Conflict),
        Ok(_) => {
            refuse_links(stage)?;
            let marker = stage.join(".nexus-import-owner");
            if read_text(&marker).as_deref() != Ok(owner) {
                return Err(ImportError::Conflict);
            }
            Ok(stage_matches(stage, owner, manifest)?)
        }
    }
}

fn stage_matches(stage: &Path, owner: &str, manifest: &Value) -> Result<bool, ImportError> {
    refuse_links(stage)?;
    if read_text(&stage.join(".nexus-import-owner")).as_deref() != Ok(owner) {
        return Ok(false);
    }
    let Some(files) = manifest["files"].as_object() else {
        return Ok(false);
    };
    for (relative, expected) in files {
        let path = safe_child(stage, relative)?;
        let expected = expected.as_str().ok_or(ImportError::Invalid)?;
        refuse_links(&path)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => return Ok(false),
        };
        if !metadata.file_type().is_file() {
            return Ok(false);
        }
        let found = match File::open(&path).and_then(|mut file| hash_reader(&mut file)) {
            Ok(digest) => digest,
            Err(_) => return Ok(false),
        };
        if found != expected {
            return Ok(false);
        }
    }
    let found_manifest = read_json(&stage.join("import-manifest.json"));
    if found_manifest.as_ref() != Ok(manifest) {
        return Ok(false);
    }
    let mut expected_paths = files.keys().cloned().collect::<BTreeSet<_>>();
    expected_paths.insert(".nexus-import-owner".into());
    expected_paths.insert("import-manifest.json".into());
    let found_paths = relative_files(stage)?;
    Ok(found_paths == expected_paths)
}

fn relative_files(root: &Path) -> Result<BTreeSet<String>, ImportError> {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeSet<String>) -> Result<(), ImportError> {
        for entry in fs::read_dir(dir).map_err(|_| ImportError::Io)? {
            let entry = entry.map_err(|_| ImportError::Io)?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| ImportError::Io)?;
            if is_link(&meta) {
                return Err(ImportError::Invalid);
            }
            if meta.is_dir() {
                walk(root, &path, files)?;
            } else if meta.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|_| ImportError::Invalid)?
                    .to_string_lossy()
                    .replace('\\', "/");
                files.insert(relative);
            } else {
                return Err(ImportError::Invalid);
            }
        }
        Ok(())
    }
    let mut files = BTreeSet::new();
    walk(root, root, &mut files)?;
    Ok(files)
}

fn remove_owned_stage(stage: &Path, owner: &str, manifest: &Value) -> Result<(), ImportError> {
    if !stage.exists() {
        return Ok(());
    }
    refuse_links(stage)?;
    if read_text(&stage.join(".nexus-import-owner")).as_deref() != Ok(owner) {
        return Err(ImportError::Conflict);
    }
    let Some(files) = manifest["files"].as_object() else {
        return Err(ImportError::Invalid);
    };
    let mut allowed = files.keys().cloned().collect::<BTreeSet<_>>();
    allowed.insert(".nexus-import-owner".into());
    allowed.insert("import-manifest.json".into());
    if relative_files(stage)?
        .iter()
        .any(|path| !allowed.contains(path))
    {
        return Err(ImportError::Conflict);
    }
    fs::remove_dir_all(stage).map_err(|_| ImportError::Io)
}

fn safe_child(root: &Path, relative: &str) -> Result<PathBuf, ImportError> {
    let mut path = root.to_path_buf();
    for part in Path::new(relative).components() {
        match part {
            std::path::Component::Normal(value) => {
                path.push(value);
                refuse_links(&path)?;
            }
            _ => return Err(ImportError::Invalid),
        }
    }
    Ok(path)
}

fn destination_identity(path: &Path) -> Result<String, ImportError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| ImportError::Io)?
            .join(path)
    };
    Ok(sha256(
        absolute
            .to_string_lossy()
            .to_lowercase()
            .replace('\\', "/")
            .as_bytes(),
    ))
}

fn source_fingerprint(
    values: &[&Value],
    pins: &Pins,
    has_blob: bool,
) -> Result<String, ImportError> {
    let mut hash = Sha256::new();
    for value in values {
        let bytes = serde_json::to_vec(value).map_err(|_| ImportError::Invalid)?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    hash.update(pins.qwen_repo.as_bytes());
    hash.update(pins.qwen_file.as_bytes());
    hash.update(pins.qwen_len.to_le_bytes());
    hash.update(pins.qwen_sha256.as_bytes());
    hash.update([u8::from(has_blob)]);
    Ok(format!("{:x}", hash.finalize()))
}

fn copy_verified(
    source: &Path,
    destination: &Path,
    length: u64,
    digest: &str,
    reserve: u64,
    free_space: &mut impl FnMut() -> u64,
) -> Result<(), ImportError> {
    refuse_links(source)?;
    refuse_links(destination)?;
    verify_blob(source, length, digest)?;
    let mut input = File::open(source).map_err(|_| ImportError::Io)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|_| ImportError::Io)?;
    let mut hash = Sha256::new();
    let mut copied = 0u64;
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let count = input.read(&mut buffer).map_err(|_| ImportError::Io)?;
        if count == 0 {
            break;
        }
        let remaining = length.saturating_sub(copied);
        if free_space() < reserve.saturating_add(remaining) {
            return Err(ImportError::LowSpace);
        }
        output
            .write_all(&buffer[..count])
            .map_err(|_| ImportError::Io)?;
        hash.update(&buffer[..count]);
        copied = copied.saturating_add(count as u64);
        if free_space() < reserve {
            return Err(ImportError::LowSpace);
        }
    }
    output.sync_all().map_err(|_| ImportError::Io)?;
    if copied != length || format!("{:x}", hash.finalize()) != digest {
        return Err(ImportError::Invalid);
    }
    Ok(())
}

fn read_json(path: &Path) -> Result<Value, ImportError> {
    refuse_links(path)?;
    let meta = fs::symlink_metadata(path).map_err(|_| ImportError::Invalid)?;
    if is_link(&meta) || !meta.file_type().is_file() {
        return Err(ImportError::Invalid);
    }
    serde_json::from_slice(&fs::read(path).map_err(|_| ImportError::Invalid)?)
        .map_err(|_| ImportError::Invalid)
}
fn read_text(path: &Path) -> Result<String, ImportError> {
    refuse_links(path)?;
    let meta = fs::symlink_metadata(path).map_err(|_| ImportError::Invalid)?;
    if is_link(&meta) || !meta.file_type().is_file() {
        return Err(ImportError::Invalid);
    }
    fs::read_to_string(path).map_err(|_| ImportError::Invalid)
}
fn require_directory(path: &Path) -> Result<(), ImportError> {
    refuse_links(path)?;
    let metadata = fs::metadata(path).map_err(|_| ImportError::Invalid)?;
    if !metadata.is_dir() {
        return Err(ImportError::Invalid);
    }
    Ok(())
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
        match fs::symlink_metadata(&current) {
            Ok(meta) if is_link(&meta) => return Err(ImportError::Invalid),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(ImportError::Io),
        }
    }
    Ok(())
}
fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn hash_reader(reader: &mut impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn sanitize(message: &str) -> String {
    // Unquoted paths can span multiple words. Redacting single tokens leaks
    // pieces of usernames and filenames, so omit the whole diagnostic.
    let clean = message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    if clean.contains(['/', '\\'])
        || clean
            .split_whitespace()
            .any(|word| is_foreign_path(word.trim_matches(|c: char| ",;()[]{}\"'".contains(c))))
    {
        return "[path omitted]".to_owned();
    }
    clean.chars().take(500).collect()
}
fn verify_blob(path: &Path, length: u64, digest: &str) -> Result<(), ImportError> {
    refuse_links(path)?;
    let meta = fs::symlink_metadata(path).map_err(|_| ImportError::Invalid)?;
    if is_link(&meta) || !meta.file_type().is_file() || meta.len() != length {
        return Err(ImportError::Invalid);
    }
    let mut file = File::open(path).map_err(|_| ImportError::Invalid)?;
    if hash_reader(&mut file).map_err(|_| ImportError::Invalid)? != digest {
        return Err(ImportError::Invalid);
    }
    Ok(())
}
fn write_sync(path: &Path, bytes: &[u8]) -> Result<(), ImportError> {
    refuse_links(path)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| ImportError::Io)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| ImportError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            loop {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("nexus-import-unit-{}-{id}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create test directory: {error}"),
                }
            }
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture(export: &Path, blob: Option<&[u8]>) -> Pins {
        fs::create_dir_all(export.join("blobs")).unwrap();
        fs::write(
            export.join("serve_registry.json"),
            r#"{"cb-qwen2.5-0.5b-instruct-q4-0":{"repo_id":"Qwen/Qwen2.5-0.5B-Instruct-GGUF","gguf":"qwen.gguf","size_bytes":4,"blob_digest":"sha256:ollama","config":{"backend":"ollama","port":11434,"options":{"temperature":0.2}},"ignored":"drop"}}"#,
        )
        .unwrap();
        fs::write(
            export.join("active_model.json"),
            r#"{"name":"cb-qwen","ignored":true}"#,
        )
        .unwrap();
        fs::write(
            export.join("download_jobs.json"),
            r#"[{"job_id":"j-done","repo_id":"Qwen/demo","status":"done","kind":"download","error":"failed at /app/data/private: noisy","path":"/app/data/downloads/Qwen--demo/file.gguf","bytes_done":4,"bytes_total":4,"elapsed_s":1,"unknown":"drop"},{"job_id":"j-live","repo_id":"Qwen/demo","status":"downloading","kind":"download","error":"/app/data/private: noisy","path":"C:\\Users\\me\\model.gguf","bytes_done":2,"bytes_total":4}]"#,
        )
        .unwrap();
        if let Some(bytes) = blob {
            fs::write(export.join("blobs/qwen.gguf"), bytes).unwrap();
        }
        pins_for(blob.unwrap_or_default())
    }

    fn pins_for(bytes: &[u8]) -> Pins {
        let digest = format!("{:x}", Sha256::digest(bytes));
        // This helper owns leaked strings only for the lifetime of the test
        // process; production pins remain immutable static constants.
        Pins {
            qwen_repo: Box::leak(
                "Qwen/Qwen2.5-0.5B-Instruct-GGUF"
                    .to_owned()
                    .into_boxed_str(),
            ),
            qwen_file: Box::leak(
                "qwen2.5-0.5b-instruct-q4_0.gguf"
                    .to_owned()
                    .into_boxed_str(),
            ),
            qwen_len: bytes.len() as u64,
            qwen_sha256: Box::leak(digest.into_boxed_str()),
        }
    }

    struct RecordingReader {
        inner: std::io::Cursor<Vec<u8>>,
        largest_request: usize,
        reads: usize,
    }

    impl Read for RecordingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.largest_request = self.largest_request.max(buffer.len());
            self.reads += 1;
            self.inner.read(buffer)
        }
    }

    #[test]
    fn copy_verified_fits_a_small_thread_stack() {
        let temp = TempDir::new();
        let source = temp.path().join("source.bin");
        let destination = temp.path().join("destination.bin");
        let bytes = vec![0x5c; 2 * 1024 * 1024 + 3];
        fs::write(&source, &bytes).unwrap();
        let digest = sha256(&bytes);
        let length = bytes.len() as u64;
        let (from, to) = (source.clone(), destination.clone());
        let result = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || copy_verified(&from, &to, length, &digest, 0, &mut || u64::MAX))
            .unwrap()
            .join()
            .unwrap();
        assert!(result.is_ok());
        assert_eq!(fs::read(&destination).unwrap(), bytes);
    }

    #[test]
    fn stage_hash_reads_in_bounded_chunks_and_detects_corruption() {
        let bytes = vec![0x5a; 3 * 64 * 1024 + 17];
        let mut reader = RecordingReader {
            inner: std::io::Cursor::new(bytes.clone()),
            largest_request: 0,
            reads: 0,
        };

        assert_eq!(hash_reader(&mut reader).unwrap(), sha256(&bytes));
        assert!(reader.reads > 1);
        assert!(reader.largest_request <= 64 * 1024);

        let temp = TempDir::new();
        let stage = temp.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let owner = "test-owner";
        fs::write(stage.join(".nexus-import-owner"), owner).unwrap();
        let blob = stage.join("blob.bin");
        fs::write(&blob, &bytes).unwrap();
        let manifest = json!({"files":{"blob.bin":sha256(&bytes)}});
        fs::write(
            stage.join("import-manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(stage_matches(&stage, owner, &manifest).unwrap());

        fs::write(&blob, vec![0x5b; bytes.len()]).unwrap();
        assert!(!stage_matches(&stage, owner, &manifest).unwrap());
    }

    #[test]
    fn preserves_legacy_done_and_known_fields_only() {
        let temp = TempDir::new();
        let export = temp.path().join("export");
        let state = temp.path().join("state");
        let pins = fixture(&export, Some(b"tiny"));
        let plan = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();

        assert_eq!(plan.jobs[0]["status"], "done");
        assert_eq!(plan.jobs[0]["path"], Value::Null);
        assert_eq!(plan.jobs[0].as_object().unwrap().len(), 9);
        assert_eq!(plan.jobs[0]["error"], "[path omitted]");
        assert_eq!(plan.jobs[1]["status"], "error");
        assert_eq!(plan.jobs[1]["error"], ORPHAN_ERROR);
        assert_eq!(plan.jobs[1]["path"], Value::Null);
        assert_eq!(plan.active, json!({"name":"cb-qwen"}));
        assert_eq!(
            plan.registry["cb-qwen2.5-0.5b-instruct-q4-0"]["blob_digest"],
            "sha256:ollama"
        );
        assert_eq!(
            plan.registry["cb-qwen2.5-0.5b-instruct-q4-0"]["config"]["options"]["temperature"],
            0.2
        );
        assert_eq!(
            plan.registry["cb-qwen2.5-0.5b-instruct-q4-0"]["ignored"],
            Value::Null
        );
        assert!(is_foreign_path(r"\\server\share\model.gguf"));
        assert!(is_foreign_path(r"\Users\someone\model.gguf"));
        assert!(is_foreign_path("~/model.gguf"));
    }

    #[test]
    fn clears_every_legacy_job_path_but_preserves_missing_path() {
        let jobs = filter_jobs(&json!([
            {"status":"done","path":"models/cache/model.gguf"},
            {"status":"done"}
        ]))
        .unwrap();

        assert_eq!(jobs[0]["path"], Value::Null);
        assert!(jobs[1].get("path").is_none());
    }

    #[test]
    fn sanitizes_path_containing_messages_and_keeps_plain_messages() {
        for message in [
            "failed at models/private/file.gguf, ~/cache/file ~alice/work/file; keep this note",
            r"failed at C:\Users\First Last\secret.gguf",
            r"failed at C:\Program Files\User Data\private file.gguf",
            r#"could not read "/home/First Last/private file.gguf" please retry"#,
            "failed at /home/First Last/private file.gguf: permission denied",
            "failed at C:private-file.gguf",
        ] {
            assert_eq!(sanitize(message), "[path omitted]");
        }
        assert_eq!(sanitize("access\n denied"), "access denied");
        assert_eq!(sanitize(&"a".repeat(501)).len(), 500);
    }

    #[test]
    fn nulls_nonstring_terminal_job_errors() {
        let jobs = filter_jobs(&json!([
            {"status":"done","error":{"path":"/private/model.gguf"}},
            {"status":"done"}
        ]))
        .unwrap();
        assert_eq!(jobs[0]["error"], Value::Null);
        assert!(jobs[1].get("error").is_none());
    }

    #[test]
    fn invalid_owned_pending_stage_is_rebuilt_and_foreign_stage_is_refused() {
        let _temp = TempDir::new();
        let export = _temp.path().join("export");
        let state = _temp.path().join("state");
        let pins = fixture(&export, Some(b"tiny"));
        let plan = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();
        let stage = plan.staging_dir.clone();
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join(".nexus-import-owner"), &plan.owner).unwrap();
        fs::write(stage.join("serve_registry.json"), b"partial").unwrap();

        let resumed = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();
        assert!(!resumed.resume_stage);
        apply_with(resumed, || u64::MAX, FaultPoint::None).unwrap();
        assert!(state.join("import-manifest.json").is_file());
        assert!(!stage.exists());

        let other = _temp.path().join("other-state");
        let foreign = plan_with_pins(&export, &other, u64::MAX, 8, None, &pins).unwrap();
        fs::create_dir_all(&foreign.staging_dir).unwrap();
        fs::write(foreign.staging_dir.join("keep"), b"not ours").unwrap();
        assert_eq!(
            plan_with_pins(&export, &other, u64::MAX, 8, None, &pins).unwrap_err(),
            ImportError::Conflict
        );
        assert_eq!(
            fs::read(foreign.staging_dir.join("keep")).unwrap(),
            b"not ours"
        );

        let protected = _temp.path().join("protected-state");
        let protected_plan = plan_with_pins(&export, &protected, u64::MAX, 8, None, &pins).unwrap();
        fs::create_dir(&protected_plan.staging_dir).unwrap();
        fs::write(
            protected_plan.staging_dir.join(".nexus-import-owner"),
            &protected_plan.owner,
        )
        .unwrap();
        fs::write(protected_plan.staging_dir.join("keep"), b"user data").unwrap();
        let protected_plan = plan_with_pins(&export, &protected, u64::MAX, 8, None, &pins).unwrap();
        assert_eq!(
            apply_with(protected_plan, || u64::MAX, FaultPoint::None).unwrap_err(),
            ImportError::Conflict
        );
        assert_eq!(
            fs::read(
                _temp
                    .path()
                    .join(format!(
                        ".nexus-cookbook-import-{}",
                        destination_identity(&protected).unwrap()
                    ))
                    .join("keep")
            )
            .unwrap(),
            b"user data"
        );
    }

    #[test]
    fn injected_publish_fault_leaves_only_owned_pending_stage() {
        let temp = TempDir::new();
        let export = temp.path().join("export");
        let state = temp.path().join("state");
        let pins = fixture(&export, Some(b"tiny"));
        let plan = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();
        let stage = plan.staging_dir.clone();
        assert_eq!(
            apply_with(plan, || u64::MAX, FaultPoint::BeforePublish).unwrap_err(),
            ImportError::Io
        );
        assert!(!state.exists());
        assert!(stage.join(".nexus-import-owner").is_file());
        let retry = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();
        assert!(retry.resume_stage);
        apply_with(retry, || u64::MAX, FaultPoint::None).unwrap();
        assert!(state.join("import-manifest.json").is_file());
    }

    #[test]
    fn no_op_requires_complete_manifest_identity_but_not_mutable_user_state() {
        let temp = TempDir::new();
        let export = temp.path().join("export");
        let state = temp.path().join("state");
        let pins = fixture(&export, Some(b"tiny"));
        let plan = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();
        apply_with(plan, || u64::MAX, FaultPoint::None).unwrap();
        fs::write(state.join("active_model.json"), r#"{"name":"user-edited"}"#).unwrap();
        fs::remove_file(
            state
                .join("downloads/Qwen--Qwen2.5-0.5B-Instruct-GGUF/qwen2.5-0.5b-instruct-q4_0.gguf"),
        )
        .unwrap();
        let plan = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();
        assert!(
            apply_with(plan, || u64::MAX, FaultPoint::None)
                .unwrap()
                .already_imported
        );

        let manifest = state.join("import-manifest.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        value["counts"]["jobs"] = json!(999);
        fs::write(&manifest, serde_json::to_vec(&value).unwrap()).unwrap();
        let plan = plan_with_pins(&export, &state, u64::MAX, 8, None, &pins).unwrap();
        assert_eq!(
            apply_with(plan, || u64::MAX, FaultPoint::None).unwrap_err(),
            ImportError::Conflict
        );
    }

    #[test]
    fn low_space_is_checked_before_and_during_stream_copy() {
        let temp = TempDir::new();
        let export = temp.path().join("export");
        let state = temp.path().join("state");
        let pins = fixture(&export, Some(b"tiny"));
        assert_eq!(
            plan_with_pins(&export, &state, 8 * GIB + 3, 8, None, &pins).unwrap_err(),
            ImportError::LowSpace
        );
        let plan = plan_with_pins(&export, &state, 8 * GIB + 4, 8, None, &pins).unwrap();
        assert_eq!(
            apply_with(plan, || 8 * GIB + 3, FaultPoint::None).unwrap_err(),
            ImportError::LowSpace
        );
        assert!(!state.exists());
    }

    #[test]
    fn links_are_refused_at_export_state_and_stage_components() {
        #[cfg(unix)]
        let temp = TempDir::new();
        #[cfg(unix)]
        {
            let export = temp.path().join("export");
            let state = temp.path().join("state");
            let pins = fixture(&export, None);
            std::os::unix::fs::symlink(&export, temp.path().join("export-link")).unwrap();
            assert_eq!(
                plan_with_pins(
                    &temp.path().join("export-link"),
                    &state,
                    u64::MAX,
                    8,
                    None,
                    &pins
                )
                .unwrap_err(),
                ImportError::Invalid
            );
            std::os::unix::fs::symlink(&state, temp.path().join("state-link")).unwrap();
            assert_eq!(
                plan_with_pins(
                    &export,
                    &temp.path().join("state-link"),
                    u64::MAX,
                    8,
                    None,
                    &pins
                )
                .unwrap_err(),
                ImportError::Invalid
            );
        }
    }

    #[test]
    fn wrong_digest_and_empty_fresh_install_are_distinguished() {
        let temp = TempDir::new();
        let export = temp.path().join("export");
        let state = temp.path().join("state");
        let _pins = fixture(&export, Some(b"wrong"));
        let correct = pins_for(b"tiny");
        assert_eq!(
            plan_with_pins(&export, &state, u64::MAX, 8, None, &correct).unwrap_err(),
            ImportError::Invalid
        );
        let fresh = temp.path().join("fresh");
        fs::create_dir_all(fresh.join("blobs")).unwrap();
        fs::write(fresh.join("serve_registry.json"), "{}").unwrap();
        fs::write(fresh.join("active_model.json"), "{}").unwrap();
        fs::write(fresh.join("download_jobs.json"), "[]").unwrap();
        let empty_pins = pins_for(b"tiny");
        assert!(
            plan_with_pins(
                &fresh,
                &temp.path().join("empty-state"),
                u64::MAX,
                8,
                None,
                &empty_pins
            )
            .is_ok()
        );
    }

    #[test]
    fn job_history_is_capped_at_fifty_newest_rows() {
        let temp = TempDir::new();
        let export = temp.path().join("export");
        fs::create_dir_all(export.join("blobs")).unwrap();
        fs::write(export.join("blobs/qwen.gguf"), b"tiny").unwrap();
        fs::write(export.join("serve_registry.json"), "{}").unwrap();
        fs::write(export.join("active_model.json"), "{}").unwrap();
        let jobs = (0..55)
            .map(|index| json!({"job_id": format!("j-{index}"), "status":"done"}))
            .collect::<Vec<_>>();
        fs::write(
            export.join("download_jobs.json"),
            serde_json::to_vec(&jobs).unwrap(),
        )
        .unwrap();
        let plan = plan_with_pins(
            &export,
            &temp.path().join("state"),
            u64::MAX,
            8,
            None,
            &pins_for(b"tiny"),
        )
        .unwrap();
        assert_eq!(plan.jobs.as_array().unwrap().len(), 50);
        assert_eq!(plan.jobs[0]["job_id"], "j-0");
        assert_eq!(plan.jobs[49]["job_id"], "j-49");
    }
}
