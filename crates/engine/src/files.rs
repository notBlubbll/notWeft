//! Reading files: from disk on every native target, and on a plain wasm build from the archive
//! built into it (`crates/web/build.rs`).

use std::io;
use std::path::{Path, PathBuf};

#[cfg(target_arch = "wasm32")]
use std::collections::{HashMap, HashSet};
#[cfg(target_arch = "wasm32")]
use std::sync::{Arc, RwLock};

/// The files of the mounted archive: normalised paths to their bytes.
#[cfg(target_arch = "wasm32")]
static FILES: RwLock<Option<HashMap<String, Arc<[u8]>>>> = RwLock::new(None);
/// Every directory of the mounted archive, including every parent of a file.
#[cfg(target_arch = "wasm32")]
static DIRS: RwLock<Option<HashSet<String>>> = RwLock::new(None);

#[cfg(not(target_arch = "wasm32"))]
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    std::fs::read(path)
}

#[cfg(target_arch = "wasm32")]
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    let key = key(path);
    let files = FILES.read().unwrap();
    match files.as_ref().and_then(|f| f.get(&key)) {
        Some(bytes) => Ok(bytes.to_vec()),
        None => Err(io::Error::new(io::ErrorKind::NotFound, format!("{}: no such file", path.display()))),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read_dir(path: &Path) -> io::Result<Vec<(PathBuf, bool)>> {
    let mut entries: Vec<(PathBuf, bool)> = std::fs::read_dir(path)?
        .flatten()
        .map(|e| {
            let p = e.path();
            let is_dir = p.is_dir();
            (p, is_dir)
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

#[cfg(target_arch = "wasm32")]
pub fn read_dir(path: &Path) -> io::Result<Vec<(PathBuf, bool)>> {
    let key = key(path);
    let mut out: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(files) = FILES.read().unwrap().as_ref() {
        for k in files.keys() {
            if parent(k) == key {
                out.push((PathBuf::from(k), false));
            }
        }
    }
    if let Some(dirs) = DIRS.read().unwrap().as_ref() {
        for k in dirs {
            if parent(k) == key {
                out.push((PathBuf::from(k), true));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(target_arch = "wasm32")]
pub fn is_file(path: &Path) -> bool {
    let key = key(path);
    FILES
        .read()
        .unwrap()
        .as_ref()
        .is_some_and(|f| f.contains_key(&key))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn is_dir(path: &Path) -> bool {
    path.is_dir()
}

#[cfg(target_arch = "wasm32")]
pub fn is_dir(path: &Path) -> bool {
    let key = key(path);
    DIRS.read()
        .unwrap()
        .as_ref()
        .is_some_and(|d| d.contains(&key))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn len(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

#[cfg(target_arch = "wasm32")]
pub fn len(path: &Path) -> Option<u64> {
    let key = key(path);
    FILES
        .read()
        .unwrap()
        .as_ref()
        .and_then(|f| f.get(&key))
        .map(|b| b.len() as u64)
}

/// An archive of the files of a browser build (see crates/web/build.rs), kept in memory.
#[cfg(target_arch = "wasm32")]
pub fn mount(archive: &'static [u8]) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive)).map_err(|e| e.to_string())?;
    let mut files: HashMap<String, Arc<[u8]>> = HashMap::new();
    let mut dirs: HashSet<String> = HashSet::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().to_string();
        let entry_key = key(Path::new(&name));
        if entry_key.is_empty() {
            continue;
        }
        if entry.is_dir() {
            add_dirs(&mut dirs, &entry_key);
            continue;
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut bytes).map_err(|e| e.to_string())?;
        add_dirs(&mut dirs, parent(&entry_key));
        files.insert(entry_key, Arc::from(bytes));
    }
    log::info!("mounted {} files from the archive", files.len());
    *FILES.write().unwrap() = Some(files);
    *DIRS.write().unwrap() = Some(dirs);
    Ok(())
}

/// A path as the archive keys it: forward slashes, no `.` or doubled separators.
#[cfg(target_arch = "wasm32")]
fn key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    Path::new(&s)
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(target_arch = "wasm32")]
fn parent(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(p, _)| p)
}

/// Adds `dir` and every parent of it to the directory set.
#[cfg(target_arch = "wasm32")]
fn add_dirs(dirs: &mut HashSet<String>, dir: &str) {
    let mut p = dir;
    while !p.is_empty() {
        if !dirs.insert(p.to_string()) {
            break;
        }
        p = parent(p);
    }
}
