// Where Cookbook state lives and which names may enter it.
//
// One state root per Windows user and selected runtime folder:
//
//   <local_app_data>\Nexus AI\Cookbook\<project_id>\
//       runtime-folder.txt      the canonical runtime folder this root belongs to
//       serve_registry.json     Ollama registrations (app.py:600)
//       active_model.json       the selected model (app.py:601)
//       download_jobs.json      download history, newest first, 50 rows (app.py:1092)
//       import-manifest.json    the versioned one-time import manifest
//       downloads\org--name\…   managed files, repo id with `/` as `--`
//       tls\                    the per-runtime certificate material
//
// The `org/name` → `org--name` mapping is reversible on purpose: splitting a
// folder name at its **first** `--` gives the repo id back, so a reader such as
// `/cached` can recover the id for every folder this code created. An id whose
// folder name does not split back to itself (`a--b/c` would own `a/b--c`'s
// folder `a--b--c`; `a-/b` would own `a---b`, which splits back to `a/-b`) is
// refused instead of sharing another model's folder.
//
// `project_id` is derived from the runtime folder the user picks, never from
// the source checkout, so moving or rebuilding the checkout keeps the same
// state. Renaming the runtime folder starts empty; that is a documented
// limitation of the scheme.
//
// Every name that reaches the filesystem passes the rules below first. The
// checks are ordered: alias forms (drive letters, alternate streams, verbatim
// paths) before traversal, traversal before Windows-reserved names, and the
// repo-id shape last, because each later rule assumes the earlier ones held.
// None of the paths here are created by a lookup: `repo_dir` only says where a
// repository would live, `file_path` only says where one file would live.

use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::state;

/// The folder under `%LOCALAPPDATA%` that holds every Cookbook state root.
pub const LOCAL_FOLDER: &str = "Nexus AI";
/// The folder under `%LOCALAPPDATA%\Nexus AI` that holds every project root.
pub const PROJECT_FOLDER: &str = "Cookbook";
/// The marker naming the runtime folder a state root belongs to.
pub const MARKER_FILE: &str = "runtime-folder.txt";

/// `FILE_ATTRIBUTE_REPARSE_POINT`: a symlink, a junction or another reparse
/// tag. `std` reports junctions through this attribute, not only through
/// `FileType::is_symlink`.
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Why a name cannot be used inside the managed downloads folder. The variants
/// are the families the caller maps to a 400; the message names the family and
/// never echoes filesystem content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathError {
    /// A Windows device name (`CON`, `aux.gguf`, `COM1`), a forbidden
    /// character, a trailing dot or space, or not an `org/name` id at all.
    Reserved,
    /// An escape attempt: `..`, a repeated separator, an absolute or
    /// backslash-separated path.
    Traversal,
    /// A name that reaches another file: a drive letter, a colon (alternate
    /// data stream), a verbatim `\\?\` path, or a repo id whose folder name is
    /// ambiguous. `org/name` is stored as `org--name`, so `a--b/c` (whose name
    /// `a--b--c` splits back to `a/b--c`) is refused rather than sharing
    /// another model's folder.
    Alias,
    /// An existing path component is a symlink or junction. Cookbook state
    /// never writes through one.
    Reparse,
    /// A directory that differs from the requested name only by ASCII case.
    /// Two spellings must never own two folders on a case-insensitive volume.
    Collision,
}

impl std::fmt::Display for PathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::Reserved => "not a name the managed downloads folder can hold",
            Self::Traversal => "the name tries to leave the managed downloads folder",
            Self::Alias => "the name addresses another file or another model's folder",
            Self::Reparse => "the name resolves through a link",
            Self::Collision => "the name differs only by case from an existing folder",
        };
        formatter.write_str(text)
    }
}

impl std::error::Error for PathError {}

/// A Cookbook state root and the paths below it. Construct it with `new` or,
/// in the app, with `for_project`, which also proves the root belongs to the
/// selected runtime folder.
#[derive(Clone, Debug)]
pub struct CookbookPaths {
    root: PathBuf,
}

