//! File → video (SPEC §4.1).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use image::GrayImage;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::split::{SplitPolicy, Timeline, videos_needed};
use super::{
    VideoToolOptions, hex, make_codec, manifest_codec, output_stem, settings_bytes,
    symbol_size_for, video_file_name,
};
use crate::container::{FrameKind, FrameRecord, RECORD_OVERHEAD, compute_set_id};
use crate::fec::{DEFAULT_SURVIVE_MARGIN, FecPlan, encode_block, plan_survive_lost_videos};
use crate::layout::{Layout, max_tiles};
use crate::manifest::{FORMAT_VERSION, FileInfo, Manifest, VideoPlan};
use crate::params::{CodecParams, LayoutParams};
use crate::progress::{CancelToken, Event, ProgressSink, Stage};
use crate::video::VideoWriter;
use crate::video::ffmpeg::{FfmpegConfig, FfmpegWriter};
use crate::{Error, Result};

/// Encoding settings (SPEC §13.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncodeOptions {
    pub codec: CodecParams,
    /// Resolution, fps, repeat count, tiles. `tiles == (0, 0)` means "as many
    /// as fit"; the grid codec always uses `(1, 1)`.
    pub layout: LayoutParams,
    /// Repair overhead in thousandths (150 = 15%).
    pub repair_permille: u16,
    /// Largest RaptorQ source block, in bytes (SPEC §7.6).
    pub max_block_bytes: u64,
    /// How the packets are divided into videos (SPEC §9.4).
    #[serde(default)]
    pub split: SplitPolicy,
    /// Raise the repair ratio so the file can be rebuilt even if any this many
    /// whole videos are missing; 0 = off (SPEC §7.5).
    #[serde(default)]
    pub survive_lost_videos: u16,
    pub lead_in_secs: f64,
    pub manifest_interval_secs: f64,
    pub lead_out_secs: f64,
    /// Withhold the file name and metadata (SPEC §6.5).
    pub no_name: bool,
    /// Overwrite existing output videos.
    pub force: bool,
    /// Rendering threads; `None` = rayon's global pool (all cores).
    #[serde(default)]
    pub threads: Option<usize>,
    pub tools: VideoToolOptions,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        EncodeOptions {
            codec: CodecParams::default(),
            layout: LayoutParams::default(),
            repair_permille: 150,
            max_block_bytes: 64 << 20,
            split: SplitPolicy::default(),
            survive_lost_videos: 0,
            lead_in_secs: 2.0,
            manifest_interval_secs: 10.0,
            lead_out_secs: 1.0,
            no_name: false,
            force: false,
            threads: None,
            tools: VideoToolOptions::default(),
        }
    }
}

/// One written video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputVideo {
    pub index: u16,
    pub path: PathBuf,
    /// Distinct pictures (each shown `repeat` times).
    pub pictures: u64,
    pub frames: u64,
    pub duration_secs: f64,
    /// File size, when the writer produced a file.
    pub bytes: Option<u64>,
}

/// What `encode` produced (SPEC §12.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncodeReport {
    pub set_id: String,
    pub file: FileInfo,
    pub codec: CodecParams,
    pub layout: LayoutParams,
    pub tile_capacity: usize,
    pub symbol_size: u16,
    pub source_blocks: u16,
    pub source_symbols: u64,
    pub repair_symbols: u64,
    pub packets: u64,
    pub manifest_parts: usize,
    pub videos: Vec<OutputVideo>,
    /// File bytes per second of video, over all videos.
    pub payload_bytes_per_sec: f64,
}

/// Creates a writer for a *staging* path with frames of `layout`'s size and
/// fps.
///
/// The path is an empty file this operation just created next to the final
/// destination, named with the destination's `.mp4` extension. The factory
/// must write the finished video to exactly that path (overwriting is fine)
/// and must not delete it, nor touch the final destination: `encode_with`
/// publishes the staging file only after the writer finished and the
/// operation was not cancelled, and removes it on every failure. Validate
/// backend settings before creating any process or file where possible.
pub type WriterFactory<'a> = dyn FnMut(&Path, &LayoutParams) -> Result<Box<dyn VideoWriter>> + 'a;

