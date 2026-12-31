//! Packs the game's files into one archive the module carries: every mod's assets and the
//! engine's own.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Every file under `dir`, and `cargo:rerun-if-changed` for every directory walked.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn add_dir(dir: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) {
    let mut found = Vec::new();
    walk(dir, &mut found);
    for f in found {
        let rel = f
            .strip_prefix(dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        files.push((format!("{prefix}{rel}"), f));
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo = manifest.join("../..");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let zip_path = out_dir.join("game.zip");
    let mut files: Vec<(String, PathBuf)> = Vec::new();

    let mods = repo.join("mods");
    println!("cargo:rerun-if-changed={}", mods.display());
    if let Ok(entries) = fs::read_dir(&mods) {
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for dir in dirs {
            let Some(name) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
            if name.starts_with('.') || name == "testkit" {
                continue;
            }
            let assets = dir.join("assets");
            if assets.is_dir() {
                add_dir(&assets, &format!("mods/{name}/assets/"), &mut files);
            }
        }
    }
    let engine_assets = repo.join("crates/engine/assets");
    if engine_assets.is_dir() {
        add_dir(&engine_assets, "assets/core/", &mut files);
    }

    let file = fs::File::create(&zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, src) in &files {
        zip.start_file(name.as_str(), opts).unwrap();
        zip.write_all(&fs::read(src).unwrap()).unwrap();
    }
    zip.finish().unwrap();
    println!("cargo:rustc-env=GAME_ZIP={}", zip_path.display());
}
