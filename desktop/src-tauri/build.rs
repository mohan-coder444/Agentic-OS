// Embeds frontend/dist into the crate so the release executable needs nothing
// beside it.
//
// A release build refuses a dist that the build guard rejects, so a direct
// `cargo build --release` cannot ship an app that renders but can never sign
// in. A debug build embeds whatever is there, including nothing, so the
// server tests can run before the frontend is built.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let desktop = manifest.parent().unwrap().to_path_buf();
    let dist = desktop.parent().unwrap().join("frontend").join("dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!(
        "cargo:rerun-if-changed={}",
        desktop.join("build-tauri.mjs").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        desktop.join("build-guard.js").display()
    );

    if std::env::var("PROFILE").as_deref() == Ok("release") {
        guard(&desktop, &dist);
    }

    let mut files = Vec::new();
    if dist.is_dir() {
        collect(&dist, &dist, &mut files);
    }
    files.sort();

    let mut out = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (route, path) in files {
        writeln!(
            out,
            "    ({route:?}, include_bytes!({:?})),",
            path.display().to_string()
        )
        .unwrap();
    }
    out.push_str("];\n");
    let target = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("embedded_dist.rs");
    std::fs::write(target, out).unwrap();
}

fn guard(desktop: &Path, dist: &Path) {
    let output = Command::new("node")
        .arg(desktop.join("build-tauri.mjs"))
        .arg("--check-dist")
        .arg(dist)
        .output()
        .unwrap_or_else(|error| panic!("the release build guard needs node: {error}"));
    if !output.status.success() {
        panic!(
            "frontend/dist failed the build guard; run node desktop/build-tauri.mjs --frontend-only\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, files);
        } else if path.is_file() {
            let relative = path.strip_prefix(root).unwrap();
            let route: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            files.push((format!("/{}", route.join("/")), path));
        }
    }
}