/// Encode `input` into video(s) in `out_dir` through ffmpeg.
pub fn encode(
    input: &Path,
    out_dir: &Path,
    opts: &EncodeOptions,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<EncodeReport> {
    validate(opts)?;
    FfmpegWriter::validate_settings(
        opts.layout.width,
        opts.layout.height,
        opts.layout.fps,
        &opts.tools.x264,
    )?;
    let cfg = FfmpegConfig::discover(opts.tools.ffmpeg.as_deref())?;
    let x264 = opts.tools.x264.clone();
    let mut factory = |path: &Path, l: &LayoutParams| -> Result<Box<dyn VideoWriter>> {
        Ok(Box::new(FfmpegWriter::create(
            &cfg, path, l.width, l.height, l.fps, &x264,
        )?))
    };
    encode_with(input, out_dir, opts, &mut factory, progress, cancel)
}

/// Encode with a caller-supplied writer factory (tests, other backends).
pub fn encode_with(
    input: &Path,
    out_dir: &Path,
    opts: &EncodeOptions,
    factory: &mut WriterFactory<'_>,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<EncodeReport> {
    encode_inner(input, out_dir, opts, factory, progress, cancel)
}

fn encode_inner(
    input: &Path,
    out_dir: &Path,
    opts: &EncodeOptions,
    factory: &mut WriterFactory<'_>,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<EncodeReport> {
    validate(opts)?;
    let pool = match opts.threads {
        Some(n) => Some(
            rayon::ThreadPoolBuilder::new()
                .num_threads(n.max(1))
                .build()
                .map_err(|e| Error::InvalidInput(format!("thread pool: {e}")))?,
        ),
        None => None,
    };
    let io_err = |source| Error::IoPath {
        path: input.to_path_buf(),
        source,
    };
    let meta = std::fs::metadata(input).map_err(io_err)?;
    if !meta.is_file() {
        return Err(Error::InvalidInput(format!(
            "{} is not a regular file",
            input.display()
        )));
    }
    let file_len = meta.len();

    // 1. Hash.
    let sha256 = hash_file(input, file_len, progress, cancel)?;

    // 2. Codec and layout.
    let layout_params = resolve_layout(opts)?;
    let codec = make_codec(&opts.codec, &layout_params)?;
    let layout = Layout::new(&layout_params, codec.tile_size())?;
    let slots = layout.slots();

    // 3. Manifest sizing, FEC plan and the split into videos. The repair
    // ratio, the video count and the manifest size depend on each other, so
    // they are settled together (SPEC §7.5, §9.4).
    let symbol_size = symbol_size_for(codec.tile_capacity())?;
    let (mcodec, mlayout) = manifest_codec(&layout_params)?;
    let max_body = mcodec.tile_capacity() - RECORD_OVERHEAD;
    let created_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file_info = file_info(input, &meta, file_len, sha256, opts.no_name);
    let timeline_for = |nv: u64, plan: &crate::fec::FecPlan| -> Result<Timeline> {
        // Worst-case sequence numbers keep the estimate on the safe side.
        let probe: Vec<VideoPlan> = (0..nv)
            .map(|i| VideoPlan {
                index: i.min(u64::from(u16::MAX)) as u16,
                first_seq: u32::MAX,
                last_seq: u32::MAX,
            })
            .collect();
        let m = Manifest {
            format_version: FORMAT_VERSION,
            tool_version: env!("CARGO_PKG_VERSION").to_string(),
            set_id: [0xff; 8],
            created_unix,
            file: file_info.clone(),
            codec: opts.codec.clone(),
            layout: layout_params.clone(),
            fec: plan.params(),
            videos: probe,
        };
        let parts = m.to_parts(max_body)?.len();
        let cycle = parts.div_ceil(mlayout.slots()) as u64;
        Ok(Timeline::new(
            &layout_params,
            slots,
            opts.lead_in_secs,
            opts.lead_out_secs,
            opts.manifest_interval_secs,
            cycle,
        ))
    };
    let video_limit_secs = opts.split.limit_secs(&layout_params);
    let failure = std::cell::RefCell::new(None);
    let videos_for = |total: u64| -> u32 {
        let r = (|| -> Result<u64> {
            let secs = match (&opts.split, video_limit_secs) {
                (SplitPolicy::Videos { count }, _) => return Ok(u64::from(*count)),
                (_, Some(secs)) => secs,
                (_, None) => unreachable!("limits always give seconds"),
            };
            // More videos mean a longer manifest; iterate until it settles.
            let probe_plan = FecPlan::new(file_len, symbol_size, opts.max_block_bytes, 0)?;
            let mut nv = 1u64;
            loop {
                let t = timeline_for(nv, &probe_plan)?;
                let budget = t.packet_budget_for_secs(secs, layout_params.fps);
                let need = videos_needed(total, budget)?;
                if need <= nv {
                    return Ok(nv);
                }
                if need > u64::from(u16::MAX) {
                    return Err(Error::InvalidInput(format!(
                        "the file needs {need} videos; at most {} are supported",
                        u16::MAX
                    )));
                }
                nv = need;
            }
        })();
        match r {
            Ok(n) => n as u32,
            Err(e) => {
                failure.borrow_mut().get_or_insert(e);
                1
            }
        }
    };
    let survive = usize::from(opts.survive_lost_videos);
    let margin = if survive > 0 {
        DEFAULT_SURVIVE_MARGIN
    } else {
        0
    };
    let sp = plan_survive_lost_videos(
        file_len,
        symbol_size,
        opts.max_block_bytes,
        opts.repair_permille,
        survive,
        margin,
        videos_for,
    );
    if let Some(e) = failure.into_inner() {
        return Err(e);
    }
    let sp = sp?;
    let plan = sp.plan;
    let total_packets = plan.total_packets();
    if total_packets > u64::from(u32::MAX) {
        return Err(Error::InvalidInput(
            "file needs more than 2^32 packets; use a larger codec capacity".into(),
        ));
    }
    if u64::from(sp.num_videos) > total_packets || sp.num_videos > u32::from(u16::MAX) {
        return Err(Error::InvalidInput(format!(
            "cannot split {total_packets} packets into {} videos",
            sp.num_videos
        )));
    }
    let video_count = sp.num_videos as u16;
    let timeline = timeline_for(u64::from(video_count), &plan)?;
    let repair_permille = plan.repair_permille();

    // 4. Set identity and manifest.
    let settings = settings_bytes(
        &opts.codec,
        &layout_params,
        symbol_size,
        repair_permille,
        opts.max_block_bytes,
        video_count,
    )?;
    let set_id = compute_set_id(&sha256, &settings);
    let videos: Vec<VideoPlan> = sp
        .videos
        .iter()
        .enumerate()
        .map(|(i, r)| VideoPlan {
            index: i as u16,
            first_seq: r.start as u32,
            last_seq: (r.end - 1) as u32,
        })
        .collect();
    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        set_id,
        created_unix,
        file: file_info.clone(),
        codec: opts.codec.clone(),
        layout: layout_params.clone(),
        fec: plan.params(),
        videos: videos.clone(),
    };

    // Output paths; refuse to overwrite before doing any heavy work.
    let stem = output_stem(input, opts.no_name, &set_id);
    let paths: Vec<PathBuf> = videos
        .iter()
        .map(|v| out_dir.join(video_file_name(&stem, v.index, video_count)))
        .collect();
    if !opts.force
        && let Some(p) = paths.iter().find(|p| p.exists())
    {
        return Err(Error::InvalidInput(format!(
            "{} already exists (use force to overwrite)",
            p.display()
        )));
    }

    // 5. Packets into the spool, in transmission order (SPEC §7.4, §7.6).
    let spool = build_spool(input, &plan, out_dir, progress, cancel)?;

    // 6. Manifest pictures (SPEC §6.4).
    let parts = manifest.to_parts(max_body)?;
    let manifest_parts = parts.len();

    // 7. Videos.
    let mut outputs: Vec<OutputVideo> = Vec::new();
    let written = (|| -> Result<()> {
        for (video, path) in videos.iter().zip(&paths) {
            cancel.check()?;
            progress.event(Event::VideoStarted {
                index: Some(video.index),
                path: path.clone(),
            });
            let mpics = manifest_pictures(
                &parts,
                &set_id,
                video.index,
                video_count,
                mcodec.as_ref(),
                &mlayout,
            )?;
            let job = VideoJob {
                path,
                video,
                video_count,
                set_id,
                layout_params: &layout_params,
                layout: &layout,
                codec: codec.as_ref(),
                spool: &spool,
                slots,
                manifest_pics: &mpics,
                timeline,
                opts,
                pool: pool.as_ref(),
            };
            outputs.push(write_video(&job, factory, progress, cancel)?);
        }
        Ok(())
    })();
    if let Err(e) = written {
        // A partial set is of no use: remove the videos already published.
        for o in &outputs {
            let _ = std::fs::remove_file(&o.path);
        }
        return Err(e);
    }

    let total_secs: f64 = outputs.iter().map(|o| o.duration_secs).sum();
    Ok(EncodeReport {
        set_id: hex(&set_id),
        file: file_info,
        codec: opts.codec.clone(),
        layout: layout_params,
        tile_capacity: codec.tile_capacity(),
        symbol_size,
        source_blocks: plan.num_blocks() as u16,
        source_symbols: plan.total_source_symbols(),
        repair_symbols: plan.total_repair_symbols(),
        packets: total_packets,
        manifest_parts,
        videos: outputs,
        payload_bytes_per_sec: if total_secs > 0.0 {
            file_len as f64 / total_secs
        } else {
            0.0
        },
    })
}

