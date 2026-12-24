// Ollama registration with collision safety: the registrar behind both
// auto-registration after a download and the explicit Run (`POST /serve`).
//
// RC3's `_register_gguf` hashed the file, uploaded the blob unless Ollama
// already held it, created the model and wrote the registry — unconditionally
// overwriting whatever a name already meant. This registrar keeps the happy
// path identical but proves identity before reuse, and never overwrites:
//
// - A live tag is adopted only when `/api/show`'s modelfile `FROM` line names
//   the verified `sha256:<hex>` of the managed file — never by name alone —
//   and only the registry's `local_sha256` proof makes a later run skip even
//   that check. A show failure or a different digest is a collision.
// - A base name with any sibling tag (`:7b`, `:latest` alongside others) is a
//   collision too: adding `:latest` would silently retarget short-name
//   selections other tools already resolved.
// - Auto registration collides outright. An explicit Run may instead register
//   under a deterministic suffixed name (`<base>-<digest[..6]>`), carrying
//   the collided entry's saved options, and a second collision at the
//   suffixed name is refused. The original registration and the active
//   selection are never touched.
//
// Each attempt (base, then suffixed) holds the one `model:<tag>:latest` key
// from the tags read through the create and the registry write, so two runs
// for one name serialize and the second reconciles instead of creating
// again. A create whose answer is lost therefore repairs on the next run:
// tags+show prove the model, and only the registry entry is written.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::BoxFut;
use super::downloads::{AutoRegister, JobHandle, RegisterError};
use super::ollama::{OllamaApi, OllamaError};
use super::routes::option_defaults;
use super::state::Store;

/// How an explicit Run differs from auto-registration: `Auto` collides where
/// `Explicit` may fall back to the digest-suffixed name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterMode {
    Auto,
    Explicit,
}

/// RC3's `_ollama_name` (`app.py:605`): `cb-<repo basename><quant>`, folded to
/// Ollama's name alphabet and capped at 60 characters.
pub fn ollama_name(repo_id: &str, gguf_name: &str) -> String {
    let mut short = repo_id.rsplit('/').next().unwrap_or(repo_id).to_lowercase();
    // `re.sub(r"[-_.]?gguf$", "", short)`: one optional separator goes too.
    if let Some(stripped) = short.strip_suffix("gguf") {
        let mut stripped = stripped.to_string();
        if stripped.ends_with(['-', '_', '.']) {
            stripped.pop();
        }
        short = stripped;
    }
    let marker = quant_marker(&gguf_name.to_lowercase());
    let quant = if marker.is_empty() {
        String::new()
    } else {
        format!("-{}", marker.replace('_', "-"))
    };
    // `_OLLAMA_NAME_RE.sub("-", ...)`: a run of invalid characters folds to
    // one dash, then the 60-char cap and the dash trim.
    let raw = format!("cb-{short}{quant}");
    let mut folded = String::with_capacity(raw.len());
    let mut invalid_run = false;
    for ch in raw.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            folded.push(ch);
            invalid_run = false;
        } else if !invalid_run {
            folded.push('-');
            invalid_run = true;
        }
    }
    let name: String = folded.chars().take(60).collect();
    let name = name.trim_matches('-');
    if name.is_empty() {
        let mut bytes = [0u8; 3];
        let suffix = if getrandom::fill(&mut bytes).is_ok() {
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        } else {
            "000000".to_string()
        };
        format!("cb-model-{suffix}")
    } else {
        name.to_string()
    }
}

/// The leftmost quantization marker in a lowercased GGUF file name:
/// `q\d[^.]*`, `iq\d[^.]*`, `bf16`, `f16` or `fp16` (Python's alternation).
fn quant_marker(lower: &str) -> String {
    let chars: Vec<char> = lower.chars().collect();
    let until_dot = |from: usize| -> String {
        chars[from..]
            .iter()
            .take_while(|ch| **ch != '.')
            .collect::<String>()
    };
    for i in 0..chars.len() {
        let rest: String = chars[i..].iter().collect();
        let hit = match chars[i] {
            'q' if chars.get(i + 1).is_some_and(char::is_ascii_digit) => Some(until_dot(i)),
            'i' if rest.starts_with("iq") && chars.get(i + 2).is_some_and(char::is_ascii_digit) => {
                Some(until_dot(i))
            }
            'b' if rest.starts_with("bf16") => Some("bf16".to_string()),
            'f' if rest.starts_with("fp16") => Some("fp16".to_string()),
            'f' if rest.starts_with("f16") => Some("f16".to_string()),
            _ => None,
        };
        if let Some(marker) = hit {
            return marker;
        }
    }
    String::new()
}

