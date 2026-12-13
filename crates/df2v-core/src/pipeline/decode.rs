//! Video → file, incrementally (SPEC §4.2, §12.1, §12.2).

use std::collections::{BTreeSet, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use image::GrayImage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::workdir::{self, WorkDir};
use super::{DecodeStats, DecodeStatus, VideoToolOptions, hex, make_codec, manifest_codec_params};
use crate::codec::FrameCodec;
use crate::codec::qr::QrCodec;
use crate::container::{FrameKind, FrameRecord};
use crate::fec::{FecDecoder, PushOutcome};
use crate::manifest::{FileInfo, Manifest, ManifestAssembler};
use crate::progress::{CancelToken, Event, ProgressSink, Stage};
use crate::video::VideoReader;
use crate::video::ffmpeg::{FfmpegConfig, FfmpegReader};
use crate::{Error, Result};

/// Decoding settings (SPEC §13.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodeOptions {
    /// Explicit output file (`-o`). Otherwise the manifest's name in `out_dir`.
    pub output: Option<PathBuf>,
    /// Folder for the output when `output` is `None`.
    pub out_dir: PathBuf,
    /// Overwrite an existing output file.
    pub force: bool,
    /// Restore modified time and Unix permissions (SPEC §6.5).
    pub restore_metadata: bool,
    /// Detection threads; `None` = available parallelism.
    pub threads: Option<usize>,
    /// Packets held while the manifest is still unknown.
    pub max_early_packets: usize,
    /// Delete the work directory after the output is written and verified
    /// (SPEC §12.2). Ignored without a work directory.
    pub clean_work_dir: bool,
    pub tools: VideoToolOptions,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions {
            output: None,
            out_dir: PathBuf::from("."),
            force: false,
            restore_metadata: true,
            threads: None,
            max_early_packets: 4096,
            clean_work_dir: false,
            tools: VideoToolOptions::default(),
        }
    }
}

/// Result of [`Decoder::add_video`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddVideoReport {
    pub path: PathBuf,
    /// The video's index in its set, if any record named it.
    pub video_index: Option<u16>,
    pub frames_read: u64,
    pub tiles_decoded: u64,
    /// Unique packets this video added.
    pub new_packets: u64,
    pub status: DecodeStatus,
}

/// Result of [`Decoder::finish`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodeReport {
    pub path: PathBuf,
    pub file: FileInfo,
    /// Modified time / permissions were restored.
    pub metadata_restored: bool,
    /// The work directory was deleted (`clean_work_dir`).
    pub work_dir_removed: bool,
    pub status: DecodeStatus,
}

/// Frames without any decoded tile kept for a second look once the manifest
/// (and so the data codec) is known.
const MAX_STASHED_FRAMES: usize = 32;

/// Incremental decoder: feed it videos in any order, then `finish`.
pub struct Decoder {
    opts: DecodeOptions,
    pub(super) st: State,
}

#[derive(Default)]
pub(super) struct State {
    assembler: ManifestAssembler,
    assembler_set: Option<[u8; 8]>,
    manifest: Option<Manifest>,
    fec: Option<FecDecoder>,
    seen: HashSet<u32>,
    early: Vec<FrameRecord>,
    videos_seen: BTreeSet<u16>,
    stats: DecodeStats,
    partial: Option<tempfile::NamedTempFile>,
    data_codec: Option<Arc<dyn FrameCodec>>,
    /// Frames with nothing decoded before the data codec was known.
    stash_frames: Vec<GrayImage>,
    /// Where progress is kept between runs, if anywhere.
    wd: Option<WorkDir>,
    /// Warning to deliver through the next progress sink.
    pending_warning: Option<String>,
}

impl Decoder {
    pub fn new(opts: DecodeOptions) -> Result<Self> {
        Ok(Decoder {
            opts,
            st: State::default(),
        })
    }

