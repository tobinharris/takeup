//! Filesystem abstraction.
//!
//! All disk access goes through [`FileSystem`] so the domain logic can be unit
//! tested against an in-memory fake ([`MemFs`]) with no real files, and so the
//! platform-specific "locked" mechanism (macOS `uchg`, later Windows read-only)
//! lives in one place.

use crate::error::{CoreError, Result};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// macOS user-immutable flag (`UF_IMMUTABLE`) — what Finder calls "Locked".
#[cfg(target_os = "macos")]
const UF_IMMUTABLE: u32 = 0x0000_0002;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub locked: bool,
    /// Last-modified time, Unix seconds (0 if unknown). Drives recency ordering.
    pub mtime: i64,
}

pub trait FileSystem {
    fn list_dir(&self, path: &str) -> Result<Vec<Entry>>;
    fn exists(&self, path: &str) -> bool;
    fn is_dir(&self, path: &str) -> bool;
    fn is_locked(&self, path: &str) -> Result<bool>;
    fn set_locked(&self, path: &str, locked: bool) -> Result<()>;
    fn rename(&self, from: &str, to: &str) -> Result<()>;
    fn make_dir_all(&self, path: &str) -> Result<()>;
    /// Copy a file to a new path. Refuses if `to` already exists.
    fn copy(&self, from: &str, to: &str) -> Result<()>;
    /// Delete a file. Used to undo a duplicate.
    fn remove(&self, path: &str) -> Result<()>;
    /// Remove an *empty* directory. Used to undo a created song folder; fails if
    /// the directory still has contents (so a botched undo can't wipe a song).
    fn remove_dir(&self, path: &str) -> Result<()>;
    /// Read a file's bytes (for in-place edits like phase inversion).
    fn read_bytes(&self, path: &str) -> Result<Vec<u8>>;
    /// Overwrite a file's bytes. The caller unlocks first if needed.
    fn write_bytes(&self, path: &str, bytes: &[u8]) -> Result<()>;
}

// ---- path helpers (always '/'-separated, no trailing slash) -----------------

pub fn join(a: &str, b: &str) -> String {
    format!("{}/{}", a.trim_end_matches('/'), b)
}

pub fn basename(path: &str) -> &str {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(i) => &p[i + 1..],
        None => p,
    }
}

pub fn parent(path: &str) -> &str {
    let p = path.trim_end_matches('/');
    match p.rfind('/') {
        Some(i) => &p[..i],
        None => "",
    }
}

// ---- real disk --------------------------------------------------------------

pub struct RealFs;

