//! cbm_image.rs — D64/D81 images as directories, for the SD2IEC device.
//!
//! [`CbmImage`] reads an image at file level (header, BAM free counts, directory chain,
//! file chains). [`CardSource`] is the [`FolderSource`] an SD2IEC is given: a host folder
//! (the card) in which every `.d64`/`.d81` file can be entered like a directory, or one
//! image on its own. Images are read-only: nothing here writes one.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::folder_device::{petscii_to_host, Entry, FileType, FolderSource, HostEntry, HostFolder, ImageDir};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    D64 { tracks: u8 },
    D81,
}

impl Layout {
    /// As sd2iec does, by size: with or without the error bytes.
    fn of(len: usize) -> Option<Layout> {
        match len {
            174_848 | 175_531 => Some(Layout::D64 { tracks: 35 }),
            196_608 | 197_376 => Some(Layout::D64 { tracks: 40 }),
            205_312 | 206_114 => Some(Layout::D64 { tracks: 42 }),
            819_200 | 822_400 => Some(Layout::D81),
            _ => None,
        }
    }

    fn sectors(self, t: u8) -> u8 {
        match self {
            Layout::D81 => 40,
            Layout::D64 { .. } => match t {
                1..=17 => 21,
                18..=24 => 19,
                25..=30 => 18,
                _ => 17,
            },
        }
    }

    fn tracks(self) -> u8 {
        match self {
            Layout::D64 { tracks } => tracks,
            Layout::D81 => 80,
        }
    }

    fn offset(self, t: u8, s: u8) -> Option<usize> {
        if t == 0 || t > self.tracks() || s >= self.sectors(t) {
            return None;
        }
        Some(((1..t).map(|t| self.sectors(t) as usize).sum::<usize>() + s as usize) * 256)
    }
}

/// One directory slot: what the C64 sees, and where its chain starts.
#[derive(Clone, Debug)]
struct Slot {
    entry: Entry,
    start: (u8, u8),
}

#[derive(Debug)]
pub struct CbmImage {
    layout: Layout,
    bytes: Vec<u8>,
    slots: Vec<Slot>,
}

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

impl CbmImage {
    pub fn new(bytes: Vec<u8>) -> io::Result<CbmImage> {
        let layout = Layout::of(bytes.len()).ok_or_else(|| bad(format!("{} bytes is no D64 or D81", bytes.len())))?;
        let mut img = CbmImage { layout, bytes, slots: Vec::new() };
        img.slots = img.read_directory();
        Ok(img)
    }

    fn sector(&self, t: u8, s: u8) -> io::Result<&[u8]> {
        let o = self.layout.offset(t, s).ok_or_else(|| bad(format!("illegal track or sector {t},{s}")))?;
        Ok(&self.bytes[o..o + 256])
    }