    /// Decode with progress kept in `dir` (SPEC §12.2). A new or empty folder
    /// starts fresh; otherwise the stored manifest and packets are reloaded,
    /// so videos can be added over several runs. A torn log tail is dropped.
    /// Fails if another process holds the folder.
    pub fn open_work_dir(dir: &Path, opts: DecodeOptions) -> Result<Self> {
        let mut wd = WorkDir::open(dir)?;
        let mut st = State::default();
        if let Some(loaded) = workdir::load(dir)? {
            st.start(loaded.manifest, &opts, true)?;
            st.videos_seen.extend(loaded.videos_seen);
            let (good, total) = workdir::scan_log(dir, |rec| st.replay(rec))?;
            if total > good {
                wd.truncate_log(good)?;
                st.pending_warning = Some(format!(
                    "work directory {}: dropped {} bytes of damaged data at the end of the packet log",
                    dir.display(),
                    total - good
                ));
            }
        }
        st.wd = Some(wd);
        Ok(Decoder { opts, st })
    }

    /// Status of the work directory at `dir`, read-only: no lock is taken,
    /// nothing is written and ffmpeg is not needed. `Error::InvalidInput` if
    /// the folder holds no df2v progress.
    pub fn work_dir_status(dir: &Path) -> Result<DecodeStatus> {
        let loaded = workdir::load(dir)?.ok_or_else(|| {
            Error::InvalidInput(format!(
                "{} is not a df2v work directory (no progress stored yet)",
                dir.display()
            ))
        })?;
        let mut st = State::default();
        st.start(loaded.manifest, &DecodeOptions::default(), false)?;
        st.videos_seen.extend(loaded.videos_seen);
        workdir::scan_log(dir, |rec| st.replay(rec))?;
        Ok(st.status())
    }

    /// Current progress.
    pub fn status(&self) -> DecodeStatus {
        self.st.status()
    }