fn validate(opts: &EncodeOptions) -> Result<()> {
    let l = &opts.layout;
    if l.fps == 0 || l.repeat == 0 {
        return Err(Error::InvalidInput(
            "fps and repeat must be at least 1".into(),
        ));
    }
    for (name, v) in [
        ("lead-in", opts.lead_in_secs),
        ("manifest interval", opts.manifest_interval_secs),
        ("lead-out", opts.lead_out_secs),
    ] {
        if !v.is_finite() || v < 0.0 {
            return Err(Error::InvalidInput(format!("{name} must be >= 0 seconds")));
        }
    }
    Ok(())
}

/// Fill in the tile grid: `(1, 1)` for the grid codec, all that fit for QR
/// when `(0, 0)` (automatic) was given. A non-zero QR tile count is an
/// explicit constraint and is kept as is. Direct encoding and simulation
/// sweeps share this function so they fit tiles identically.
pub(crate) fn resolve_layout(opts: &EncodeOptions) -> Result<LayoutParams> {
    let mut l = opts.layout.clone();
    match opts.codec {
        CodecParams::Grid { .. } => l.tiles = (1, 1),
        CodecParams::Qr { .. } => {
            if l.tiles == (0, 0) {
                let probe = make_codec(&opts.codec, &l)?;
                l.tiles = max_tiles(l.width, l.height, probe.tile_size());
                if l.tiles.0 == 0 || l.tiles.1 == 0 {
                    return Err(Error::InvalidInput(format!(
                        "a QR tile doesn't fit in {}x{}",
                        l.width, l.height
                    )));
                }
            }
        }
    }
    Ok(l)
}