/// The explicit Run's fallback name: the base truncated so `<base>-<6 hex>`
/// fits Ollama's 60-char cap, suffixed with the digest's first 6 hex digits.
/// The same file always derives the same suffixed name, so a repeat Run
/// reuses the registration instead of minting a new one.
pub fn suffixed_name(base: &str, digest: &str) -> String {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    let suffix: String = hex
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .take(6)
        .collect();
    let keep = 60usize.saturating_sub(suffix.len() + 1);
    let truncated: String = base.chars().take(keep).collect();
    format!("{}-{suffix}", truncated.trim_end_matches('-'))
}

/// The registry-and-collision-safe registrar. One instance backs both the
/// download manager's auto-registration and the explicit Run.
pub struct Registrar {
    store: Arc<Store>,
    ollama: Arc<dyn OllamaApi>,
}

/// One attempt's outcome: registered under the attempted name, or a collision
/// carrying the existing entry's saved `config` (the options an explicit Run
/// preserves onto the suffixed registration).
enum Attempt {
    Registered(String),
    Collision(Option<Value>),
}

/// The verified facts about the managed file one registration is about:
/// where it came from, where it sits, and its content digest.
#[derive(Clone, Copy)]
struct RegistrationFacts<'a> {
    repo_id: &'a str,
    file_name: &'a str,
    size: u64,
    digest: &'a str,
    file_handle: &'a std::fs::File,
}

impl Registrar {
    pub fn new(store: Arc<Store>, ollama: Arc<dyn OllamaApi>) -> Self {
        Self { store, ollama }
    }

    /// Registers `file` (a managed GGUF for `repo_id`) after hashing it.
    /// `Auto` collides where `Explicit` falls back to the suffixed name.
    pub async fn register(
        &self,
        repo_id: &str,
        file: &Path,
        mode: RegisterMode,
        job: &JobHandle,
    ) -> Result<String, RegisterError> {
        if job.is_cancelled() {
            return Err(RegisterError::Cancelled);
        }
        let root = self.store.paths().root();
        let (_parents, file_handle) = open_managed_file(root, file, job).await?;
        let (digest, size) = hash_file(
            file_handle.try_clone().map_err(|_| {
                RegisterError::Failed("could not safely open the managed GGUF file".into())
            })?,
            job,
        )
        .await?;
        let file_name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let base = ollama_name(repo_id, &file_name);
        let facts = RegistrationFacts {
            repo_id,
            file_name: &file_name,
            size,
            digest: &digest,
            file_handle: &file_handle,
        };
        match self.attempt(facts, &base, None, job).await? {
            Attempt::Registered(name) => Ok(name),
            Attempt::Collision(config) => match mode {
                RegisterMode::Auto => Err(RegisterError::Collision),
                RegisterMode::Explicit => {
                    let suffixed = suffixed_name(&base, &digest);
                    match self.attempt(facts, &suffixed, config, job).await? {
                        Attempt::Registered(name) => Ok(name),
                        Attempt::Collision(_) => Err(RegisterError::Collision),
                    }
                }
            },
        }
    }

