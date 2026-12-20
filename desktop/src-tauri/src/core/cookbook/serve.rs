// The Cookbook's serve writes: which model is active, its run configuration,
// loading and unloading on the host GPU, and removing a registration.
//
// Every operation that mutates resolves the requested name against the live
// Ollama tags, takes the one `model:<tag>` key, re-resolves under that key and
// refuses (`409`) when the target disappeared, became ambiguous or resolved to
// something else in between. Two operations for one model therefore never
// overlap, and neither does a mutation race a tag change.
//
// A live `/api/tags` record carries an optional digest. The first resolution
// remembers it and the recheck compares it, so a different model published
// under the same tag is `409` before anything is mutated. Ollama's own
// delete/load/unload calls identify a model by name only, so the interval
// between the final recheck and that call cannot be closed from here; the
// digest check narrows the window and any caller that can see a digest is
// protected up to the last read.
//
// Resolution and the registry are the spec's "Model identity": an exact tag
// wins, a short name resolves only against a unique live tag, and an ambiguous
// short name is refused with the candidates instead of taking the first. A
// legacy short registry key is associated with a live tag only while exactly
// one live tag has that base name, so siblings never inherit old options or
// metadata. When Ollama is unreachable, selection and configuration may still
// touch a name that is already registered; nothing writes to Ollama offline,
// and saved configuration stays readable.
//
// Removal is the Ollama API delete only (`delete`); the registry entry, a
// uniquely associated legacy short key and a matching active selection are
// cleared afterwards and nothing on Ollama's disk is touched. `freed_bytes` is
// therefore always 0 and the only removal reported is `manifest(api)`, exactly
// like RC3 with no mounted store.

use serde_json::{Map, Value, json};

use super::identity::{self, Resolution};
use super::ollama::{OllamaError, OllamaModel};
use super::routes::{CookbookContext, option_defaults, option_keys};
use super::state::Registry;

/// Why a serve write failed. The route layer maps these to `400`, `404`,
/// `409`, `500` and `502`; the 409 detail carries the live candidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServeError {
    /// A request the handler refuses outright (empty name, bad backend).
    BadRequest(String),
    /// Nothing live or registered matches the request.
    NotFound(String),
    /// A short name matches several live tags: ask for a fresh selection.
    Ambiguous {
        requested: String,
        candidates: Vec<String>,
    },
    /// The target moved between the first resolution and the mutation.
    Changed {
        requested: String,
        candidates: Vec<String>,
    },
    /// Ollama could not answer, or answered a status the operation refuses.
    Ollama(OllamaError),
    /// The state files could not be written; nothing else changed.
    Storage,
}

impl ServeError {
    fn ambiguous(requested: &str, candidates: Vec<String>) -> Self {
        Self::Ambiguous {
            requested: requested.to_string(),
            candidates,
        }
    }

    fn changed(requested: &str, candidates: Vec<String>) -> Self {
        Self::Changed {
            requested: requested.to_string(),
            candidates,
        }
    }
}

/// One resolved live target: the tag to operate on and the digest the live
/// record carried, when it carried one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    tag: String,
    digest: Option<String>,
}

fn base_name(tag: &str) -> &str {
    tag.split_once(':').map_or(tag, |(base, _)| base)
}

fn names(models: &[OllamaModel]) -> Vec<String> {
    models.iter().map(|model| model.name.clone()).collect()
}

/// How many live tags share `base`. One tag means a legacy short key can still
/// be associated with it; two or more means the short key is ambiguous.
fn live_siblings(models: &[OllamaModel], base: &str) -> usize {
    models
        .iter()
        .filter(|model| base_name(&model.name) == base)
        .count()
}

fn target(models: &[OllamaModel], tag: &str) -> Target {
    Target {
        tag: tag.to_string(),
        digest: models
            .iter()
            .find(|model| model.name == tag)
            .and_then(|model| model.digest.clone()),
    }
}

async fn live_models(state: &CookbookContext) -> Result<Vec<OllamaModel>, OllamaError> {
    state.ollama.tags().await
}

/// One resolution against the live tags: exact tag first, then a unique base
/// name, else the refusal the operation answers.
fn resolve_against(models: &[OllamaModel], requested: &str) -> Result<Target, ServeError> {
    let tags = names(models);
    match identity::resolve(&tags, requested) {
        Resolution::Exact(tag) | Resolution::Unique(tag) => Ok(target(models, &tag)),
        Resolution::Ambiguous(candidates) => Err(ServeError::ambiguous(requested, candidates)),
        Resolution::Missing => Err(ServeError::NotFound(requested.to_string())),
    }
}