fn hash_file(
    input: &Path,
    len: u64,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<[u8; 32]> {
    progress.event(Event::StageStarted {
        stage: Stage::Hashing,
        total: Some(len),
    });
    let mut f = File::open(input).map_err(|source| Error::IoPath {
        path: input.to_path_buf(),
        source,
    })?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        cancel.check()?;
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done += n as u64;
        progress.event(Event::Progress {
            stage: Stage::Hashing,
            done,
            total: Some(len),
        });
    }
    progress.event(Event::StageFinished {
        stage: Stage::Hashing,
    });
    Ok(h.finalize().into())
}

fn file_info(
    input: &Path,
    meta: &std::fs::Metadata,
    size: u64,
    sha256: [u8; 32],
    no_name: bool,
) -> FileInfo {
    if no_name {
        return FileInfo {
            name: None,
            size,
            sha256,
            modified_unix: None,
            unix_mode: None,
        };
    }
    let name = input
        .file_name()
        .map(|n| crate::sanitize::sanitize_file_name(&n.to_string_lossy()));
    let modified_unix = meta
        .modified()
        .ok()
        .map(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        });
    #[cfg(unix)]
    let unix_mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let unix_mode = None;
    FileInfo {
        name,
        size,
        sha256,
        modified_unix,
        unix_mode,
    }
}

