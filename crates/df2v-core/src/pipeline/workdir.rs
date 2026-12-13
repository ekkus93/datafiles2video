//! Work directory: decoding progress kept between runs (SPEC §12.2).
//!
//! Layout:
//! - `index.json`: format version, `set_id` and the videos seen.
//! - `manifest.bin`: the serialized manifest (postcard, as in the videos).
//! - `packets.log`: every unique packet as its raw frame-record bytes, appended
//!   one after another. Each record carries its own CRC-32, so a torn or
//!   corrupt tail is detected on reopen and dropped.
//! - `.lock`: held by the one process using the directory.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::hex;
use crate::container::{FrameRecord, HEADER_LEN, RECORD_OVERHEAD};
use crate::manifest::Manifest;
use crate::{Error, Result};

const INDEX: &str = "index.json";
const INDEX_TMP: &str = "index.json.tmp";
const MANIFEST: &str = "manifest.bin";
const MANIFEST_TMP: &str = "manifest.bin.tmp";
const LOG: &str = "packets.log";
const LOCK: &str = ".lock";
const INDEX_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Index {
    version: u32,
    set_id: String,
    videos_seen: Vec<u16>,
}

/// Removes the lock file when dropped, on every exit path.
struct LockGuard {
    path: PathBuf,
}

impl LockGuard {
    fn acquire(dir: &Path) -> Result<Self> {
        let path = dir.join(LOCK);
        for attempt in 0..2 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "{}", std::process::id());
                    return Ok(LockGuard { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt == 0 && lock_is_stale(&path) {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    return Err(Error::InvalidInput(format!(
                        "work directory {} is in use by another df2v process \
                         (if none is running, delete {})",
                        dir.display(),
                        path.display()
                    )));
                }
                Err(source) => return Err(Error::IoPath { path, source }),
            }
        }
        unreachable!("the second attempt always returns")
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The lock names a process that no longer exists (Linux only; elsewhere
/// the lock is never considered stale).
fn lock_is_stale(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        return false;
    };
    Path::new("/proc").is_dir() && !Path::new(&format!("/proc/{pid}")).exists()
}

/// What an existing work directory holds besides the packet log.
pub(super) struct Loaded {
    pub manifest: Manifest,
    pub videos_seen: Vec<u16>,
}

/// An open, locked work directory.
pub(super) struct WorkDir {
    dir: PathBuf,
    _lock: Option<LockGuard>,
    log: Option<File>,
}

fn io_at(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::IoPath {
        path: path.to_path_buf(),
        source,
    }
}

/// Read the index and manifest; `None` if the directory holds no progress yet.
pub(super) fn load(dir: &Path) -> Result<Option<Loaded>> {
    let index_path = dir.join(INDEX);
    let text = match std::fs::read_to_string(&index_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_at(&index_path)(e)),
    };
    let index: Index = serde_json::from_str(&text)
        .map_err(|e| Error::Format(format!("{}: {e}", index_path.display())))?;
    if index.version != INDEX_VERSION {
        return Err(Error::Format(format!(
            "{}: unsupported work directory version {}",
            index_path.display(),
            index.version
        )));
    }
    let mpath = dir.join(MANIFEST);
    let bytes = std::fs::read(&mpath).map_err(io_at(&mpath))?;
    let manifest = Manifest::from_bytes(&bytes)?;
    if hex(&manifest.set_id) != index.set_id {
        return Err(Error::Format(format!(
            "work directory {} is inconsistent: manifest and index name different sets",
            dir.display()
        )));
    }
    Ok(Some(Loaded {
        manifest,
        videos_seen: index.videos_seen,
    }))
}