    /// One registration attempt under `name`, serialized on that name's lock.
    /// `preserved` is the collided name's saved config, carried onto a fresh
    /// suffixed registration (its entry and its create parameters).
    async fn attempt(
        &self,
        facts: RegistrationFacts<'_>,
        name: &str,
        preserved: Option<Value>,
        job: &JobHandle,
    ) -> Result<Attempt, RegisterError> {
        let RegistrationFacts {
            file_name,
            digest,
            file_handle,
            ..
        } = facts;
        let _guard = self
            .store
            .locks()
            .lock(&format!("model:{name}:latest"))
            .await;
        if job.is_cancelled() {
            return Err(RegisterError::Cancelled);
        }
        let tags = match self.ollama.tags().await {
            Ok(tags) => tags,
            Err(OllamaError::Unreachable) => return Err(RegisterError::OllamaUnavailable),
            Err(error) => return Err(RegisterError::Failed(format!("{error}"))),
        };
        let latest = format!("{name}:latest");
        let exact_live = tags.iter().any(|tag| tag.name == latest);
        let sibling = tags
            .iter()
            .any(|tag| tag.name != latest && tag_base(&tag.name) == name);
        let registry = self.store.registry().await;
        let entry = registry.0.get(name).cloned();
        let entry_config = entry
            .as_ref()
            .and_then(|entry| entry.get("config"))
            .cloned();
        let stored_config = entry_config.clone().or_else(|| preserved.clone());

        if sibling {
            // A sibling makes short-name evidence ambiguous even when
            // `:latest` appears to match. Never write the short key.
            return Ok(Attempt::Collision(entry_config));
        }
        if exact_live {
            // Both source weights and effective options are positive evidence.
            let proven = match self.ollama.show_evidence(name).await {
                Ok((text, parameters)) => {
                    from_digest(&text).as_deref() == Some(digest)
                        && live_options_match(&parameters, stored_config.as_ref())
                }
                Err(_) => false,
            };
            if !proven {
                return Ok(Attempt::Collision(entry_config));
            }
            let already_proven = entry
                .as_ref()
                .and_then(|entry| entry.get("local_sha256"))
                .and_then(Value::as_str)
                == Some(digest);
            if !already_proven {
                // Adopt: the host holds our exact weights (a create whose
                // answer was lost, or a repair after a failed registry
                // write); only the `local_sha256` proof is recorded.
                self.write_entry(name, facts, true, None).await?;
            }
            return Ok(Attempt::Registered(name.to_string()));
        }
        if let Some(local) = entry
            .as_ref()
            .and_then(|entry| entry.get("local_sha256"))
            .and_then(Value::as_str)
            && local != digest
        {
            // The registry itself proves this name holds different bytes.
            return Ok(Attempt::Collision(entry_config));
        }

        // No live tag for this name: upload (unless held), create, record.
        if job.is_cancelled() {
            return Err(RegisterError::Cancelled);
        }
        match self.ollama.has_blob(digest).await {
            Ok(true) => {}
            Ok(false) => {
                let job_clone = job.clone();
                let cancelled: Arc<dyn Fn() -> bool + Send + Sync> =
                    Arc::new(move || job_clone.is_cancelled());
                let mut upload_file = file_handle.try_clone().map_err(|_| {
                    RegisterError::Failed("could not safely open the managed GGUF file".into())
                })?;
                upload_file.seek(SeekFrom::Start(0)).map_err(|_| {
                    RegisterError::Failed("could not safely read the managed GGUF file".into())
                })?;
                if let Err(error) = self
                    .ollama
                    .push_blob(digest, upload_file, Arc::new(|_| {}), cancelled)
                    .await
                {
                    if job.is_cancelled() {
                        return Err(RegisterError::Cancelled);
                    }
                    return Err(RegisterError::Failed(format!(
                        "blob upload failed: {error}"
                    )));
                }
            }
            Err(OllamaError::Unreachable) => {
                if job.is_cancelled() {
                    return Err(RegisterError::Cancelled);
                }
                return Err(RegisterError::OllamaUnavailable);
            }
            Err(error) => return Err(RegisterError::Failed(format!("{error}"))),
        }
        if job.is_cancelled() {
            return Err(RegisterError::Cancelled);
        }
        // The process-local lock cannot stop another Ollama client changing
        // tags while the blob upload is in flight.
        let late_tags = match self.ollama.tags().await {
            Ok(tags) => tags,
            Err(OllamaError::Unreachable) => return Err(RegisterError::OllamaUnavailable),
            Err(error) => return Err(RegisterError::Failed(format!("{error}"))),
        };
        let late_latest = late_tags.iter().any(|tag| tag.name == latest);
        let late_sibling = late_tags
            .iter()
            .any(|tag| tag.name != latest && tag_base(&tag.name) == name);
        if late_sibling {
            return Ok(Attempt::Collision(entry_config));
        }
        if late_latest {
            let proven = match self.ollama.show_evidence(name).await {
                Ok((text, parameters)) => {
                    from_digest(&text).as_deref() == Some(digest)
                        && live_options_match(&parameters, stored_config.as_ref())
                }
                Err(_) => false,
            };
            if !proven {
                return Ok(Attempt::Collision(entry_config));
            }
            self.write_entry(name, facts, true, None).await?;
            return Ok(Attempt::Registered(name.to_string()));
        }
        let parameters = merged_parameters(stored_config.as_ref());
        let files = [(file_name.to_string(), digest.to_string())];
        if let Err(error) = self.ollama.create(name, &files, &parameters).await {
            if job.is_cancelled() {
                return Err(RegisterError::Cancelled);
            }
            // Nothing is recorded: the next run reconciles from tags+show.
            return Err(RegisterError::Failed(format!(
                "ollama create failed: {error}"
            )));
        }
        if job.is_cancelled() {
            return Err(RegisterError::Cancelled);
        }
        self.write_entry(name, facts, false, stored_config).await?;
        Ok(Attempt::Registered(name.to_string()))
    }

