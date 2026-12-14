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

    tauri(&PathBuf::from(std::env::var("OUT_DIR").unwrap()));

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

// The commands the app defines. Each gets an allow permission, and the one
// capability in tauri.conf.json grants exactly these to the main window on
// http://localhost:4321. Task 6 adds its three here and there.
const COMMANDS: &[&str] = &[
    "nexus_claim",
    "nexus_status",
    "nexus_start_services",
    "nexus_stop_services",
    "nexus_pick_project_folder",
    "nexus_sign_in",
    "nexus_sign_in_cancel",
];

fn tauri(out: &Path) {
    // The window and executable icon is drawn here rather than kept as a
    // binary in the repository. tauri.conf.json leaves frontendDist unset, so
    // Tauri embeds nothing: the server above already carries the frontend.
    let icon = out.join("icon.ico");
    std::fs::write(&icon, icon_ico(64)).unwrap();
    println!(
        "cargo:rustc-env=TAURI_CONFIG={}",
        serde_json::json!({ "bundle": { "icon": [icon.display().to_string()] } })
    );
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS))
        .windows_attributes(tauri_build::WindowsAttributes::new().window_icon_path(&icon));
    tauri_build::try_build(attributes).expect("tauri-build");
}

// The brand mark from frontend/public/favicon.svg: a #0A0B0D rounded square
// with a gold "N", as one 32-bit BMP entry in an ICO container.
fn icon_ico(size: u32) -> Vec<u8> {
    let scale = 100.0 / size as f32;
    let segments = [
        ((30.0, 70.0), (30.0, 30.0)),
        ((30.0, 30.0), (70.0, 70.0)),
        ((70.0, 70.0), (70.0, 30.0)),
    ];
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    // BMP rows run bottom-up, pixels as BGRA.
    for row in (0..size).rev() {
        for col in 0..size {
            let (x, y) = ((col as f32 + 0.5) * scale, (row as f32 + 0.5) * scale);
            let inside = rounded_square(x, y, 100.0, 24.0);
            let stroke = segments
                .iter()
                .any(|&(a, b)| distance_to_segment((x, y), a, b) <= 4.0);
            let bgra = match (inside, stroke) {
                (false, _) => [0, 0, 0, 0],
                (true, true) => [0x41, 0xA4, 0xD9, 0xFF],
                (true, false) => [0x0D, 0x0B, 0x0A, 0xFF],
            };
            pixels.extend_from_slice(&bgra);
        }
    }
    let mask = vec![0u8; (size.div_ceil(32) * 4 * size) as usize];
    let mut bmp = Vec::new();
    for value in [40u32, size, size * 2] {
        bmp.extend_from_slice(&value.to_le_bytes());
    }
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    for value in [0u32, (pixels.len() + mask.len()) as u32, 0, 0, 0, 0] {
        bmp.extend_from_slice(&value.to_le_bytes());
    }
    bmp.extend_from_slice(&pixels);
    bmp.extend_from_slice(&mask);

    let mut ico = Vec::new();
    for value in [0u16, 1, 1] {
        ico.extend_from_slice(&value.to_le_bytes());
    }
    let side = if size >= 256 { 0 } else { size as u8 };
    ico.extend_from_slice(&[side, side, 0, 0]);
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&32u16.to_le_bytes());
    ico.extend_from_slice(&(bmp.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(&bmp);
    ico
}

fn rounded_square(x: f32, y: f32, side: f32, radius: f32) -> bool {
    let cx = x.clamp(radius, side - radius);
    let cy = y.clamp(radius, side - radius);
    (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

fn distance_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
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