    /// Read every frame of the video at `path` through ffmpeg.
    pub fn add_video(
        &mut self,
        path: &Path,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<AddVideoReport> {
        let cfg = FfmpegConfig::discover(self.opts.tools.ffmpeg.as_deref())?;
        let reader = FfmpegReader::open(&cfg, path)?;
        self.add_video_with(Box::new(reader), path, progress, cancel)
    }

    /// Read every frame from `reader` (tests, other backends). `path` is only
    /// used for reporting.
    pub fn add_video_with(
        &mut self,
        mut reader: Box<dyn VideoReader + Send>,
        path: &Path,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<AddVideoReport> {
        reader.set_cancel(cancel);
        self.st.flush_warning(progress);
        progress.event(Event::VideoStarted {
            index: None,
            path: path.to_path_buf(),
        });
        let total = reader.info().frame_count;
        progress.event(Event::StageStarted {
            stage: Stage::Reading,
            total,
        });
        let before_packets = self.st.stats.packets_unique;
        let before_tiles = self.st.stats.tiles_decoded;
        let before_incompatible = self.st.stats.records_incompatible;
        let threads = self
            .opts
            .threads
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(2, |n| n.get()))
            .max(1);

        let manifest_qr: Arc<dyn FrameCodec> =
            Arc::new(QrCodec::new(manifest_codec_params())?.with_expected_tiles(1));
        let data_codec = Arc::new(RwLock::new(self.st.data_codec.clone()));
        let (frame_tx, frame_rx) = sync_channel::<GrayImage>(threads * 2);
        let frame_rx = Arc::new(Mutex::new(frame_rx));
        let (res_tx, res_rx) = sync_channel::<Detected>(threads * 4);

        let mut video_index = None;
        let mut frames_read = 0u64;
        let mut collect_err: Option<Error> = None;

        let reader_result = std::thread::scope(|s| {
            let reader_handle = s.spawn(move || -> Result<u64> {
                let mut n = 0u64;
                for frame in reader {
                    cancel.check()?;
                    if frame_tx.send(frame?).is_err() {
                        break;
                    }
                    n += 1;
                }
                Ok(n)
            });
            for _ in 0..threads {
                let rx = Arc::clone(&frame_rx);
                let tx = res_tx.clone();
                let mq = Arc::clone(&manifest_qr);
                let dc = Arc::clone(&data_codec);
                s.spawn(move || worker(&rx, &tx, mq.as_ref(), &dc));
            }
            drop(frame_rx);
            drop(res_tx);

            for det in res_rx.iter() {
                frames_read += 1;
                if cancel.is_cancelled() {
                    collect_err = Some(Error::Cancelled);
                    break;
                }
                let had_codec = self.st.data_codec.is_some();
                let r = self.st.absorb(&det.tiles, &self.opts, &mut video_index);
                if let Err(e) = r {
                    collect_err = Some(e);
                    break;
                }
                if let Some(f) = det.frame
                    && let Err(e) = self.st.returned_frame(f, &self.opts, &mut video_index)
                {
                    collect_err = Some(e);
                    break;
                }
                if !had_codec && self.st.data_codec.is_some() {
                    *data_codec.write().expect("codec lock") = self.st.data_codec.clone();
                    if let Err(e) = self.st.replay_stash(&self.opts, &mut video_index) {
                        collect_err = Some(e);
                        break;
                    }
                }
                if frames_read.is_multiple_of(30) {
                    progress.event(Event::Progress {
                        stage: Stage::Reading,
                        done: frames_read,
                        total,
                    });
                }
            }
            // Dropping the receiver stops the workers, which drops the frame
            // receiver and lets the reader thread finish.
            drop(res_rx);
            reader_handle.join().expect("reader thread panicked")
        });
        self.st.stash_frames.clear();
        // Whatever happened, keep the packets gathered so far.
        let synced = self.st.sync_work_dir();
        if let Some(e) = collect_err {
            return Err(e);
        }
        reader_result?;
        synced?;
        if self.st.wd.is_some()
            && video_index.is_none()
            && self.st.stats.records_incompatible > before_incompatible
        {
            return Err(Error::InvalidInput(format!(
                "{} belongs to a different set than the work directory (set {})",
                path.display(),
                self.st
                    .manifest
                    .as_ref()
                    .map_or_else(String::new, |m| hex(&m.set_id)),
            )));
        }
        self.st.stats.frames_read += frames_read;
        progress.event(Event::StageFinished {
            stage: Stage::Reading,
        });
        Ok(AddVideoReport {
            path: path.to_path_buf(),
            video_index,
            frames_read,
            tiles_decoded: self.st.stats.tiles_decoded - before_tiles,
            new_packets: self.st.stats.packets_unique - before_packets,
            status: self.status(),
        })
    }

    /// Verify and write the output file (SPEC §13.4). Fails with
    /// `Error::Incomplete` while blocks are missing.
    pub fn finish(mut self, progress: &dyn ProgressSink) -> Result<DecodeReport> {
        self.st.flush_warning(progress);
        let status = self.st.status();
        let manifest = match (&self.st.manifest, status.complete) {
            (Some(m), true) => m.clone(),
            (None, _) => return Err(Error::ManifestMissing),
            _ => return Err(Error::Incomplete(Box::new(status))),
        };
        let partial = self.st.partial.take().ok_or(Error::ManifestMissing)?;

        progress.event(Event::StageStarted {
            stage: Stage::Verifying,
            total: Some(manifest.file.size),
        });
        let actual = hash_open_file(partial.as_file())?;
        progress.event(Event::StageFinished {
            stage: Stage::Verifying,
        });
        if actual != manifest.file.sha256 {
            return Err(Error::IntegrityMismatch {
                expected: hex(&manifest.file.sha256),
                actual: hex(&actual),
            });
        }

        let target = self.target_path(&manifest);
        let persisted = if self.opts.force {
            partial.persist(&target)
        } else {
            if target.exists() {
                return Err(Error::InvalidInput(format!(
                    "{} already exists (use force to overwrite)",
                    target.display()
                )));
            }
            partial.persist_noclobber(&target)
        };
        let file = persisted.map_err(|e| Error::IoPath {
            path: target.clone(),
            source: e.error,
        })?;
        drop(file);
        let metadata_restored =
            restore_metadata(&target, &manifest.file, self.opts.restore_metadata)?;
        // The file is written and verified: only now may the work directory go.
        let mut work_dir_removed = false;
        if self.opts.clean_work_dir
            && let Some(wd) = self.st.wd.take()
        {
            let dir = wd.dir().to_path_buf();
            match wd.destroy() {
                Ok(()) => work_dir_removed = true,
                Err(e) => progress.event(Event::Warning {
                    message: format!("could not remove work directory {}: {e}", dir.display()),
                }),
            }
        }
        Ok(DecodeReport {
            path: target,
            file: manifest.file.clone(),
            metadata_restored,
            work_dir_removed,
            status: self.st.status(),
        })
    }

    fn target_path(&self, m: &Manifest) -> PathBuf {
        if let Some(p) = &self.opts.output {
            return p.clone();
        }
        let name = match &m.file.name {
            Some(n) => crate::sanitize::sanitize_file_name(n),
            None => format!("df2v-{}.bin", hex(&m.set_id)),
        };
        self.opts.out_dir.join(name)
    }
}

/// What one worker found in one frame.
struct Detected {
    tiles: Vec<Vec<u8>>,
    /// The frame itself, returned only when nothing was found and the data
    /// codec isn't known yet (it may be a grid frame).
    frame: Option<GrayImage>,
}

fn worker(
    rx: &Mutex<Receiver<GrayImage>>,
    tx: &std::sync::mpsc::SyncSender<Detected>,
    manifest_qr: &dyn FrameCodec,
    data_codec: &RwLock<Option<Arc<dyn FrameCodec>>>,
) {
    loop {
        let frame = match rx.lock().expect("frame queue lock").recv() {
            Ok(f) => f,
            Err(_) => return,
        };
        let codec = data_codec.read().expect("codec lock").clone();
        let mut tiles = match &codec {
            Some(c) => c.detect(&frame),
            None => Vec::new(),
        };
        if tiles.is_empty() {
            tiles = manifest_qr.detect(&frame);
        }
        let frame = (tiles.is_empty() && codec.is_none()).then_some(frame);
        if tx.send(Detected { tiles, frame }).is_err() {
            return;
        }
    }
}

impl State {
    fn status(&self) -> DecodeStatus {
        let (videos_expected, videos_missing) = match &self.manifest {
            Some(m) => {
                let n = m.videos.len() as u16;
                let missing = (0..n).filter(|i| !self.videos_seen.contains(i)).collect();
                (Some(n), missing)
            }
            None => (None, Vec::new()),
        };
        let fec = self.fec.as_ref().map(|f| f.status());
        DecodeStatus {
            manifest_found: self.manifest.is_some(),
            set_id: self.manifest.as_ref().map(|m| hex(&m.set_id)),
            file: self.manifest.as_ref().map(|m| m.file.clone()),
            videos_expected,
            videos_seen: self.videos_seen.iter().copied().collect(),
            videos_missing,
            complete: fec.as_ref().is_some_and(|f| f.complete),
            fec,
            stats: self.stats.clone(),
        }
    }