    /// The directory in disk order. A chain that breaks or loops ends the directory there.
    fn read_directory(&self) -> Vec<Slot> {
        let mut at = match self.layout {
            Layout::D64 { .. } => (18, 1),
            Layout::D81 => (40, 3),
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        while at.0 != 0 && seen.insert(at) {
            let Ok(sec) = self.sector(at.0, at.1) else { break };
            for e in sec.chunks(32).filter(|e| e[2] != 0) {
                let ftype = match e[2] & 0x0f {
                    0 => FileType::Del,
                    1 => FileType::Seq,
                    2 => FileType::Prg,
                    3 => FileType::Usr,
                    4 => FileType::Rel,
                    _ => FileType::Cbm,
                };
                let name: Vec<u8> = e[5..21].iter().copied().take_while(|&b| b != 0xa0).collect();
                let blocks = e[30] as u64 | (e[31] as u64) << 8;
                out.push(Slot {
                    entry: Entry {
                        host: petscii_to_host(&name) + ftype.ext(),
                        name,
                        ftype,
                        // The directory's own block count, true or not, is what is listed.
                        size: blocks * 254,
                        writable: e[2] & 0x40 == 0,
                        typed: true,
                        closed: e[2] & 0x80 != 0,
                    },
                    start: (e[3], e[4]),
                });
            }
            at = (sec[0], sec[1]);
        }
        out
    }

    /// Free blocks as the DOS counts them: the BAM's per-track counts without the
    /// directory track (a D64's tracks above 35 are in no standard BAM).
    fn free_blocks(&self) -> u16 {
        let count = |t: u8, s: u8, at: usize| self.sector(t, s).map_or(0, |b| b[at] as u16);
        match self.layout {
            Layout::D64 { .. } => (1..=35usize).filter(|&t| t != 18).map(|t| count(18, 0, t * 4)).sum(),
            Layout::D81 => (0..80usize).filter(|&t| t != 39).map(|t| count(40, 1 + (t / 40) as u8, 0x10 + (t % 40) * 6)).sum(),
        }
    }

    pub fn dir(&self) -> ImageDir {
        let (t, name_at, id_at) = match self.layout {
            Layout::D64 { .. } => (18, 0x90, 0xa2),
            Layout::D81 => (40, 0x04, 0x16),
        };
        let h = self.sector(t, 0).expect("the header sector is on every image");
        let text = |at: usize, n: usize| h[at..at + n].iter().map(|&b| if b == 0xa0 { b' ' } else { b }).collect();
        ImageDir {
            name: text(name_at, 16),
            id: text(id_at, 5),
            free: self.free_blocks(),
            entries: self.slots.iter().map(|s| s.entry.clone()).collect(),
        }
    }

    fn slot(&self, host: &str) -> Option<&Slot> {
        self.slots.iter().find(|s| s.entry.host == host)
    }

    /// Up to `len` bytes from `offset` of the file's chain.
    fn read(&self, host: &str, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let slot = self.slot(host).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let mut at = slot.start;
        let mut skip = offset as usize;
        let mut out = Vec::with_capacity(len);
        let mut seen = HashSet::new();
        while out.len() < len {
            if !seen.insert(at) {
                return Err(bad(format!("the chain of {host} loops at {},{}", at.0, at.1)));
            }
            let sec = self.sector(at.0, at.1)?;
            // The last sector's link holds the index of its last byte.
            let end = if sec[0] == 0 { (sec[1] as usize + 1).max(2) } else { 256 };
            let data = &sec[2..end];
            let from = skip.min(data.len());
            skip -= from;
            out.extend(data[from..].iter().take(len - out.len()));
            if sec[0] == 0 {
                break;
            }
            at = (sec[0], sec[1]);
        }
        Ok(out)
    }
}

/// By extension and size, as sd2iec does.
fn is_image_file(p: &Path) -> bool {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    let d64 = ext.eq_ignore_ascii_case("d64");
    if !d64 && !ext.eq_ignore_ascii_case("d81") {
        return false;
    }
    let len = std::fs::metadata(p).ok().filter(|m| m.is_file()).map_or(0, |m| m.len() as usize);
    Layout::of(len).is_some_and(|l| d64 == matches!(l, Layout::D64 { .. }))
}

/// An image, its file and that file's time of change.
type Mounted = (PathBuf, Option<SystemTime>, Arc<CbmImage>);

/// What an SD2IEC has in its slot: a folder whose images open like directories, or one
/// image mounted at the root.
pub struct CardSource {
    root: PathBuf,
    /// `None` when `root` is an image.
    card: Option<HostFolder>,
    /// The image read last, re-read when its file changes.
    mounted: Mutex<Option<Mounted>>,
}

impl CardSource {
    pub fn new(root: impl Into<PathBuf>) -> io::Result<CardSource> {
        let root = root.into();
        let card = if root.is_file() {
            if !is_image_file(&root) {
                return Err(bad(format!("{} is no D64 or D81 image", root.display())));
            }
            None
        } else {
            Some(HostFolder::new(&root)?)
        };
        Ok(CardSource { root, card, mounted: Mutex::new(None) })
    }

    fn load(&self, p: &Path) -> io::Result<Arc<CbmImage>> {
        let changed = std::fs::metadata(p)?.modified().ok();
        let mut m = self.mounted.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((path, at, img)) = m.as_ref() {
            if path == p && *at == changed {
                return Ok(img.clone());
            }
        }
        let img = Arc::new(CbmImage::new(std::fs::read(p)?)?);
        *m = Some((p.to_path_buf(), changed, img.clone()));
        Ok(img)
    }

    /// The image `path` leads into and the components inside it, if it leads into one.
    fn inside<'a>(&self, path: &'a [String]) -> io::Result<Option<(Arc<CbmImage>, &'a [String])>> {
        let Some(card) = &self.card else {
            return Ok(Some((self.load(&self.root)?, path)));
        };
        for n in 1..=path.len() {
            // `stat` keeps links that leave the card out.
            match card.stat(&path[..n])? {
                Some(e) if e.is_dir => continue,
                Some(_) => {
                    let p = card.path(&path[..n]);
                    return if is_image_file(&p) { Ok(Some((self.load(&p)?, &path[n..]))) } else { Ok(None) };
                }
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    /// The card, for an operation on `paths`; refused when one of them is in an image.
    fn writable(&self, paths: &[&[String]]) -> io::Result<&HostFolder> {
        for p in paths {
            // The image file itself is an ordinary file of the card.
            if matches!(self.inside(p)?, Some((_, rest)) if self.card.is_none() || !rest.is_empty()) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "a mounted image is read-only"));
            }
        }
        self.card.as_ref().ok_or_else(|| io::Error::from(io::ErrorKind::PermissionDenied))
    }
}