impl CookbookPaths {
    /// Takes ownership of `root`, creating `root`, `downloads` and `tls`.
    ///
    /// The root and both folders are refused when they are symlinks or
    /// junctions: a link here would redirect every state file, including the
    /// runtime-folder marker, somewhere this app does not own.
    pub fn new(root: PathBuf) -> io::Result<Self> {
        let paths = Self { root };
        refuse_state_link(paths.root())?;
        refuse_state_link(&paths.downloads_dir())?;
        refuse_state_link(&paths.tls_dir())?;
        std::fs::create_dir_all(paths.downloads_dir())?;
        std::fs::create_dir_all(paths.tls_dir())?;
        Ok(paths)
    }

    /// The state root for `runtime_folder` under this user's local app data:
    /// `<local_app_data>\Nexus AI\Cookbook\<project_id>`.
    ///
    /// The first call writes `runtime-folder.txt` with the canonical runtime
    /// folder. A later call on a root whose marker names a different folder is
    /// refused with `InvalidData`, so the app and the importer provably agree
    /// on the folder before either reads or writes state.
    ///
    /// A root that already holds state but has no marker is refused as well
    /// and left untouched: adopting it would merge this app's state with
    /// whatever wrote that root. Only an empty root — or one holding just the
    /// empty `downloads`/`tls` folders of a partial start — is adopted.
    pub fn for_project(local_app_data: &Path, runtime_folder: &Path) -> io::Result<Self> {
        let (root, canonical) = project_root_and_marker(local_app_data, runtime_folder)?;
        // Checked before any directory is created or listed, so a linked root
        // is never written through and a foreign root is left exactly as found.
        refuse_state_link(&root)?;
        refuse_state_link(&root.join("downloads"))?;
        refuse_state_link(&root.join("tls"))?;
        let marker = root.join(MARKER_FILE);
        refuse_state_link(&marker)?;
        match std::fs::symlink_metadata(&marker) {
            Ok(_) => {
                let found = std::fs::read_to_string(&marker)?;
                if found != canonical {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "{} belongs to runtime folder {found:?}, not {canonical:?}",
                            root.display()
                        ),
                    ));
                }
                Self::new(root)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                refuse_unknown_state(&root)?;
                let paths = Self::new(root)?;
                state::write_atomic(&paths.marker_file(), canonical.as_bytes())?;
                Ok(paths)
            }
            Err(error) => Err(error),
        }
    }

    /// The state root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<root>\downloads`: the managed repo folders.
    pub fn downloads_dir(&self) -> PathBuf {
        self.root.join("downloads")
    }

    /// `<root>\tls`: the certificate and key for this runtime.
    pub fn tls_dir(&self) -> PathBuf {
        self.root.join("tls")
    }

    /// `serve_registry.json`, as Python names it (`app.py:600`).
    pub fn registry_file(&self) -> PathBuf {
        self.root.join("serve_registry.json")
    }

    /// `active_model.json`, as Python names it (`app.py:601`).
    pub fn active_file(&self) -> PathBuf {
        self.root.join("active_model.json")
    }

    /// `download_jobs.json`, as Python names it (`app.py:1092`).
    pub fn jobs_file(&self) -> PathBuf {
        self.root.join("download_jobs.json")
    }

    /// The versioned one-time import manifest.
    pub fn import_manifest(&self) -> PathBuf {
        self.root.join("import-manifest.json")
    }

    /// The runtime-folder marker, written by `for_project`.
    pub fn marker_file(&self) -> PathBuf {
        self.root.join(MARKER_FILE)
    }

    /// Where the repository `org/name` lives: `downloads\org--name`, the same
    /// layout Python used (`app.py:71`, `app.py:619`). Nothing is created; the
    /// checks are the whole point.
    ///
    /// The mapping is reversible by construction: splitting the folder name at
    /// its first `--` gives the repo id back, so `/cached` may reverse it for
    /// every folder this code created. An id that does not split back to
    /// itself (`a--b/c`, `a-/b`) is refused with `Alias`: its folder name
    /// already belongs to a different id.
    pub fn repo_dir(&self, repo_id: &str) -> Result<PathBuf, PathError> {
        let name = repo_dir_name(repo_id)?;
        let downloads = self.downloads_dir();
        refuse_reparse(&downloads)?;
        // A case-insensitive volume gives `ORG--Name` and `org--name` one
        // folder; two spellings must never believe they own it separately.
        let mut folded = false;
        if let Ok(entries) = std::fs::read_dir(&downloads) {
            for entry in entries.flatten() {
                let existing = entry.file_name().to_string_lossy().into_owned();
                if existing == name {
                    folded = false;
                    break;
                }
                if existing.eq_ignore_ascii_case(&name) {
                    folded = true;
                }
            }
        }
        if folded {
            return Err(PathError::Collision);
        }
        let dir = downloads.join(name);
        refuse_reparse(&dir)?;
        Ok(dir)
    }

    /// Where `relative` lives inside `repo_id`'s folder. `relative` is a
    /// `/`-separated path below the repo folder (a GGUF name, or
    /// `.partial/<file>.part`); it must not escape the folder and no existing
    /// component may be a link.
    pub fn file_path(&self, repo_id: &str, relative: &str) -> Result<PathBuf, PathError> {
        let mut path = self.repo_dir(repo_id)?;
        for part in relative_parts(relative)? {
            path.push(part);
            refuse_reparse(&path)?;
        }
        Ok(path)
    }
}