    /// Process the tiles decoded from one frame.
    fn absorb(
        &mut self,
        tiles: &[Vec<u8>],
        opts: &DecodeOptions,
        video_index: &mut Option<u16>,
    ) -> Result<()> {
        for bytes in tiles {
            self.stats.tiles_decoded += 1;
            let Ok(rec) = FrameRecord::parse(bytes) else {
                self.stats.records_rejected += 1;
                continue;
            };
            self.record(rec, opts, video_index)?;
        }
        Ok(())
    }

    fn record(
        &mut self,
        rec: FrameRecord,
        opts: &DecodeOptions,
        video_index: &mut Option<u16>,
    ) -> Result<()> {
        if let Some(m) = &self.manifest {
            if rec.check_against(&m.set_id, m.videos.len() as u16).is_err() {
                self.stats.records_incompatible += 1;
                return Ok(());
            }
            self.videos_seen.insert(rec.video_index);
            video_index.get_or_insert(rec.video_index);
        }
        match rec.kind {
            FrameKind::Manifest => {
                self.stats.manifest_records += 1;
                if self.manifest.is_none() {
                    self.manifest_part(&rec, opts, video_index)?;
                }
            }
            FrameKind::Packet => {
                if self.manifest.is_some() {
                    self.packet(&rec, true)?;
                } else if self.early.len() < opts.max_early_packets {
                    self.early.push(rec);
                } else {
                    self.stats.packets_dropped_early += 1;
                }
            }
        }
        Ok(())
    }