/// Fixed-size packet records addressed by sequence number (SPEC §7.6): in
/// memory for small sets, otherwise a temporary file in the output folder.
enum Spool {
    Memory(Vec<u8>),
    File(tempfile::NamedTempFile),
}

struct PacketSpool {
    store: Spool,
    packet_len: usize,
}

impl PacketSpool {
    fn new(total_packets: u64, packet_len: usize, memory_limit: u64, dir: &Path) -> Result<Self> {
        let bytes = total_packets * packet_len as u64;
        let store = if bytes <= memory_limit {
            Spool::Memory(vec![0u8; bytes as usize])
        } else {
            let f = tempfile::Builder::new()
                .prefix(".df2v-spool-")
                .tempfile_in(dir)
                .map_err(|source| Error::IoPath {
                    path: dir.to_path_buf(),
                    source,
                })?;
            f.as_file().set_len(bytes)?;
            Spool::File(f)
        };
        Ok(PacketSpool { store, packet_len })
    }

    fn put(&mut self, seq: u64, packet: &[u8]) -> Result<()> {
        debug_assert_eq!(packet.len(), self.packet_len);
        let off = seq * self.packet_len as u64;
        match &mut self.store {
            Spool::Memory(v) => {
                let o = off as usize;
                v[o..o + packet.len()].copy_from_slice(packet);
            }
            Spool::File(f) => {
                let f = f.as_file_mut();
                f.seek(SeekFrom::Start(off))?;
                f.write_all(packet)?;
            }
        }
        Ok(())
    }

    /// Packets `first..first + count`, concatenated.
    fn get_range(&self, first: u64, count: usize) -> Result<Vec<u8>> {
        let off = first * self.packet_len as u64;
        let len = count * self.packet_len;
        match &self.store {
            Spool::Memory(v) => Ok(v[off as usize..off as usize + len].to_vec()),
            Spool::File(f) => {
                let mut file = f.as_file();
                file.seek(SeekFrom::Start(off))?;
                let mut buf = vec![0u8; len];
                file.read_exact(&mut buf)?;
                Ok(buf)
            }
        }
    }
}

fn build_spool(
    input: &Path,
    plan: &FecPlan,
    dir: &Path,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<PacketSpool> {
    let order = plan.transmission_order();
    // seq_of[block][index] = position in the transmission order.
    let mut seq_of: Vec<Vec<u32>> = (0..plan.num_blocks())
        .map(|b| vec![0; plan.block_packets(b) as usize])
        .collect();
    for (seq, r) in order.iter().enumerate() {
        seq_of[r.block as usize][r.index as usize] = seq as u32;
    }
    drop(order);

    let total = plan.num_blocks() as u64;
    progress.event(Event::StageStarted {
        stage: Stage::Fec,
        total: Some(total),
    });
    let mut spool = PacketSpool::new(plan.total_packets(), plan.packet_len(), 64 << 20, dir)?;
    let mut f = File::open(input).map_err(|source| Error::IoPath {
        path: input.to_path_buf(),
        source,
    })?;
    for (b, seqs) in seq_of.iter().enumerate() {
        cancel.check()?;
        let range = plan.block_byte_range(b);
        let mut data = vec![0u8; (range.end - range.start) as usize];
        f.seek(SeekFrom::Start(range.start))?;
        f.read_exact(&mut data)?;
        let packets = encode_block(plan, b, &data)?;
        for (i, p) in packets.iter().enumerate() {
            spool.put(u64::from(seqs[i]), p)?;
        }
        progress.event(Event::Progress {
            stage: Stage::Fec,
            done: b as u64 + 1,
            total: Some(total),
        });
    }
    progress.event(Event::StageFinished { stage: Stage::Fec });
    Ok(spool)
}

/// One full cycle of manifest pictures: parts spread over the slots, every
/// slot filled (parts repeat if there are fewer parts than slots).
fn manifest_pictures(
    parts: &[Vec<u8>],
    set_id: &[u8; 8],
    video_index: u16,
    video_count: u16,
    codec: &dyn crate::codec::FrameCodec,
    layout: &Layout,
) -> Result<Vec<GrayImage>> {
    let tiles: Vec<GrayImage> = parts
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let rec = FrameRecord {
                kind: FrameKind::Manifest,
                flags: 0,
                set_id: *set_id,
                seq: i as u32,
                video_index,
                video_count,
                body: body.clone(),
            }
            .encode()?;
            codec.render(&rec)
        })
        .collect::<Result<_>>()?;
    let slots = layout.slots();
    let pictures = tiles.len().div_ceil(slots);
    (0..pictures)
        .map(|p| {
            let picked: Vec<GrayImage> = (0..slots)
                .map(|s| tiles[(p * slots + s) % tiles.len()].clone())
                .collect();
            layout.compose(&picked)
        })
        .collect()
}

