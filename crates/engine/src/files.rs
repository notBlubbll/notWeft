//! Reading files: from disk on every native target, and on a plain wasm build from the archive
//! built into it (`crates/web/build.rs`).

use std::io;
use std::path::{Path, PathBuf};

#[cfg(target_arch = "wasm32")]
use std::collections::{HashMap, HashSet};
#[cfg(target_arch = "wasm32")]
use std::sync::{Arc, RwLock};

/// The files of the mounted archive and of this visit's writes: normalised paths to their bytes.
#[cfg(target_arch = "wasm32")]
static FILES: RwLock<Option<HashMap<String, Arc<[u8]>>>> = RwLock::new(None);
/// Every directory of the mounted archive, including every parent of a file.
#[cfg(target_arch = "wasm32")]
static DIRS: RwLock<Option<HashSet<String>>> = RwLock::new(None);
/// What the page's storage calls ours (it holds one text per file, see `write`).
#[cfg(target_arch = "wasm32")]
const PREFIX: &str = "weft:";

#[cfg(target_arch = "wasm32")]
pub static SAVE_WRITE: std::sync::OnceLock<fn(&str, Option<&[u8]>)> = std::sync::OnceLock::new();

#[cfg(target_arch = "wasm32")]
pub fn restore_save(name: &str, data: &[u8]) {
    if name.starts_with("weft/saves/") && key(Path::new(name)) == name {
        add_dirs(DIRS.write().unwrap().as_mut().unwrap(), parent(name));
        FILES
            .write()
            .unwrap()
            .as_mut()
            .unwrap()
            .insert(name.into(), Arc::from(data));
    }
}

pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    #[cfg(target_arch = "wasm32")]
    return write(path, data);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let tmp = path.with_extension("new");
        write(&tmp, data)?;
        std::fs::rename(tmp, path)
    }
}

#[cfg(target_arch = "wasm32")]
pub fn move_save(dir: &Path, target: &Path) -> io::Result<()> {
    let prefix = format!("{}/", key(dir));
    let dest = key(target);
    if !prefix.starts_with("weft/saves/") || !dest.starts_with("weft/saves/.trash/") || is_dir(target) {
        return Err(io::Error::other("invalid trash destination"));
    }
    let notify = SAVE_WRITE
        .get()
        .ok_or_else(|| io::Error::other("no save database"))?;
    let mut files = FILES.write().unwrap();
    let files = files.as_mut().unwrap();
    let names: Vec<_> = files
        .keys()
        .filter(|k| k.starts_with(&prefix))
        .cloned()
        .collect();
    let mut dirs = DIRS.write().unwrap();
    let dirs = dirs.as_mut().unwrap();
    for name in names {
        let new = format!("{dest}/{}", &name[prefix.len()..]);
        let bytes = files.remove(&name).unwrap();
        notify(&new, Some(&bytes));
        notify(&name, None);
        add_dirs(dirs, parent(&new));
        files.insert(new, bytes);
    }
    dirs.retain(|d| d != prefix.trim_end_matches('/') && !d.starts_with(&prefix));
    Ok(())
}

/// A file this run wrote that the browser keeps for the next visit, if it is no larger (its
/// storage is small, and a world's save would fill it).
#[allow(dead_code)]
const KEPT_MAX: usize = 1024 * 1024;

/// The browser's storage: where a plain wasm build keeps what it writes.
#[cfg(target_arch = "wasm32")]
fn storage() -> Option<web_sys::Storage> {
    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    std::fs::write(path, data)
}

/// Writes a file. In a browser it is kept in memory for this visit, and in the page's storage
/// for the next one if it is small enough.
#[cfg(target_arch = "wasm32")]
pub fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let key = key(path);
    if key.starts_with("weft/saves/") {
        let notify = SAVE_WRITE
            .get()
            .ok_or_else(|| io::Error::other("no save database"))?;
        restore_save(&key, data);
        notify(&key, Some(data));
        return Ok(());
    }
    if let Some(dirs) = DIRS.write().unwrap().as_mut() {
        add_dirs(dirs, parent(&key));
    }
    FILES
        .write()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(key.clone(), Arc::from(data));
    let Some(store) = storage() else {
        return Ok(());
    };
    if data.len() > KEPT_MAX {
        log::warn!("{}: {} bytes, too much for the page's storage: kept for this visit only", path.display(), data.len());
        return Ok(());
    }
    // One character per byte: the storage holds text.
    let text: String = data.iter().map(|&b| char::from(b)).collect();
    store
        .set_item(&format!("{PREFIX}{key}"), &text)
        .map_err(|e| io::Error::new(io::ErrorKind::StorageFull, format!("{e:?}")))?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read_to_string(path: &Path) -> io::Result<String> {
    std::fs::read_to_string(path)
}

#[cfg(target_arch = "wasm32")]
pub fn read_to_string(path: &Path) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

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
    // What an earlier visit kept of what it wrote, over the archive's.
    let mut kept = 0;
    if let Some(store) = storage() {
        for i in 0..store.length().unwrap_or(0) {
            let Some(name) = store.key(i).ok().flatten() else { continue };
            let Some(key) = name.strip_prefix(PREFIX) else { continue };
            let Some(text) = store.get_item(&name).ok().flatten() else { continue };
            let bytes: Vec<u8> = text
                .chars()
                .filter_map(|c| u8::try_from(c as u32).ok())
                .collect();
            add_dirs(&mut dirs, parent(key));
            files.insert(key.to_string(), Arc::from(bytes));
            kept += 1;
        }
    }
    log::info!("mounted {} files from the archive, {kept} kept from an earlier visit", files.len());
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