    fn manifest_part(
        &mut self,
        rec: &FrameRecord,
        opts: &DecodeOptions,
        video_index: &mut Option<u16>,
    ) -> Result<()> {
        if self.assembler_set != Some(rec.set_id) {
            self.assembler = ManifestAssembler::new();
            self.assembler_set = Some(rec.set_id);
        }
        match self.assembler.add_part(rec.seq, &rec.body) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(_) => {
                self.assembler = ManifestAssembler::new();
                return Ok(());
            }
        }
        let Ok(Some(m)) = self.assembler.finish() else {
            self.assembler = ManifestAssembler::new();
            return Ok(());
        };
        if m.set_id != rec.set_id {
            self.assembler = ManifestAssembler::new();
            return Ok(());
        }
        self.start(m, opts, true)?;
        if let Some(wd) = self.wd.as_mut() {
            let manifest = self.manifest.as_ref().expect("just started");
            wd.store_manifest(manifest, &[])?;
        }
        // Count this record's video and replay held packets.
        self.videos_seen.insert(rec.video_index);
        video_index.get_or_insert(rec.video_index);
        for r in std::mem::take(&mut self.early) {
            self.record(r, opts, video_index)?;
        }
        Ok(())
    }

    fn flush_warning(&mut self, progress: &dyn ProgressSink) {
        if let Some(message) = self.pending_warning.take() {
            progress.event(Event::Warning { message });
        }
    }

    /// Re-apply a stored packet (work directory reload): counted and decoded
    /// like a new one, but not written to the log again.
    fn replay(&mut self, rec: FrameRecord) -> Result<()> {
        let Some(m) = &self.manifest else {
            return Ok(());
        };
        if rec.kind != FrameKind::Packet
            || rec.check_against(&m.set_id, m.videos.len() as u16).is_err()
        {
            return Ok(());
        }
        self.videos_seen.insert(rec.video_index);
        self.packet(&rec, false)
    }

    /// Persist progress after a video (log fsync, index with videos seen).
    fn sync_work_dir(&mut self) -> Result<()> {
        let (Some(wd), Some(m)) = (self.wd.as_mut(), self.manifest.as_ref()) else {
            return Ok(());
        };
        let seen: Vec<u16> = self.videos_seen.iter().copied().collect();
        wd.sync(m, &seen)
    }

    /// The manifest is known: set up FEC, the data codec and (with
    /// `with_output`) the output file.
    fn start(&mut self, m: Manifest, opts: &DecodeOptions, with_output: bool) -> Result<()> {
        let fec = FecDecoder::new(&m.fec)?;
        let codec = make_codec(&m.codec, &m.layout)?;
        if with_output {
            self.partial = Some(Self::partial_file(&m, opts)?);
        }
        self.fec = Some(fec);
        self.data_codec = Some(codec);
        self.manifest = Some(m);
        Ok(())
    }

    fn partial_file(m: &Manifest, opts: &DecodeOptions) -> Result<tempfile::NamedTempFile> {
        let dir = match &opts.output {
            Some(p) => p
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".")),
            None => opts.out_dir.clone(),
        };
        let partial = tempfile::Builder::new()
            .prefix(".df2v-partial-")
            .tempfile_in(&dir)
            .map_err(|source| Error::IoPath {
                path: dir.clone(),
                source,
            })?;
        partial.as_file().set_len(m.file.size)?;
        Ok(partial)
    }

    fn packet(&mut self, rec: &FrameRecord, persist: bool) -> Result<()> {
        if !self.seen.insert(rec.seq) {
            self.stats.records_duplicate += 1;
            return Ok(());
        }
        let fec = self.fec.as_mut().expect("manifest known");
        match fec.push_packet(&rec.body) {
            Ok(outcome) => {
                self.stats.packets_unique += 1;
                if let PushOutcome::BlockDecoded(b) = outcome
                    && let Some(p) = self.partial.as_mut()
                {
                    let f = p.as_file_mut();
                    f.seek(SeekFrom::Start(b.offset))?;
                    f.write_all(&b.data)?;
                }
                if persist && let Some(wd) = self.wd.as_mut() {
                    wd.append(rec)?;
                }
            }
            Err(_) => {
                self.seen.remove(&rec.seq);
                self.stats.records_rejected += 1;
            }
        }
        Ok(())
    }

    /// A worker found nothing in `frame` without knowing the data codec. If
    /// the codec has become known since, read the frame with it now;
    /// otherwise keep it for later. (Checking the collector's state alone
    /// would drop frames that raced with the manifest.)
    pub(super) fn returned_frame(
        &mut self,
        frame: GrayImage,
        opts: &DecodeOptions,
        video_index: &mut Option<u16>,
    ) -> Result<()> {
        match self.data_codec.clone() {
            Some(codec) => {
                let tiles = codec.detect(&frame);
                self.absorb(&tiles, opts, video_index)
            }
            None => {
                self.stash(frame);
                Ok(())
            }
        }
    }

    fn stash(&mut self, frame: GrayImage) {
        if self.stash_frames.len() < MAX_STASHED_FRAMES {
            self.stash_frames.push(frame);
        }
    }

    /// Re-detect stashed frames with the data codec, now that it's known.
    fn replay_stash(&mut self, opts: &DecodeOptions, video_index: &mut Option<u16>) -> Result<()> {
        let Some(codec) = self.data_codec.clone() else {
            return Ok(());
        };
        for f in std::mem::take(&mut self.stash_frames) {
            let tiles = codec.detect(&f);
            self.absorb(&tiles, opts, video_index)?;
        }
        Ok(())
    }
}