fn host_entry(e: &Entry) -> HostEntry {
    HostEntry { name: e.host.clone(), is_dir: false, size: e.size, writable: false }
}

impl FolderSource for CardSource {
    fn root(&self) -> PathBuf {
        self.root.clone()
    }

    fn image(&self, dir: &[String]) -> Option<ImageDir> {
        match self.inside(dir) {
            Ok(Some((img, []))) => Some(img.dir()),
            _ => None,
        }
    }

    fn list(&self, dir: &[String]) -> io::Result<Vec<HostEntry>> {
        match (self.inside(dir)?, &self.card) {
            (Some((img, [])), _) => Ok(img.slots.iter().map(|s| host_entry(&s.entry)).collect()),
            (None, Some(card)) => card.list(dir),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    fn stat(&self, path: &[String]) -> io::Result<Option<HostEntry>> {
        match (self.inside(path)?, &self.card) {
            (Some((img, [name])), _) => Ok(img.slot(name).map(|s| host_entry(&s.entry))),
            // The image itself, or a file beside it.
            (Some((_, [])), Some(card)) | (None, Some(card)) => card.stat(path),
            _ => Ok(None),
        }
    }

    fn read(&self, path: &[String], offset: u64, len: usize) -> io::Result<Vec<u8>> {
        match (self.inside(path)?, &self.card) {
            (Some((img, [name])), _) => img.read(name, offset, len),
            (Some((_, [])), Some(card)) | (None, Some(card)) => card.read(path, offset, len),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    fn write(&self, path: &[String], offset: u64, data: &[u8], truncate: bool) -> io::Result<()> {
        self.writable(&[path])?.write(path, offset, data, truncate)
    }

    fn scratch(&self, path: &[String]) -> io::Result<()> {
        self.writable(&[path])?.scratch(path)
    }

    fn rename(&self, from: &[String], to: &[String]) -> io::Result<()> {
        self.writable(&[from, to])?.rename(from, to)
    }

    fn mkdir(&self, path: &[String]) -> io::Result<()> {
        self.writable(&[path])?.mkdir(path)
    }

    fn rmdir(&self, path: &[String]) -> io::Result<()> {
        self.writable(&[path])?.rmdir(path)
    }

    fn free_bytes(&self) -> io::Result<u64> {
        match &self.card {
            Some(card) => card.free_bytes(),
            None => Ok(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A D64 whose one file, `LOOP`, links 17/0 → 17/1 → 17/0.
    fn looping() -> CbmImage {
        let l = Layout::D64 { tracks: 35 };
        let mut d = vec![0u8; 174_848];
        let dir = l.offset(18, 1).unwrap();
        d[dir + 1] = 0xff;
        d[dir + 2..dir + 5].copy_from_slice(&[0x82, 17, 0]);
        d[dir + 5..dir + 21].fill(0xa0);
        d[dir + 5..dir + 9].copy_from_slice(b"LOOP");
        for (s, next) in [(0, 1), (1, 0)] {
            let o = l.offset(17, s).unwrap();
            d[o] = 17;
            d[o + 1] = next;
        }
        CbmImage::new(d).unwrap()
    }

    #[test]
    fn a_looping_chain_is_an_error_not_a_hang() {
        let img = looping();
        assert_eq!(img.read("loop.prg", 0, 500).unwrap().len(), 500);
        assert!(img.read("loop.prg", 0, 600).is_err());
        assert!(img.read("loop.prg", 100_000, 1).is_err());
    }

    #[test]
    fn geometry() {
        let d64 = Layout::D64 { tracks: 35 };
        assert_eq!(d64.offset(18, 0), Some(0x16500));
        assert_eq!(d64.offset(35, 16), Some(174_848 - 256));
        assert_eq!((d64.offset(36, 0), d64.offset(0, 0), d64.offset(18, 19)), (None, None, None));
        assert_eq!(Layout::D81.offset(40, 3), Some(0x61b00));
        assert_eq!(Layout::of(1234), None);
    }
}