/// Shared, non-writing derivation used by the app and the one-time importer.
pub fn project_root_and_marker(
    local_app_data: &Path,
    runtime_folder: &Path,
) -> io::Result<(PathBuf, String)> {
    let id = project_id(runtime_folder)?;
    let root = local_app_data
        .join(LOCAL_FOLDER)
        .join(PROJECT_FOLDER)
        .join(id);
    let canonical = canonical_text(runtime_folder)?;
    Ok((root, canonical))
}

/// The stable, opaque id of one runtime folder: the first 16 hex characters of
/// SHA-256 over the lowercased canonical path with no trailing separator.
///
/// `runtime_folder` is the folder the user selects in the app (for example
/// `D:\AisOS-projects\Nexus-Stage2-Runtime`), never the source checkout, so
/// `D:\x\Runtime`, `d:\x\runtime` and `d:/x/runtime/` all give one id while a
/// renamed folder starts empty.
pub fn project_id(runtime_folder: &Path) -> io::Result<String> {
    let canonical = canonical_text(runtime_folder)?;
    let digest = Sha256::digest(canonical.to_lowercase().as_bytes());
    let mut id = String::with_capacity(16);
    for byte in &digest[..8] {
        id.push_str(&format!("{byte:02x}"));
    }
    Ok(id)
}

/// The canonical form of `path` with trailing separators removed, except for a
/// drive root, where the separator is the meaning (`C:\` is not `C:`).
fn canonical_text(path: &Path) -> io::Result<String> {
    let canonical = std::fs::canonicalize(path)?;
    let text = canonical.to_string_lossy().into_owned();
    let trimmed = text.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() || trimmed.ends_with(':') {
        return Ok(text);
    }
    Ok(trimmed.to_string())
}

/// `app.py:52`: `^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9][A-Za-z0-9._-]*$`.
/// Exactly one slash and two non-empty parts. Note that the pattern itself
/// allows a trailing dot (`org/name.`); `repo_dir` refuses that separately.
pub fn valid_repo_id(s: &str) -> bool {
    let mut parts = s.split('/');
    let (Some(org), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    valid_repo_part(org) && valid_repo_part(name)
}

fn valid_repo_part(part: &str) -> bool {
    let mut chars = part.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `app.py:53`: `^[A-Za-z0-9._\-*?/\[\]]+$`.
pub fn valid_include(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '*' | '?' | '/' | '[' | ']')
        })
}