/// The recheck under the model key: the same target or nothing. A missing,
/// ambiguous or different target is a `409` with the live candidates, and so is
/// a changed or vanished digest the first resolution had seen.
fn recheck(models: &[OllamaModel], requested: &str, expected: &Target) -> Result<(), ServeError> {
    let tags = names(models);
    match identity::resolve(&tags, requested) {
        Resolution::Exact(tag) | Resolution::Unique(tag) if tag == expected.tag => {
            let now = target(models, &tag);
            let replaced = expected
                .digest
                .as_ref()
                .is_some_and(|digest| now.digest.as_ref() != Some(digest));
            if replaced {
                return Err(ServeError::changed(requested, tags));
            }
            Ok(())
        }
        _ => Err(ServeError::changed(requested, tags)),
    }
}

/// Selection and configuration may run with Ollama offline, but only for a
/// name already in the registry (whose stored identity is then kept verbatim).
/// `true` means the first resolution came from the registry, not live tags.
async fn resolve_for_selection(
    state: &CookbookContext,
    requested: &str,
) -> Result<(Target, bool), ServeError> {
    match live_models(state).await {
        Ok(models) => Ok((resolve_against(&models, requested)?, false)),
        Err(_) => {
            if state.store.registry().await.0.contains_key(requested) {
                Ok((
                    Target {
                        tag: requested.to_string(),
                        digest: None,
                    },
                    true,
                ))
            } else {
                Err(ServeError::NotFound(requested.to_string()))
            }
        }
    }
}

async fn recheck_selection(
    state: &CookbookContext,
    requested: &str,
    expected: &Target,
    offline: bool,
) -> Result<(), ServeError> {
    match live_models(state).await {
        Ok(models) => recheck(&models, requested, expected),
        // Still offline: the registry decision stands (nothing writes Ollama).
        Err(_) if offline => Ok(()),
        Err(error) => Err(ServeError::Ollama(error)),
    }
}

/// Store the selection, resolving a short name to the full live tag. Offline,
/// a registered name is kept exactly as stored.
pub async fn set_active(state: &CookbookContext, requested: &str) -> Result<String, ServeError> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err(ServeError::BadRequest("name is required".to_string()));
    }
    let (resolved, offline) = resolve_for_selection(state, requested).await?;
    let _guard = state
        .store
        .locks()
        .lock(&format!("model:{}", resolved.tag))
        .await;
    recheck_selection(state, requested, &resolved, offline).await?;
    state
        .store
        .set_active(Some(&resolved.tag))
        .await
        .map_err(|_| ServeError::Storage)?;
    Ok(resolved.tag)
}

/// The merged run configuration a model reads back: the schema defaults with
/// the stored entry's values over them, in Python's field order.
fn merged_config(registry: &Registry, name: &str) -> Value {
    let stored = registry.0.get(name).and_then(|entry| entry.get("config"));
    let backend = stored
        .and_then(|config| config.get("backend"))
        .cloned()
        .unwrap_or_else(|| Value::from("ollama"));
    let port = stored
        .and_then(|config| config.get("port"))
        .cloned()
        .unwrap_or_else(|| Value::from(8000));
    let mut options = option_defaults();
    if let Some(Value::Object(stored)) = stored.and_then(|config| config.get("options")) {
        for (key, value) in stored {
            options.insert(key.clone(), value.clone());
        }
    }
    json!({"backend": backend, "port": port, "options": Value::Object(options)})
}

/// The configuration of one live target: its own registry entry, else a legacy
/// short-key entry only while that base names exactly one live tag, else the
/// schema defaults.
fn config_for(
    registry: &Registry,
    models: &[OllamaModel],
    requested: &str,
    resolved: &str,
) -> Value {
    if registry.0.contains_key(resolved) {
        return merged_config(registry, resolved);
    }
    let base = base_name(resolved);
    if live_siblings(models, base) == 1 && registry.0.contains_key(base) {
        return merged_config(registry, base);
    }
    // RC3 read an unknown model as the defaults, under the requested key.
    merged_config(registry, requested)
}

/// The configuration `GET /serve/{name}/config` reads. An exact live tag reads
/// its exact entry; a short name with one live tag reads the full-tag entry
/// (or its one legacy short-key entry); an ambiguous short name is refused
/// instead of guessing; a miss reads the defaults.
pub async fn config(state: &CookbookContext, requested: &str) -> Result<Value, ServeError> {
    let registry = state.store.registry().await;
    match live_models(state).await {
        Ok(models) => {
            let tags = names(&models);
            match identity::resolve(&tags, requested) {
                Resolution::Exact(tag) | Resolution::Unique(tag) => {
                    Ok(config_for(&registry, &models, requested, &tag))
                }
                Resolution::Ambiguous(candidates) => {
                    Err(ServeError::ambiguous(requested, candidates))
                }
                Resolution::Missing => Ok(merged_config(&registry, requested)),
            }
        }
        // Offline: only what is stored, by the requested key.
        Err(_) => Ok(merged_config(&registry, requested)),
    }
}