fn hash_open_file(f: &std::fs::File) -> Result<[u8; 32]> {
    let mut f = f;
    f.seek(SeekFrom::Start(0))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// Apply stored modified time and permissions (SPEC §6.5). Without stored
/// permissions, Unix files get `0o644` (temp files start as `0o600`).
///
/// The timestamp is set first, through a writable handle, because the final
/// mode may be read-only (e.g. `0o444`) and reopening for write would then
/// fail. The mode (masked to `0o777`) is applied last.
fn restore_metadata(path: &Path, info: &FileInfo, restore: bool) -> Result<bool> {
    let io = |source| Error::IoPath {
        path: path.to_path_buf(),
        source,
    };
    let mut restored = false;
    if restore && let Some(secs) = info.modified_unix {
        let t = if secs >= 0 {
            UNIX_EPOCH + Duration::from_secs(secs as u64)
        } else {
            UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs())
        };
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(io)?;
        f.set_modified(t).map_err(io)?;
        restored = true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = match (restore, info.unix_mode) {
            (true, Some(m)) => {
                restored = true;
                m & 0o777
            }
            _ => 0o644,
        };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(io)?;
    }
    Ok(restored)
}

#[cfg(all(test, unix))]
mod restore_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn info(mode: Option<u32>, mtime: Option<i64>) -> FileInfo {
        FileInfo {
            name: None,
            size: 1,
            sha256: [0; 32],
            modified_unix: mtime,
            unix_mode: mode,
        }
    }

    fn file() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        std::fs::write(&p, b"x").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        (d, p)
    }

    fn mode_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn mtime_of(p: &Path) -> u64 {
        std::fs::metadata(p)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn read_only_mode_with_mtime() {
        let (_d, p) = file();
        assert!(restore_metadata(&p, &info(Some(0o444), Some(1_000_000_000)), true).unwrap());
        assert_eq!(mode_of(&p), 0o444);
        assert_eq!(mtime_of(&p), 1_000_000_000);
    }

    #[test]
    fn writable_mode_and_mask() {
        let (_d, p) = file();
        assert!(restore_metadata(&p, &info(Some(0o4755), Some(1_000_000_001)), true).unwrap());
        assert_eq!(mode_of(&p), 0o755);
        assert_eq!(mtime_of(&p), 1_000_000_001);
    }

    #[test]
    fn absent_metadata_uses_fallback_and_reports_false() {
        let (_d, p) = file();
        assert!(!restore_metadata(&p, &info(None, None), true).unwrap());
        assert_eq!(mode_of(&p), 0o644);
    }

    #[test]
    fn opt_out_ignores_stored_values() {
        let (_d, p) = file();
        let before = mtime_of(&p);
        assert!(!restore_metadata(&p, &info(Some(0o444), Some(1_000_000_000)), false).unwrap());
        assert_eq!(mode_of(&p), 0o644);
        assert_eq!(mtime_of(&p), before);
    }

    #[test]
    fn errors_carry_the_path() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("missing");
        let e = restore_metadata(&p, &info(Some(0o444), Some(5)), true).unwrap_err();
        assert!(e.to_string().contains("missing"), "{e}");
    }
}