impl FileSystem for RealFs {
    fn list_dir(&self, path: &str) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let rd = std::fs::read_dir(path).map_err(|e| CoreError::io(path, e))?;
        for ent in rd {
            let ent = ent.map_err(|e| CoreError::io(path, e))?;
            let name = ent.file_name().to_string_lossy().into_owned();
            let meta = ent.metadata().map_err(|e| CoreError::io(path, e))?;
            let full = join(path, &name);
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            out.push(Entry {
                name,
                is_dir: meta.is_dir(),
                size: meta.len(),
                locked: self.is_locked(&full).unwrap_or(false),
                mtime,
            });
        }
        Ok(out)
    }

    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    fn is_dir(&self, path: &str) -> bool {
        std::path::Path::new(path).is_dir()
    }

    #[cfg(target_os = "macos")]
    fn is_locked(&self, path: &str) -> Result<bool> {
        use std::os::macos::fs::MetadataExt;
        let m = std::fs::metadata(path).map_err(|e| CoreError::io(path, e))?;
        Ok(m.st_flags() & UF_IMMUTABLE != 0)
    }

    #[cfg(not(target_os = "macos"))]
    fn is_locked(&self, _path: &str) -> Result<bool> {
        // TODO(windows): map to the read-only file attribute.
        Ok(false)
    }

    #[cfg(target_os = "macos")]
    fn set_locked(&self, path: &str, locked: bool) -> Result<()> {
        use std::os::macos::fs::MetadataExt;
        let m = std::fs::metadata(path).map_err(|e| CoreError::io(path, e))?;
        let mut flags = m.st_flags();
        if locked {
            flags |= UF_IMMUTABLE;
        } else {
            flags &= !UF_IMMUTABLE;
        }
        let c = std::ffi::CString::new(path)
            .map_err(|_| CoreError::Other(format!("path has interior NUL: {path}")))?;
        let rc = unsafe { libc::chflags(c.as_ptr(), flags) };
        if rc != 0 {
            return Err(CoreError::io(path, std::io::Error::last_os_error()));
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    fn set_locked(&self, _path: &str, _locked: bool) -> Result<()> {
        // TODO(windows): map to the read-only file attribute.
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        if self.exists(to) {
            return Err(CoreError::TargetExists(to.to_string()));
        }
        std::fs::rename(from, to).map_err(|e| CoreError::io(from, e))
    }

    fn make_dir_all(&self, path: &str) -> Result<()> {
        std::fs::create_dir_all(path).map_err(|e| CoreError::io(path, e))
    }

    fn copy(&self, from: &str, to: &str) -> Result<()> {
        if self.exists(to) {
            return Err(CoreError::TargetExists(to.to_string()));
        }
        std::fs::copy(from, to)
            .map(|_| ())
            .map_err(|e| CoreError::io(from, e))
    }

    fn remove(&self, path: &str) -> Result<()> {
        std::fs::remove_file(path).map_err(|e| CoreError::io(path, e))
    }

    fn remove_dir(&self, path: &str) -> Result<()> {
        // `remove_dir` (not `remove_dir_all`) refuses a non-empty directory, so
        // an undo that expects an empty folder can never delete real audio.
        std::fs::remove_dir(path).map_err(|e| CoreError::io(path, e))
    }

    fn read_bytes(&self, path: &str) -> Result<Vec<u8>> {
        std::fs::read(path).map_err(|e| CoreError::io(path, e))
    }

    fn write_bytes(&self, path: &str, bytes: &[u8]) -> Result<()> {
        std::fs::write(path, bytes).map_err(|e| CoreError::io(path, e))
    }
}

// ---- in-memory fake (tests) -------------------------------------------------

#[derive(Debug, Clone)]
struct Node {
    is_dir: bool,
    size: u64,
    locked: bool,
    mtime: i64,
    /// File bytes, when set via `write_bytes`. `touch` leaves this empty (tests
    /// that only care about size/paths don't need real content).
    content: Vec<u8>,
}

/// A simple in-memory filesystem for tests. Paths are '/'-separated strings.
#[derive(Default)]
pub struct MemFs {
    nodes: RefCell<BTreeMap<String, Node>>,
}

impl MemFs {
    pub fn new() -> Self {
        MemFs {
            nodes: RefCell::new(BTreeMap::new()),
        }
    }

    fn norm(path: &str) -> String {
        path.trim_end_matches('/').to_string()
    }

    fn ensure_dirs(&self, dir: &str) {
        let mut cur = String::new();
        for part in dir.trim_matches('/').split('/') {
            if part.is_empty() {
                continue;
            }
            cur = if cur.is_empty() {
                format!("/{part}")
            } else {
                format!("{cur}/{part}")
            };
            self.nodes.borrow_mut().entry(cur.clone()).or_insert(Node {
                is_dir: true,
                size: 0,
                locked: false,
                mtime: 0,
                content: Vec::new(),
            });
        }
    }

    /// Test helper: create a file with the given size and lock state.
    pub fn touch(&self, path: &str, size: u64, locked: bool) {
        self.touch_at(path, size, locked, 0);
    }

    /// Test helper: like [`touch`](Self::touch) but with an explicit mtime
    /// (Unix seconds), so recency-ordering can be exercised.
    pub fn touch_at(&self, path: &str, size: u64, locked: bool, mtime: i64) {
        let p = Self::norm(path);
        self.ensure_dirs(parent(&p));
        self.nodes.borrow_mut().insert(
            p,
            Node {
                is_dir: false,
                size,
                locked,
                mtime,
                content: Vec::new(),
            },
        );
    }

    /// Test helper: create a directory (and ancestors).
    pub fn mkdir(&self, path: &str) {
        self.ensure_dirs(&Self::norm(path));
    }

    /// Test helper: snapshot of all file paths currently present, sorted.
    pub fn files(&self) -> Vec<String> {
        self.nodes
            .borrow()
            .iter()
            .filter(|(_, n)| !n.is_dir)
            .map(|(k, _)| k.clone())
            .collect()
    }
}

impl FileSystem for MemFs {
    fn list_dir(&self, path: &str) -> Result<Vec<Entry>> {
        let p = Self::norm(path);
        if !self.is_dir(&p) {
            return Err(CoreError::NotFound(p));
        }
        let nodes = self.nodes.borrow();
        let mut out = Vec::new();
        for (k, n) in nodes.iter() {
            if parent(k) == p && k != &p {
                out.push(Entry {
                    name: basename(k).to_string(),
                    is_dir: n.is_dir,
                    size: n.size,
                    locked: n.locked,
                    mtime: n.mtime,
                });
            }
        }
        Ok(out)
    }

    fn exists(&self, path: &str) -> bool {
        self.nodes.borrow().contains_key(&Self::norm(path))
    }

    fn is_dir(&self, path: &str) -> bool {
        self.nodes
            .borrow()
            .get(&Self::norm(path))
            .map(|n| n.is_dir)
            .unwrap_or(false)
    }

    fn is_locked(&self, path: &str) -> Result<bool> {
        self.nodes
            .borrow()
            .get(&Self::norm(path))
            .map(|n| n.locked)
            .ok_or_else(|| CoreError::NotFound(path.to_string()))
    }

    fn set_locked(&self, path: &str, locked: bool) -> Result<()> {
        let p = Self::norm(path);
        let mut nodes = self.nodes.borrow_mut();
        match nodes.get_mut(&p) {
            Some(n) => {
                n.locked = locked;
                Ok(())
            }
            None => Err(CoreError::NotFound(p)),
        }
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let from = Self::norm(from);
        let to = Self::norm(to);
        if self.exists(&to) {
            return Err(CoreError::TargetExists(to));
        }
        self.ensure_dirs(parent(&to));
        let mut nodes = self.nodes.borrow_mut();
        // Move the node itself plus every descendant, so renaming a directory
        // carries its contents just like `std::fs::rename` does on disk.
        let child_prefix = format!("{from}/");
        let affected: Vec<String> = nodes
            .keys()
            .filter(|k| **k == from || k.starts_with(&child_prefix))
            .cloned()
            .collect();
        if affected.is_empty() {
            return Err(CoreError::NotFound(from));
        }
        for old in affected {
            let node = nodes.remove(&old).expect("key just listed");
            let new = if old == from {
                to.clone()
            } else {
                format!("{to}{}", &old[from.len()..])
            };
            nodes.insert(new, node);
        }
        Ok(())
    }

    fn make_dir_all(&self, path: &str) -> Result<()> {
        self.ensure_dirs(&Self::norm(path));
        Ok(())
    }

    fn copy(&self, from: &str, to: &str) -> Result<()> {
        let from = Self::norm(from);
        let to = Self::norm(to);
        if self.exists(&to) {
            return Err(CoreError::TargetExists(to));
        }
        let node = self
            .nodes
            .borrow()
            .get(&from)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(from.clone()))?;
        self.ensure_dirs(parent(&to));
        self.nodes.borrow_mut().insert(to, node);
        Ok(())
    }

    fn remove(&self, path: &str) -> Result<()> {
        let p = Self::norm(path);
        if self.nodes.borrow_mut().remove(&p).is_none() {
            return Err(CoreError::NotFound(p));
        }
        Ok(())
    }

    fn remove_dir(&self, path: &str) -> Result<()> {
        let p = Self::norm(path);
        let prefix = format!("{p}/");
        if self.nodes.borrow().keys().any(|k| k.starts_with(&prefix)) {
            return Err(CoreError::Other(format!("directory not empty: {p}")));
        }
        match self.nodes.borrow_mut().remove(&p) {
            Some(n) if n.is_dir => Ok(()),
            Some(n) => {
                // Put it back; it wasn't a directory.
                self.nodes.borrow_mut().insert(p.clone(), n);
                Err(CoreError::Other(format!("not a directory: {p}")))
            }
            None => Err(CoreError::NotFound(p)),
        }
    }

    fn read_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let p = Self::norm(path);
        self.nodes
            .borrow()
            .get(&p)
            .filter(|n| !n.is_dir)
            .map(|n| n.content.clone())
            .ok_or_else(|| CoreError::NotFound(p))
    }

    fn write_bytes(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let p = Self::norm(path);
        self.ensure_dirs(parent(&p));
        let mut nodes = self.nodes.borrow_mut();
        let locked = nodes.get(&p).map(|n| n.locked).unwrap_or(false);
        nodes.insert(
            p,
            Node {
                is_dir: false,
                size: bytes.len() as u64,
                locked,
                mtime: 0,
                content: bytes.to_vec(),
            },
        );
        Ok(())
    }
}