/// Write the run configuration, returning the merged value and the option keys
/// the schema does not know (dropped, as RC3's handler did).
pub async fn set_config(
    state: &CookbookContext,
    requested: &str,
    backend: &str,
    port: u16,
    options: Map<String, Value>,
) -> Result<(Value, Vec<String>), ServeError> {
    let known = option_keys();
    let mut kept = Map::new();
    let mut rejected = Vec::new();
    for (key, value) in options {
        if known.contains(&key) {
            kept.insert(key, value);
        } else {
            rejected.push(key);
        }
    }

    let (resolved, offline) = resolve_for_selection(state, requested).await?;
    let _guard = state
        .store
        .locks()
        .lock(&format!("model:{}", resolved.tag))
        .await;
    recheck_selection(state, requested, &resolved, offline).await?;

    let config = json!({"backend": backend, "port": port, "options": Value::Object(kept)});
    let stored = resolved.tag.clone();
    state
        .store
        .update_registry(|registry| {
            let entry = registry
                .0
                .entry(stored)
                .or_insert_with(|| Value::Object(Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(Map::new());
            }
            if let Value::Object(entry) = entry {
                entry.insert("config".to_string(), config);
            }
        })
        .await
        .map_err(|_| ServeError::Storage)?;

    let registry = state.store.registry().await;
    Ok((merged_config(&registry, &resolved.tag), rejected))
}

/// Remove a registration: the Ollama API delete for the full resolved tag,
/// then the registry entry, a uniquely associated legacy short key and a
/// matching active selection. Ollama's files are never touched, so the only
/// removal reported is the API manifest.
pub async fn remove_registration(
    state: &CookbookContext,
    requested: &str,
) -> Result<Value, ServeError> {
    let resolved = match live_models(state).await {
        Ok(models) => resolve_against(&models, requested)?,
        Err(error) => return Err(ServeError::Ollama(error)),
    };
    let _guard = state
        .store
        .locks()
        .lock(&format!("model:{}", resolved.tag))
        .await;
    // The recheck's read is the authoritative live set: the sibling count and
    // digest below come from it, not from the pre-lock read.
    let models = match live_models(state).await {
        Ok(models) => {
            recheck(&models, requested, &resolved)?;
            models
        }
        Err(error) => return Err(ServeError::Ollama(error)),
    };

    // Decided from the pre-delete live set: does this tag's base name have a
    // surviving sibling? If not, the legacy short key and a legacy active
    // label can only have meant this tag.
    let base = base_name(&resolved.tag).to_string();
    let unique_for_base = live_siblings(&models, &base) == 1;
    let legacy_key = base.clone();

    state
        .ollama
        .delete(&resolved.tag)
        .await
        .map_err(ServeError::Ollama)?;
    state
        .store
        .update_registry(|registry| {
            registry.0.remove(&resolved.tag);
            if unique_for_base {
                registry.0.remove(&legacy_key);
            }
        })
        .await
        .map_err(|_| ServeError::Storage)?;
    // One state lock for the condition and the unlink: a concurrent selection
    // of another model survives this removal.
    let tag = resolved.tag.clone();
    state
        .store
        .clear_active_if(|active| {
            active == tag.as_str() || (unique_for_base && active == base.as_str())
        })
        .await
        .map_err(|_| ServeError::Storage)?;
    Ok(json!({"freed_bytes": 0, "removed": ["manifest(api)"]}))
}

/// Unload a model from the GPU (stop). The registration is kept.
pub async fn stop(state: &CookbookContext, requested: &str) -> Result<(), ServeError> {
    toggle(state, requested, false).await
}

/// Load a model onto the GPU (start). The registration is kept.
pub async fn start(state: &CookbookContext, requested: &str) -> Result<(), ServeError> {
    toggle(state, requested, true).await
}

async fn toggle(state: &CookbookContext, requested: &str, load: bool) -> Result<(), ServeError> {
    let resolved = match live_models(state).await {
        Ok(models) => resolve_against(&models, requested)?,
        Err(error) => return Err(ServeError::Ollama(error)),
    };
    let _guard = state
        .store
        .locks()
        .lock(&format!("model:{}", resolved.tag))
        .await;
    match live_models(state).await {
        Ok(models) => recheck(&models, requested, &resolved)?,
        Err(error) => return Err(ServeError::Ollama(error)),
    }
    let result = if load {
        state.ollama.load(&resolved.tag).await
    } else {
        state.ollama.unload(&resolved.tag).await
    };
    result.map_err(ServeError::Ollama)
}