/// Call `f` for each intact record of the log, stopping at the first torn or
/// corrupt one. Returns `(bytes of intact records, file length)`.
pub(super) fn scan_log(
    dir: &Path,
    mut f: impl FnMut(FrameRecord) -> Result<()>,
) -> Result<(u64, u64)> {
    let path = dir.join(LOG);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(io_at(&path)(e)),
    };
    let total = file.metadata().map_err(io_at(&path))?.len();
    let mut r = BufReader::new(file);
    let mut good = 0u64;
    loop {
        let mut head = [0u8; HEADER_LEN];
        if r.read_exact(&mut head).is_err() {
            break;
        }
        let body_len = usize::from(u16::from_le_bytes([head[24], head[25]]));
        let mut buf = Vec::with_capacity(RECORD_OVERHEAD + body_len);
        buf.extend_from_slice(&head);
        buf.resize(RECORD_OVERHEAD + body_len, 0);
        if r.read_exact(&mut buf[HEADER_LEN..]).is_err() {
            break;
        }
        let Ok(rec) = FrameRecord::parse(&buf) else {
            break;
        };
        f(rec)?;
        good += buf.len() as u64;
    }
    Ok((good, total))
}

impl WorkDir {
    /// Create the folder if needed and take its lock.
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(io_at(dir))?;
        let lock = LockGuard::acquire(dir)?;
        Ok(WorkDir {
            dir: dir.to_path_buf(),
            _lock: Some(lock),
            log: None,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Drop everything after `len` bytes of the log.
    pub fn truncate_log(&mut self, len: u64) -> Result<()> {
        let path = self.dir.join(LOG);
        let f = OpenOptions::new()
            .write(true)
            .open(&path)
            .map_err(io_at(&path))?;
        f.set_len(len).map_err(io_at(&path))?;
        f.sync_all().map_err(io_at(&path))
    }

    /// Store the manifest, start an empty log, then write the index.
    pub fn store_manifest(&mut self, m: &Manifest, videos_seen: &[u16]) -> Result<()> {
        let tmp = self.dir.join(MANIFEST_TMP);
        let dest = self.dir.join(MANIFEST);
        write_synced(&tmp, &m.to_bytes()?)?;
        std::fs::rename(&tmp, &dest).map_err(io_at(&dest))?;
        let log_path = self.dir.join(LOG);
        let log = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&log_path)
            .map_err(io_at(&log_path))?;
        self.log = Some(log);
        self.write_index(m, videos_seen)
    }

    /// Append one packet record (unbuffered: a crash leaves at most a torn tail).
    pub fn append(&mut self, rec: &FrameRecord) -> Result<()> {
        let bytes = rec.encode()?;
        let path = self.dir.join(LOG);
        if self.log.is_none() {
            self.log = Some(
                OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&path)
                    .map_err(io_at(&path))?,
            );
        }
        let log = self.log.as_mut().expect("just opened");
        log.write_all(&bytes).map_err(io_at(&path))
    }

    /// fsync the log and rewrite the index (after each video).
    pub fn sync(&mut self, m: &Manifest, videos_seen: &[u16]) -> Result<()> {
        if let Some(log) = &self.log {
            log.sync_all().map_err(io_at(&self.dir.join(LOG)))?;
        }
        self.write_index(m, videos_seen)
    }

    fn write_index(&self, m: &Manifest, videos_seen: &[u16]) -> Result<()> {
        let index = Index {
            version: INDEX_VERSION,
            set_id: hex(&m.set_id),
            videos_seen: videos_seen.to_vec(),
        };
        let text = serde_json::to_vec_pretty(&index)
            .map_err(|e| Error::Format(format!("index serialization failed: {e}")))?;
        let tmp = self.dir.join(INDEX_TMP);
        let dest = self.dir.join(INDEX);
        write_synced(&tmp, &text)?;
        std::fs::rename(&tmp, &dest).map_err(io_at(&dest))
    }

    /// Delete the files this module wrote and the (then empty) folder.
    pub fn destroy(mut self) -> Result<()> {
        self.log = None;
        for name in [INDEX, INDEX_TMP, MANIFEST, MANIFEST_TMP, LOG] {
            let p = self.dir.join(name);
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_at(&p)(e)),
            }
        }
        self._lock = None; // removes the lock file
        std::fs::remove_dir(&self.dir).map_err(io_at(&self.dir))
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = File::create(path).map_err(io_at(path))?;
    f.write_all(bytes).map_err(io_at(path))?;
    f.sync_all().map_err(io_at(path))
}