struct VideoJob<'a> {
    path: &'a Path,
    video: &'a VideoPlan,
    video_count: u16,
    set_id: [u8; 8],
    layout_params: &'a LayoutParams,
    layout: &'a Layout,
    codec: &'a dyn crate::codec::FrameCodec,
    spool: &'a PacketSpool,
    slots: usize,
    manifest_pics: &'a [GrayImage],
    timeline: Timeline,
    opts: &'a EncodeOptions,
    /// Rendering pool when `threads` was set; otherwise the global pool.
    pool: Option<&'a rayon::ThreadPool>,
}

/// Creates the staging file for `dest`: an empty file next to it, created
/// exclusively (never an existing file), keeping the `.mp4` extension. The
/// returned path deletes the file when dropped unless persisted.
fn stage_path(dest: &Path) -> Result<tempfile::TempPath> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = dest.parent().filter(|d| !d.as_os_str().is_empty());
    let dir = dir.unwrap_or_else(|| Path::new("."));
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out".into());
    let ext = dest
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mp4".into());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    for _ in 0..100 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let cand = dir.join(format!(
            ".{name}.df2v-stage-{}-{nanos}-{n}.{ext}",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&cand)
        {
            Ok(_) => {
                return tempfile::TempPath::try_from_path(cand.clone())
                    .map_err(|source| Error::IoPath { path: cand, source });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(source) => return Err(Error::IoPath { path: cand, source }),
        }
    }
    Err(Error::InvalidInput(format!(
        "could not create a staging file beside {}",
        dest.display()
    )))
}

/// Move the finished staging file to `dest`. With `force` an existing file is
/// replaced atomically; without it an existing file is never touched, even if
/// it appeared after the preflight check. The staging file is removed on
/// failure.
fn publish(stage: tempfile::TempPath, dest: &Path, force: bool) -> Result<()> {
    let r = if force {
        stage.persist(dest).map_err(|e| e.error)
    } else {
        stage.persist_noclobber(dest).map_err(|e| e.error)
    };
    r.map_err(|source| {
        if source.kind() == std::io::ErrorKind::AlreadyExists {
            Error::InvalidInput(format!(
                "{} already exists (use force to overwrite)",
                dest.display()
            ))
        } else {
            Error::IoPath {
                path: dest.to_path_buf(),
                source,
            }
        }
    })
}

/// A video writer that shows each picture `repeat` times.
struct Out<'a> {
    cancel: &'a CancelToken,
    writer: Box<dyn VideoWriter>,
    repeat: u32,
    pictures: u64,
    manifest: &'a [GrayImage],
}

