//! Browser regions use the desktop header and compressed cube format. The
//! in-memory image is compacted before it goes to IndexedDB, including on eviction.
use super::{ENTRIES, REGION, Region};
use crate::files;
use glam::IVec3;
use std::io::{self, Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};

pub(super) struct File {
    path: PathBuf,
    data: Cursor<Vec<u8>>,
    dirty: bool,
}

impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.data.read(buf)
    }
}

impl Seek for File {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.data.seek(pos)
    }
}

impl Write for File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.dirty = true;
        self.data.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let bytes = self.data.get_ref();
        let mut packed = vec![0; ENTRIES * 8];
        for (i, (at, len)) in header(bytes)?.into_iter().enumerate() {
            if len == 0 {
                continue;
            }
            let start = packed.len() as u32;
            packed[i * 8..i * 8 + 4].copy_from_slice(&start.to_le_bytes());
            packed[i * 8 + 4..i * 8 + 8].copy_from_slice(&len.to_le_bytes());
            packed.extend_from_slice(&bytes[at as usize..(at + len) as usize]);
        }
        files::write(&self.path, &packed)?;
        self.dirty = false;
        Ok(())
    }
}

impl Drop for File {
    fn drop(&mut self) {
        if let Err(e) = self.flush() {
            log::error!("saving {}: {e}", self.path.display());
        }
    }
}

fn header(bytes: &[u8]) -> io::Result<Vec<(u32, u32)>> {
    let raw = bytes
        .get(..ENTRIES * 8)
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    raw.chunks_exact(8)
        .map(|p| {
            let at = u32::from_le_bytes(p[..4].try_into().unwrap());
            let len = u32::from_le_bytes(p[4..].try_into().unwrap());
            if at
                .checked_add(len)
                .is_none_or(|end| end as usize > bytes.len())
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok((at, len))
        })
        .collect()
}

impl Region {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let bytes = match files::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![0; ENTRIES * 8],
            Err(e) => return Err(e),
        };
        Ok(Self { header: header(&bytes)?, file: File { path: path.into(), data: Cursor::new(bytes), dirty: false } })
    }
}

// The files are already in memory, so no separate timestamp cache is needed.
pub(super) struct RegionIndex;

impl RegionIndex {
    pub(super) fn open(dir: &Path, mut region_found: impl FnMut(IVec3), mut cube_found: impl FnMut(IVec3)) -> Self {
        for (path, _) in files::read_dir(dir).unwrap_or_default() {
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("r."))
                .and_then(|n| n.strip_suffix(".bin"))
            else {
                continue;
            };
            let Ok(coords) = name
                .split('.')
                .map(str::parse::<i32>)
                .collect::<Result<Vec<_>, _>>()
            else {
                continue;
            };
            let Ok(coords) = <[i32; 3]>::try_from(coords) else { continue };
            let r = IVec3::from_array(coords);
            let Ok(region) = Region::open(&path) else { continue };
            region_found(r);
            for (i, &(_, len)) in region.header.iter().enumerate() {
                if len != 0 {
                    let i = i as i32;
                    cube_found(r * REGION + IVec3::new(i % REGION, i / (REGION * REGION), i / REGION % REGION));
                }
            }
        }
        Self
    }
    pub(super) fn changed(&mut self, _: IVec3) {}
    pub(super) fn flush<'a>(&mut self, _: &Path, _: impl FnMut(IVec3) -> Option<&'a Region>) {}
}
