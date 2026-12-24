// Imports the Chroma export (cortex_docs.export.json and manifest.json) into
// the embedded vector store without re-embedding. Output is fixed labels and
// counts only: documents, ids, metadata and embeddings are never printed.
//
// Exit codes: 0 imported or already identical, 2 invalid arguments or
// export, 3 the store holds other records or cannot be trusted (unchanged).

use std::path::Path;

use nexus_desktop::core::vectors::{
    ImportFile, ImportOutcome, VectorError, import_or_verify, validate_import,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

const COLLECTION: &str = "cortex_docs";
const EXPORT_FILE: &str = "cortex_docs.export.json";
const MANIFEST_FILE: &str = "manifest.json";
const EMBEDDER: &str = "mistral";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    count: usize,
    dimension: usize,
    embedder: String,
    sha256: String,
}

fn main() {
    match run(std::env::args().skip(1)) {
        Ok(ImportOutcome::Imported(count)) => println!("imported {count} records"),
        Ok(ImportOutcome::Identical(count)) => {
            println!("already imported: {count} records, nothing changed")
        }
        Err((code, message)) => {
            eprintln!("{message}");
            std::process::exit(code);
        }
    }
}

fn run(args: impl IntoIterator<Item = String>) -> Result<ImportOutcome, (i32, &'static str)> {
    let mut export = None;
    let mut vectors = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--export" => set_once(&mut export, args.next(), "invalid export directory")?,
            "--vectors-dir" => set_once(&mut vectors, args.next(), "invalid vectors directory")?,
            _ => return Err((2, "invalid arguments")),
        }
    }
    let export = export.ok_or((2, "missing export directory"))?;
    let vectors = vectors.ok_or((2, "missing vectors directory"))?;
    let file = read_export(Path::new(&export))?;
    match import_or_verify(Path::new(&vectors), COLLECTION, file) {
        Ok(outcome) => Ok(outcome),
        Err(VectorError::Conflict) => {
            Err((3, "the vector store holds other records; nothing changed"))
        }
        Err(VectorError::Unavailable) => Err((3, "the vector store is unavailable")),
        Err(_) => Err((2, "the export is invalid")),
    }
}

fn set_once(
    slot: &mut Option<String>,
    value: Option<String>,
    invalid: &'static str,
) -> Result<(), (i32, &'static str)> {
    if slot.is_some() {
        return Err((2, "duplicate option"));
    }
    let value = value.filter(|v| !v.is_empty() && !v.starts_with("--"));
    *slot = Some(value.ok_or((2, invalid))?);
    Ok(())
}

/// Reads and checks the export against its manifest before anything touches
/// the store: exact-byte lowercase SHA-256, embedder, dimension, count and
/// the records themselves.
fn read_export(dir: &Path) -> Result<ImportFile, (i32, &'static str)> {
    let manifest = std::fs::read(dir.join(MANIFEST_FILE)).map_err(|_| (2, "missing manifest"))?;
    let manifest: Manifest =
        serde_json::from_slice(&manifest).map_err(|_| (2, "invalid manifest"))?;
    let lowercase_hex = manifest.sha256.len() == 64
        && manifest
            .sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    // This migration always carries the existing cortex records; an empty
    // export means the export went wrong.
    if !lowercase_hex || manifest.embedder != EMBEDDER || manifest.count == 0 {
        return Err((2, "invalid manifest"));
    }
    let bytes = std::fs::read(dir.join(EXPORT_FILE)).map_err(|_| (2, "missing export file"))?;
    if format!("{:x}", Sha256::digest(&bytes)) != manifest.sha256 {
        return Err((2, "export hash does not match the manifest"));
    }
    let file: ImportFile =
        serde_json::from_slice(&bytes).map_err(|_| (2, "invalid export file"))?;
    if file.embedder != manifest.embedder
        || file.dimension != manifest.dimension
        || file.records.len() != manifest.count
    {
        return Err((2, "export does not match the manifest"));
    }
    validate_import(&file, COLLECTION).map_err(|_| (2, "the export is invalid"))?;
    Ok(file)
}