    /// Records the registration. A fresh entry is filled from the verified
    /// file (plus a preserved `config` when one is carried); an existing
    /// entry gains only what it lacks — and under `adopt`, only the
    /// `local_sha256` proof, so an imported entry's older `blob_digest` and
    /// config survive verbatim.
    async fn write_entry(
        &self,
        name: &str,
        facts: RegistrationFacts<'_>,
        adopt: bool,
        config: Option<Value>,
    ) -> Result<(), RegisterError> {
        let RegistrationFacts {
            repo_id,
            file_name,
            size,
            digest,
            ..
        } = facts;
        self.store
            .update_registry(|registry| {
                let entry = registry.0.entry(name.to_string()).or_insert_with(|| {
                    let mut fresh = Map::new();
                    fresh.insert("repo_id".into(), json!(repo_id));
                    fresh.insert("gguf".into(), json!(file_name));
                    fresh.insert("size_bytes".into(), json!(size));
                    fresh.insert("blob_digest".into(), json!(digest));
                    if let Some(config) = &config {
                        fresh.insert("config".into(), config.clone());
                    }
                    Value::Object(fresh)
                });
                let Some(entry) = entry.as_object_mut() else {
                    return;
                };
                if !adopt {
                    entry.entry("repo_id").or_insert_with(|| json!(repo_id));
                    entry.entry("gguf").or_insert_with(|| json!(file_name));
                    entry.entry("size_bytes").or_insert_with(|| json!(size));
                    entry.insert("blob_digest".into(), json!(digest));
                    if !entry.contains_key("config")
                        && let Some(config) = &config
                    {
                        entry.insert("config".into(), config.clone());
                    }
                }
                entry.insert("local_sha256".into(), json!(digest));
            })
            .await
            .map_err(|_| RegisterError::Failed("could not save the model registry".into()))
    }
}

impl AutoRegister for Registrar {
    fn register_auto(
        &self,
        repo_id: &str,
        file: &Path,
        job: &JobHandle,
    ) -> BoxFut<'_, Result<String, RegisterError>> {
        let repo_id = repo_id.to_string();
        let file = file.to_path_buf();
        let job = job.clone();
        Box::pin(async move {
            self.register(&repo_id, &file, RegisterMode::Auto, &job)
                .await
        })
    }

    fn register_mode(
        &self,
        repo_id: &str,
        file: &Path,
        mode: RegisterMode,
        job: &JobHandle,
    ) -> BoxFut<'_, Result<String, RegisterError>> {
        let repo_id = repo_id.to_string();
        let file = file.to_path_buf();
        let job = job.clone();
        Box::pin(async move { self.register(&repo_id, &file, mode, &job).await })
    }
}

/// The create parameters: the schema defaults overlaid with the stored
/// entry's saved options (nulls dropped), exactly the merge RC3's
/// `_run_config` performed before `_register_gguf` created the model.
fn merged_parameters(stored_config: Option<&Value>) -> Map<String, Value> {
    let mut parameters = option_defaults();
    if let Some(options) = stored_config
        .and_then(|config| config.get("options"))
        .and_then(Value::as_object)
    {
        for (key, value) in options {
            if !value.is_null() && parameters.contains_key(key) {
                parameters.insert(key.clone(), value.clone());
            }
        }
    }
    parameters
}

/// `/api/show`'s `parameters` table must identify every option we send to
/// create. Missing, malformed or unknown keys are uncertainty, not a match.
fn live_options_match(text: &str, stored_config: Option<&Value>) -> bool {
    let mut live = Map::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Some((key, value)) = line.trim().split_once(char::is_whitespace) else {
            return false;
        };
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() || value.is_empty() || live.contains_key(key) {
            return false;
        }
        let Ok(parsed) = serde_json::from_str(value) else {
            return false;
        };
        live.insert(key.to_string(), parsed);
    }
    let intended = merged_parameters(stored_config);
    live.len() == intended.len()
        && intended.iter().all(|(key, value)| {
            live.get(key)
                .is_some_and(|found| values_equivalent(found, value))
        })
}