/// The folder name for a repo id, after every name rule: `org/name` becomes
/// `org--name`, so one repository keeps one folder and `/` never nests.
fn repo_dir_name(repo_id: &str) -> Result<String, PathError> {
    if repo_id.is_empty() {
        return Err(PathError::Traversal);
    }
    // Alias forms first: a verbatim prefix, a drive letter, a stream separator.
    if repo_id.starts_with(r"\\?\") || repo_id.starts_with(r"\\.\") || repo_id.contains(':') {
        return Err(PathError::Alias);
    }
    // Then anything that would escape or nest.
    if repo_id.contains('\\') || repo_id.starts_with('/') {
        return Err(PathError::Traversal);
    }
    let parts: Vec<&str> = repo_id.split('/').collect();
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." {
            return Err(PathError::Traversal);
        }
    }
    for part in &parts {
        check_store_name(part)?;
    }
    if parts.len() != 2 || !valid_repo_id(repo_id) {
        return Err(PathError::Reserved);
    }
    let name = format!("{}--{}", parts[0], parts[1]);
    // The folder name must split back to exactly this id at its FIRST `--`.
    // Otherwise two distinct ids would own one folder: `a--b/c` and `a/b--c`
    // both give `a--b--c`. `a-/b` gives `a---b`, which splits back to `a/-b`
    // (not a valid repo id itself), so the ambiguous spelling is refused and
    // `a---b` is simply a name this code never hands out.
    let reversible = name
        .split_once("--")
        .is_some_and(|(org, rest)| format!("{org}/{rest}") == repo_id);
    if !reversible {
        return Err(PathError::Alias);
    }
    Ok(name)
}

/// The `/`-separated parts of a path below a repo folder, all of them legal on
/// Windows and none of them a traversal.
fn relative_parts(relative: &str) -> Result<Vec<&str>, PathError> {
    if relative.is_empty() {
        return Err(PathError::Traversal);
    }
    if relative.contains(':') {
        return Err(PathError::Alias);
    }
    if relative.contains('\\') || relative.starts_with('/') {
        return Err(PathError::Traversal);
    }
    let mut parts = Vec::new();
    for part in relative.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(PathError::Traversal);
        }
        check_store_name(part)?;
        parts.push(part);
    }
    Ok(parts)
}

/// One file or folder name a managed folder may hold.
fn check_store_name(part: &str) -> Result<(), PathError> {
    // Windows strips a trailing dot or space, so `name.` and `name` would be
    // two names on paper and one file on disk.
    if part.ends_with('.') || part.ends_with(' ') {
        return Err(PathError::Reserved);
    }
    if part.chars().any(is_forbidden) {
        return Err(PathError::Reserved);
    }
    if is_device_name(part) {
        return Err(PathError::Reserved);
    }
    Ok(())
}

fn is_forbidden(c: char) -> bool {
    matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 0x20
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`: Windows reserves
/// them in every directory, with any extension (`aux.gguf` is still AUX).
fn is_device_name(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

/// Refuses an existing symlink, junction or other reparse point. A missing or
/// unreadable entry is not a link this check can prove; the caller's own open
/// would fail instead, and `PathError` has no I/O variant on purpose.
fn refuse_reparse(path: &Path) -> Result<(), PathError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if is_reparse_point(&metadata) => Err(PathError::Reparse),
        _ => Ok(()),
    }
}

/// The `io::Result` twin for the state root itself, its marker and its folders:
/// a link there would redirect every state file somewhere this app does not
/// own, so it is refused before anything is created or listed.
pub(crate) fn refuse_state_link(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if is_reparse_point(&metadata) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is a link; Cookbook state never follows one",
                path.display()
            ),
        )),
        _ => Ok(()),
    }
}

/// Refuses a root that already holds state but has no runtime-folder marker.
/// An empty root, or one holding only the empty `downloads`/`tls` folders a
/// partial start leaves behind, is a fresh root and is adopted; anything else
/// belongs to someone else and must not be merged with this app's state.
fn refuse_unknown_state(root: &Path) -> io::Result<()> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let fresh_folder = (name == "downloads" || name == "tls")
            && entry.file_type()?.is_dir()
            && std::fs::read_dir(entry.path())?.next().is_none();
        if fresh_folder {
            continue;
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} holds state but no {MARKER_FILE}; refusing to adopt it",
                root.display()
            ),
        ));
    }
    Ok(())
}

/// Whether metadata describes a symlink, a junction or another reparse point.
pub(crate) fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;

        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}