impl Out<'_> {
    fn put(&mut self, pic: &GrayImage) -> Result<()> {
        self.cancel.check()?;
        for _ in 0..self.repeat {
            self.writer.write_frame(pic)?;
        }
        self.pictures += 1;
        Ok(())
    }

    /// `count` manifest pictures, cycling through the full set.
    fn manifest_run(&mut self, count: u64) -> Result<()> {
        let m = self.manifest;
        for i in 0..count {
            self.put(&m[(i % m.len() as u64) as usize])?;
        }
        Ok(())
    }
}

/// Pictures rendered in parallel per batch.
const RENDER_BATCH: usize = 32;

fn write_video(
    job: &VideoJob<'_>,
    factory: &mut WriterFactory<'_>,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<OutputVideo> {
    let l = job.layout_params;
    let t = &job.timeline;
    debug_assert_eq!(t.cycle, job.manifest_pics.len() as u64);
    let (cycle, lead_in, lead_out, interval) = (
        job.manifest_pics.len() as u64,
        t.lead_in,
        t.lead_out,
        t.interval,
    );

    // Owned staging file; removed on drop unless published.
    let stage = stage_path(job.path)?;
    let mut writer = factory(&stage, l)?;
    writer.set_cancel(cancel);
    let mut out = Out {
        cancel,
        writer,
        repeat: l.repeat,
        pictures: 0,
        manifest: job.manifest_pics,
    };

    out.manifest_run(lead_in)?;

    let first = u64::from(job.video.first_seq);
    let last = u64::from(job.video.last_seq);
    let count = last - first + 1;
    let data_pictures = count.div_ceil(job.slots as u64);
    progress.event(Event::StageStarted {
        stage: Stage::Writing,
        total: Some(data_pictures),
    });
    let mut done = 0u64;
    let mut since_manifest = 0u64;
    while done < data_pictures {
        cancel.check()?;
        let batch = (data_pictures - done).min(RENDER_BATCH as u64);
        let seq0 = first + done * job.slots as u64;
        let seq_end = (seq0 + batch * job.slots as u64).min(last + 1);
        let raw = job.spool.get_range(seq0, (seq_end - seq0) as usize)?;
        let plen = job.spool.packet_len;
        let render = || -> Result<Vec<GrayImage>> {
            (0..batch as usize)
                .into_par_iter()
                .map(|p| -> Result<GrayImage> {
                    let s0 = seq0 + (p * job.slots) as u64;
                    let s1 = (s0 + job.slots as u64).min(seq_end);
                    let tiles = (s0..s1)
                        .map(|seq| {
                            let i = (seq - seq0) as usize;
                            let rec = FrameRecord {
                                kind: FrameKind::Packet,
                                flags: 0,
                                set_id: job.set_id,
                                seq: seq as u32,
                                video_index: job.video.index,
                                video_count: job.video_count,
                                body: raw[i * plen..(i + 1) * plen].to_vec(),
                            }
                            .encode()?;
                            job.codec.render(&rec)
                        })
                        .collect::<Result<Vec<_>>>()?;
                    job.layout.compose(&tiles)
                })
                .collect::<Result<_>>()
        };
        let pics = match job.pool {
            Some(p) => p.install(render)?,
            None => render()?,
        };
        for pic in &pics {
            if since_manifest == interval {
                out.manifest_run(cycle)?;
                since_manifest = 0;
            }
            out.put(pic)?;
            since_manifest += 1;
        }
        done += batch;
        progress.event(Event::Progress {
            stage: Stage::Writing,
            done,
            total: Some(data_pictures),
        });
    }

    out.manifest_run(lead_out)?;
    let pictures = out.pictures;
    cancel.check()?;
    out.writer.finish()?;
    cancel.check()?;
    publish(stage, job.path, job.opts.force)?;
    progress.event(Event::StageFinished {
        stage: Stage::Writing,
    });

    let frames = pictures * u64::from(l.repeat);
    Ok(OutputVideo {
        index: job.video.index,
        path: job.path.to_path_buf(),
        pictures,
        frames,
        duration_secs: frames as f64 / f64::from(l.fps),
        bytes: std::fs::metadata(job.path).ok().map(|m| m.len()),
    })
}