fn values_equivalent(left: &Value, right: &Value) -> bool {
    if left == right {
        return true;
    }
    match (left.as_number(), right.as_number()) {
        (Some(left), Some(right)) => match (left.as_f64(), right.as_f64()) {
            (Some(left), Some(right)) => {
                const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;
                left == right && left.abs() <= MAX_EXACT_INTEGER && right.abs() <= MAX_EXACT_INTEGER
            }
            _ => false,
        },
        _ => false,
    }
}

/// The name before its `:tag` — the base a short name resolves against.
fn tag_base(tag: &str) -> &str {
    tag.split(':').next().unwrap_or(tag)
}

/// The digest a modelfile proves: the `FROM` line's `sha256-<hex>` blob path,
/// normalized to the `sha256:<hex>` form the registry stores.
fn from_digest(modelfile: &str) -> Option<String> {
    for line in modelfile.lines() {
        let Some(rest) = line.trim_start().strip_prefix("FROM ") else {
            continue;
        };
        let token = rest.split_whitespace().next()?;
        let hex = token
            .split_once("sha256-")
            .map(|(_, hex)| hex)
            .or_else(|| token.split_once("sha256:").map(|(_, hex)| hex))?;
        let hex: String = hex
            .chars()
            .take_while(|ch| ch.is_ascii_hexdigit())
            .collect::<String>()
            .to_ascii_lowercase();
        if !hex.is_empty() {
            return Some(format!("sha256:{hex}"));
        }
    }
    None
}

/// How long a freshly written file may stay busy (a virus scanner or indexer
/// holding it) before registration gives up.
const OPEN_ATTEMPTS: u32 = 40;
const OPEN_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// Opens the managed file read-only with writers and deletion denied. Only a
/// Windows sharing or lock violation is retried; every other failure, and the
/// safety checks themselves, are final on the first attempt.
async fn open_managed_file(
    root: &Path,
    file: &Path,
    job: &JobHandle,
) -> Result<(Vec<std::fs::File>, std::fs::File), RegisterError> {
    let mut attempt = 1;
    loop {
        match super::downloads::open_managed_file(root, file) {
            Ok(opened) => return Ok(opened),
            Err(error)
                if attempt < OPEN_ATTEMPTS
                    && cfg!(windows)
                    && matches!(error.raw_os_error(), Some(32 | 33)) =>
            {
                if job.is_cancelled() {
                    return Err(RegisterError::Cancelled);
                }
                attempt += 1;
                tokio::time::sleep(OPEN_RETRY_DELAY).await;
            }
            Err(_) => {
                return Err(RegisterError::Failed(
                    "could not safely open the managed GGUF file".into(),
                ));
            }
        }
    }
}

/// Hashes the managed file off the async runtime (8 MiB chunks, RC3's
/// `_sha256_file` walk), stopping between chunks when the job is cancelled.
async fn hash_file(file: std::fs::File, job: &JobHandle) -> Result<(String, u64), RegisterError> {
    let job_for_hash = job.clone();
    let hashed = tokio::task::spawn_blocking(move || -> Result<(String, u64), bool> {
        let mut file = file;
        let size = file.metadata().map_err(|_| false)?.len();
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 8 * 1024 * 1024];
        loop {
            if job_for_hash.is_cancelled() {
                return Err(true);
            }
            let read = file.read(&mut buffer).map_err(|_| false)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        Ok((
            format!(
                "sha256:{}",
                hasher
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ),
            size,
        ))
    })
    .await;
    match hashed {
        Ok(Ok(result)) if !job.is_cancelled() => Ok(result),
        Ok(Ok(_)) => Err(RegisterError::Cancelled),
        Ok(Err(cancelled)) => {
            if cancelled || job.is_cancelled() {
                Err(RegisterError::Cancelled)
            } else {
                Err(RegisterError::Failed("could not read the GGUF file".into()))
            }
        }
        Err(_) => Err(RegisterError::Failed("could not read the GGUF file".into())),
    }
}
