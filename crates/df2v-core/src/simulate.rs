//! Local YouTube-like round trips and parameter sweeps (SPEC §11).
//!
//! [`simulate`] encodes a file, recompresses the video with each requested
//! [`Profile`] (SPEC §11.2), decodes the result and reports statistics
//! (SPEC §11.4). [`sweep`] repeats this over a grid of candidate settings and
//! ranks the settings that survive every profile.
//!
//! Everything is written into temporary folders; the input is only read.
//!
//! # Profiles on non-1080p frames
//! Profile numbers are defined for a 1920x1080 frame. For other frame sizes
//! the bitrate scales with the pixel count (constant bits per pixel, with a
//! floor of [`MIN_KBPS`]) and the scaled-down height scales with the frame
//! height (`out_h = frame_h * scale_height / 1080`). A 640x640 test frame
//! through `yt-720p` is therefore downscaled to 427x427.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fec::BlockStatus;
use crate::params::{CodecParams, QrEcc};
use crate::pipeline::{
    DecodeOptions, DecodeStatus, Decoder, EncodeOptions, EncodeReport, encode, resolve_layout,
};
use crate::progress::{CancelToken, Event, ProgressSink};
use crate::video::ffmpeg::{FfmpegConfig, probe_video, transcode};
use crate::{Error, Result};

/// Lowest bitrate a scaled profile will ask for, in kbit/s.
pub const MIN_KBPS: u32 = 50;
/// Warn when a profile's output bitrate exceeds its target by this factor.
const OVERSHOOT_WARN: f64 = 1.5;
/// Frame size the profile bitrates are quoted for.
const REF_PIXELS: f64 = 1920.0 * 1080.0;
/// Frame height the `scale_height` values are quoted for.
const REF_HEIGHT: f64 = 1080.0;

// ---------------------------------------------------------------------------
// Profiles (SPEC §11.2)
// ---------------------------------------------------------------------------

/// Video codec used by a transcode step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepCodec {
    /// libx264, `-preset veryfast`.
    H264,
    /// libvpx-vp9, `-deadline realtime -cpu-used 8 -row-mt 1`.
    Vp9,
    /// libaom-av1, `-cpu-used 8` (slow).
    Av1,
}

impl StepCodec {
    fn extension(self) -> &'static str {
        match self {
            StepCodec::H264 => "mp4",
            StepCodec::Vp9 | StepCodec::Av1 => "mkv",
        }
    }
}

/// One recompression step: one ffmpeg run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub codec: StepCodec,
    /// Target bitrate in kbit/s for a 1080p frame (scaled with pixel count).
    pub kbps: u32,
    /// Scale the frame to this height (quoted for a 1080 line frame, scaled
    /// with the real frame height) before encoding.
    pub scale_height: Option<u32>,
    /// Scale back to the original frame size after `scale_height`, before
    /// encoding. When false the decoder sees the smaller frames.
    pub scale_back: bool,
    /// Change the frame rate (drops or repeats frames).
    pub fps: Option<u32>,
    /// Extra ffmpeg output arguments, appended last.
    pub extra_args: Vec<String>,
}

impl Step {
    fn new(codec: StepCodec, kbps: u32) -> Self {
        Step {
            codec,
            kbps,
            scale_height: None,
            scale_back: false,
            fps: None,
            extra_args: Vec::new(),
        }
    }

    /// Bitrate asked for, in kbit/s, for input frames of `width`x`height`.
    pub fn target_kbps(&self, width: u32, height: u32) -> u32 {
        scaled_kbps(self.kbps, width, height)
    }

    /// ffmpeg output arguments for frames of `width`x`height`.
    pub fn ffmpeg_args(&self, width: u32, height: u32) -> Vec<String> {
        let kbps = self.target_kbps(width, height);
        let mut filters: Vec<String> = Vec::new();
        if let Some(fps) = self.fps {
            filters.push(format!("fps={fps}"));
        }
        if let Some(target) = self.scale_height {
            let h = even((f64::from(height) * f64::from(target) / REF_HEIGHT).round() as u32);
            let w =
                even((f64::from(width) * f64::from(h) / f64::from(height.max(1))).round() as u32);
            filters.push(format!("scale={w}:{h}:flags=bicubic"));
            if self.scale_back {
                filters.push(format!("scale={width}:{height}:flags=bicubic"));
            }
        }
        filters.push("format=yuv420p".into());

        let mut a: Vec<String> = vec!["-vf".into(), filters.join(",")];
        let s = |x: &str| x.to_string();
        match self.codec {
            StepCodec::H264 => a.extend(
                [
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-g",
                    "60",
                    "-b:v",
                    &format!("{kbps}k"),
                    "-maxrate",
                    &format!("{}k", kbps * 3 / 2),
                    "-bufsize",
                    &format!("{}k", kbps * 2),
                ]
                .map(s),
            ),
            StepCodec::Vp9 => a.extend(
                [
                    "-c:v",
                    "libvpx-vp9",
                    "-deadline",
                    "realtime",
                    "-cpu-used",
                    "8",
                    "-row-mt",
                    "1",
                    "-g",
                    "120",
                    "-b:v",
                    &format!("{kbps}k"),
                ]
                .map(s),
            ),
            StepCodec::Av1 => a.extend(
                [
                    "-c:v",
                    "libaom-av1",
                    "-cpu-used",
                    "8",
                    "-row-mt",
                    "1",
                    "-g",
                    "120",
                    "-b:v",
                    &format!("{kbps}k"),
                ]
                .map(s),
            ),
        }
        a.extend(["-an".to_string(), "-sn".to_string()]);
        a.extend(self.extra_args.iter().cloned());
        a
    }
}

fn even(v: u32) -> u32 {
    (v.max(2) + 1) & !1
}

/// Bitrate for a `width`x`height` frame given the 1080p `kbps`.
fn scaled_kbps(kbps: u32, width: u32, height: u32) -> u32 {
    let ratio = (f64::from(width) * f64::from(height)) / REF_PIXELS;
    ((f64::from(kbps) * ratio).round() as u32).max(MIN_KBPS)
}

/// A named list of transcode steps, applied in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub description: String,
    /// Empty means "no recompression".
    pub steps: Vec<Step>,
}

/// The built-in profile table (SPEC §11.2). Edit here to add or tune a
/// profile.
///
/// All bitrates are starting assumptions, to be calibrated against real
/// uploads (SPEC §11.3, milestone M9).
pub fn builtin_profiles() -> Vec<Profile> {
    let p = |name: &str, description: &str, steps: Vec<Step>| Profile {
        name: name.into(),
        description: description.into(),
        steps,
    };
    vec![
        p(
            "clean",
            "No recompression; checks the pipeline itself.",
            vec![],
        ),
        p(
            "yt-1080p-avc",
            "H.264 at about 4 Mbit/s, 1080p (assumed).",
            vec![Step::new(StepCodec::H264, 4000)],
        ),
        p(
            "yt-1080p-vp9",
            "VP9 at about 2.5 Mbit/s, 1080p (assumed).",
            vec![Step::new(StepCodec::Vp9, 2500)],
        ),
        p(
            "yt-720p",
            "Scale to 720p, VP9 at about 1.5 Mbit/s (assumed); the decoder sees 720p frames.",
            vec![Step {
                scale_height: Some(720),
                ..Step::new(StepCodec::Vp9, 1500)
            }],
        ),
        p(
            "harsh",
            "540p and back up, 30 to 25 fps, VP9 at about 0.8 Mbit/s (assumed).",
            vec![Step {
                scale_height: Some(540),
                scale_back: true,
                fps: Some(25),
                ..Step::new(StepCodec::Vp9, 800)
            }],
        ),
        p(
            "yt-1080p-av1",
            "AV1 at about 2 Mbit/s, 1080p (assumed). SLOW: libaom.",
            vec![Step::new(StepCodec::Av1, 2000)],
        ),
    ]
}

/// Profile names and one-line descriptions, for help output.
pub fn profile_list() -> Vec<(String, String)> {
    builtin_profiles()
        .into_iter()
        .map(|p| (p.name, p.description))
        .collect()
}

/// Look up a built-in profile by name.
pub fn parse_profile(name: &str) -> Result<Profile> {
    builtin_profiles()
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| {
            let names: Vec<String> = builtin_profiles().into_iter().map(|p| p.name).collect();
            Error::InvalidInput(format!(
                "unknown profile '{name}' (known: {})",
                names.join(", ")
            ))
        })
}

/// Profiles used when none are given: everything but the slow AV1 one.
pub fn default_profile_names() -> Vec<String> {
    ["clean", "yt-1080p-avc", "yt-1080p-vp9", "yt-720p", "harsh"]
        .map(String::from)
        .to_vec()
}

fn resolve_profiles(names: &[String], extra: &[Profile]) -> Result<Vec<Profile>> {
    if names.is_empty() {
        return Err(Error::InvalidInput("no profiles selected".into()));
    }
    names
        .iter()
        .map(|n| match extra.iter().find(|p| &p.name == n) {
            Some(p) => Ok(p.clone()),
            None => parse_profile(n),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Options and reports
// ---------------------------------------------------------------------------

/// Settings for [`simulate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimulateOptions {
    pub encode: EncodeOptions,
    /// Profile names (built-in or from `extra_profiles`).
    pub profiles: Vec<String>,
    /// Custom profiles, looked up before the built-in table.
    pub extra_profiles: Vec<Profile>,
    /// Decoder threads; `None` = available parallelism.
    pub decode_threads: Option<usize>,
    /// Parent folder for the temporary work folder; `None` = system default.
    pub temp_dir: Option<PathBuf>,
}

impl Default for SimulateOptions {
    fn default() -> Self {
        SimulateOptions {
            encode: EncodeOptions::default(),
            profiles: default_profile_names(),
            extra_profiles: Vec::new(),
            decode_threads: None,
            temp_dir: None,
        }
    }
}

/// Statistics for one profile (SPEC §11.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileResult {
    pub profile: String,
    /// The file was rebuilt and matches the input.
    pub success: bool,
    /// The rebuilt file's SHA-256 equals the input's. False when not rebuilt.
    pub sha_match: bool,
    pub manifest_found: bool,
    /// Frame size the decoder saw (after the profile), if probed.
    pub video_size: Option<(u32, u32)>,
    pub frames_read: u64,
    pub tiles_decoded: u64,
    pub records_rejected: u64,
    pub records_incompatible: u64,
    pub records_duplicate: u64,
    pub packets_unique: u64,
    /// Packets in the set.
    pub packets_total: u64,
    /// Fraction of the set's packets never received, 0..=1.
    pub packet_loss_rate: f64,
    /// Per-block counts from the decoder. `received_unique` stops growing
    /// once a block is rebuilt, so it is exact only for incomplete blocks.
    pub blocks: Vec<BlockStatus>,
    /// Smallest over blocks of (received - needed) / needed; negative when a
    /// block lacks packets. `None` when the manifest was not found.
    ///
    /// Exact while some block is incomplete. When every block is rebuilt the
    /// decoder no longer counts later packets per block, so this is the
    /// whole-set estimate `(packets_unique - sum needed) / sum needed`
    /// (`margin_is_estimate`).
    pub recovery_margin: Option<f64>,
    pub margin_is_estimate: bool,
    /// File bytes per second of video.
    pub payload_bytes_per_sec: f64,
    /// Size of the encoded videos in bytes.
    pub encoded_bytes: u64,
    /// Size of the transcoded videos in bytes (equals `encoded_bytes` for
    /// `clean`).
    pub transcoded_bytes: u64,
    /// Bitrate the profile's last step asked for, in kbit/s (`None` for
    /// `clean`).
    pub target_kbps: Option<u32>,
    /// Bitrate the transcoded videos actually have, in kbit/s. Encoders can
    /// overshoot the target badly on noise-like frames (libvpx does), which
    /// makes a profile gentler than its name says.
    pub actual_kbps: Option<f64>,
    pub transcode_secs: f64,
    pub decode_secs: f64,
    /// Why decoding failed, when it did (not an error of `simulate`).
    pub failure: Option<String>,
}

/// Result of [`simulate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimulateReport {
    pub input_bytes: u64,
    pub encode: EncodeReport,
    pub encoded_bytes: u64,
    pub encode_secs: f64,
    pub profiles: Vec<ProfileResult>,
}

impl SimulateReport {
    /// Every profile succeeded.
    pub fn all_succeeded(&self) -> bool {
        self.profiles.iter().all(|p| p.success)
    }
}

// ---------------------------------------------------------------------------
// simulate
// ---------------------------------------------------------------------------

/// Encode `input`, recompress with each profile, decode, compare
/// (SPEC §11.1). An incomplete decode is reported, not an error.
pub fn simulate(
    input: &Path,
    opts: &SimulateOptions,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<SimulateReport> {
    let profiles = resolve_profiles(&opts.profiles, &opts.extra_profiles)?;
    let cfg = FfmpegConfig::discover(opts.encode.tools.ffmpeg.as_deref())?;
    simulate_with(&cfg, input, opts, &opts.encode, &profiles, progress, cancel)
}

fn temp_folder(parent: Option<&Path>) -> Result<tempfile::TempDir> {
    let mut b = tempfile::Builder::new();
    let dir = match parent {
        Some(p) => b.prefix("df2v-sim-").tempdir_in(p),
        None => b.prefix("df2v-sim-").tempdir(),
    };
    dir.map_err(Error::from)
}

fn simulate_with(
    cfg: &FfmpegConfig,
    input: &Path,
    opts: &SimulateOptions,
    enc: &EncodeOptions,
    profiles: &[Profile],
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<SimulateReport> {
    cancel.check()?;
    let work = temp_folder(opts.temp_dir.as_deref())?;
    let enc_dir = work.path().join("encoded");
    std::fs::create_dir(&enc_dir)?;
    let enc_opts = EncodeOptions {
        force: true,
        ..enc.clone()
    };

    let t = Instant::now();
    let report = encode(input, &enc_dir, &enc_opts, progress, cancel)?;
    let encode_secs = t.elapsed().as_secs_f64();
    let encoded_bytes = report.videos.iter().map(|v| file_len(&v.path)).sum();
    let input_bytes = report.file.size;

    let mut results = Vec::with_capacity(profiles.len());
    for profile in profiles {
        cancel.check()?;
        results.push(run_profile(
            cfg,
            profile,
            &report,
            encoded_bytes,
            work.path(),
            opts,
            progress,
            cancel,
        )?);
    }
    Ok(SimulateReport {
        input_bytes,
        encode: report,
        encoded_bytes,
        encode_secs,
        profiles: results,
    })
}

fn file_len(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
fn run_profile(
    cfg: &FfmpegConfig,
    profile: &Profile,
    report: &EncodeReport,
    encoded_bytes: u64,
    work: &Path,
    opts: &SimulateOptions,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<ProfileResult> {
    let dec_dir = work.join(format!("decoded-{}", profile.name));
    std::fs::create_dir_all(&dec_dir)?;
    let mut decoder = Decoder::new(DecodeOptions {
        out_dir: dec_dir.clone(),
        threads: opts.decode_threads,
        tools: opts.encode.tools.clone(),
        force: true,
        restore_metadata: false,
        ..DecodeOptions::default()
    })?;

    // Transcode every video, then feed it to the decoder.
    let mut transcode_secs = 0.0;
    let mut decode_secs = 0.0;
    let mut transcoded_bytes = 0;
    let mut video_size = None;
    let mut failure = None;
    let mut target_kbps = None;
    for video in &report.videos {
        cancel.check()?;
        let (path, temps, secs, target) = transcode_video(
            cfg,
            profile,
            &video.path,
            work,
            video.index,
            progress,
            cancel,
        )?;
        transcode_secs += secs;
        target_kbps = target.or(target_kbps);
        transcoded_bytes += file_len(&path);
        if let Ok(info) = probe_video(cfg, &path) {
            video_size = Some((info.width, info.height));
        }
        let t = Instant::now();
        let added = decoder.add_video(&path, progress, cancel);
        decode_secs += t.elapsed().as_secs_f64();
        for tmp in temps {
            let _ = std::fs::remove_file(tmp);
        }
        match added {
            Ok(_) => {}
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e @ (Error::FfmpegFailed { .. } | Error::FfmpegNotFound(_))) => return Err(e),
            Err(e) => failure = Some(e.to_string()),
        }
    }

    let status = decoder.status();
    let mut sha_match = false;
    if status.complete {
        match decoder.finish(progress) {
            Ok(dr) => sha_match = hash_file(&dr.path)? == report.file.sha256,
            Err(e) => failure = Some(e.to_string()),
        }
    } else if failure.is_none() {
        failure = Some(if status.manifest_found {
            "not enough packets to rebuild every block".to_string()
        } else {
            "manifest not found".to_string()
        });
    }
    let _ = std::fs::remove_dir_all(&dec_dir);

    let (recovery_margin, margin_is_estimate) = margin(&status);
    let video_secs: f64 = report.videos.iter().map(|v| v.duration_secs).sum();
    let actual_kbps = (target_kbps.is_some() && video_secs > 0.0)
        .then(|| transcoded_bytes as f64 * 8.0 / video_secs / 1000.0);
    if let (Some(t), Some(a)) = (target_kbps, actual_kbps)
        && a > f64::from(t) * OVERSHOOT_WARN
    {
        progress.event(Event::Warning {
            message: format!(
                "profile {}: the encoder used {a:.0} kbit/s against a target of {t} kbit/s; \
                 the result is gentler than the profile intends",
                profile.name
            ),
        });
    }
    let success = status.complete && sha_match;
    if success {
        failure = None;
    }
    let packets_total = report.packets;
    let packets_unique = status.stats.packets_unique;
    let packet_loss_rate = if packets_total == 0 {
        0.0
    } else {
        (1.0 - packets_unique as f64 / packets_total as f64).clamp(0.0, 1.0)
    };
    Ok(ProfileResult {
        profile: profile.name.clone(),
        success,
        sha_match,
        manifest_found: status.manifest_found,
        video_size,
        frames_read: status.stats.frames_read,
        tiles_decoded: status.stats.tiles_decoded,
        records_rejected: status.stats.records_rejected,
        records_incompatible: status.stats.records_incompatible,
        records_duplicate: status.stats.records_duplicate,
        packets_unique,
        packets_total,
        packet_loss_rate,
        blocks: status.fec.map(|f| f.blocks).unwrap_or_default(),
        recovery_margin,
        margin_is_estimate,
        payload_bytes_per_sec: report.payload_bytes_per_sec,
        encoded_bytes,
        transcoded_bytes,
        target_kbps,
        actual_kbps,
        transcode_secs,
        decode_secs,
        failure,
    })
}

/// Apply the profile's steps to one video. Returns the final path, the
/// temporary files to delete after decoding, the time taken, and the last
/// step's target bitrate.
fn transcode_video(
    cfg: &FfmpegConfig,
    profile: &Profile,
    video: &Path,
    work: &Path,
    index: u16,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<(PathBuf, Vec<PathBuf>, f64, Option<u32>)> {
    if profile.steps.is_empty() {
        return Ok((video.to_path_buf(), Vec::new(), 0.0, None));
    }
    let info = probe_video(cfg, video)?;
    let (mut w, mut h) = (info.width, info.height);
    let mut current = video.to_path_buf();
    let mut temps = Vec::new();
    let mut target = None;
    let t = Instant::now();
    for (n, step) in profile.steps.iter().enumerate() {
        let out = work.join(format!(
            "{}-v{index}-s{n}.{}",
            profile.name,
            step.codec.extension()
        ));
        progress.event(Event::VideoStarted {
            index: Some(index),
            path: out.clone(),
        });
        let args = step.ffmpeg_args(w, h);
        target = Some(step.target_kbps(w, h));
        let res = transcode(cfg, &current, &out, &args, cancel);
        temps.push(out.clone());
        if let Err(e) = res {
            for tmp in &temps {
                let _ = std::fs::remove_file(tmp);
            }
            return Err(e);
        }
        if let Ok(i) = probe_video(cfg, &out) {
            (w, h) = (i.width, i.height);
        }
        current = out;
    }
    Ok((current, temps, t.elapsed().as_secs_f64(), target))
}

fn hash_file(path: &Path) -> Result<[u8; 32]> {
    let mut f = std::fs::File::open(path).map_err(|source| Error::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = std::io::Read::read(&mut f, &mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// See [`ProfileResult::recovery_margin`].
fn margin(status: &DecodeStatus) -> (Option<f64>, bool) {
    let Some(fec) = &status.fec else {
        return (None, false);
    };
    let rel = |got: f64, need: f64| (got - need) / need;
    let incomplete = fec
        .blocks
        .iter()
        .filter(|b| !b.complete && b.needed > 0)
        .map(|b| rel(f64::from(b.received_unique), f64::from(b.needed)))
        .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.min(v))));
    if incomplete.is_some() {
        return (incomplete, false);
    }
    let needed: f64 = fec.blocks.iter().map(|b| f64::from(b.needed)).sum();
    if needed <= 0.0 {
        return (None, false);
    }
    (Some(rel(status.stats.packets_unique as f64, needed)), true)
}

// ---------------------------------------------------------------------------
// Sweep
// ---------------------------------------------------------------------------

/// Candidate QR values. An empty list keeps the base value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QrSweep {
    pub version: Vec<u8>,
    pub ecc: Vec<QrEcc>,
    pub module_px: Vec<u32>,
}

/// Candidate grid values. An empty list keeps the base value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GridSweep {
    pub block_px: Vec<u32>,
    pub levels: Vec<u8>,
    pub rs_parity: Vec<u8>,
}

/// How a sweep chooses the QR tile grid (columns x rows) per candidate.
///
/// A candidate that changes the QR version or module size changes the tile
/// size, so the grid that fits is different for each candidate. In
/// `LayoutParams::tiles`, `(0, 0)` means "automatic" and any other value is an
/// explicit constraint. Grid-codec candidates always use one tile per frame
/// whatever this says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepLayout {
    /// Resolve the tile grid for every candidate with the same fitting rules as
    /// a direct encode (as many tiles as fit), ignoring `base.encode.layout.tiles`.
    #[default]
    Auto,
    /// Use `base.encode.layout.tiles` for every candidate: `(0, 0)` still means
    /// automatic, but a non-zero count is an explicit constraint, so candidates
    /// whose tiles do not fit it fail with a failed row.
    Explicit,
}

/// Settings for [`sweep`] (SPEC §11.4 `--sweep`).
///
/// The base codec in `base.encode.codec` decides which list is used: `qr`
/// when it is `Qr`, `grid` when it is `Grid`; the other is ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepOptions {
    /// Everything not swept (frame size, fps, repair, profiles, ...).
    pub base: SimulateOptions,
    /// How the QR tile grid is chosen for each candidate; see [`SweepLayout`].
    #[serde(default)]
    pub layout: SweepLayout,
    pub qr: QrSweep,
    pub grid: GridSweep,
    /// Candidate repeat counts; empty keeps the base value.
    pub repeat: Vec<u32>,
    /// Minimum recovery margin for a setting to be ranked.
    pub min_margin: f64,
    /// Refuse sweeps with more than this many (settings x profiles) runs.
    pub max_runs: usize,
}

impl Default for SweepOptions {
    fn default() -> Self {
        SweepOptions {
            base: SimulateOptions::default(),
            layout: SweepLayout::default(),
            qr: QrSweep::default(),
            grid: GridSweep::default(),
            repeat: Vec::new(),
            min_margin: 0.1,
            max_runs: 96,
        }
    }
}

/// One candidate setting of a sweep.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepSettings {
    pub codec: CodecParams,
    pub repeat: u32,
}

/// One (settings, profile) result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepRow {
    pub settings: SweepSettings,
    pub profile: String,
    pub success: bool,
    pub recovery_margin: Option<f64>,
    pub packet_loss_rate: f64,
    pub payload_bytes_per_sec: f64,
    /// Tile grid (columns, rows) the candidate was encoded with; `(0, 0)` if
    /// it could not be resolved.
    #[serde(default)]
    pub tiles: (u32, u32),
    /// Why the run failed, including settings that could not be encoded.
    pub failure: Option<String>,
}

/// A setting that passed every profile with enough margin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedSettings {
    /// 1 is best.
    pub rank: usize,
    pub settings: SweepSettings,
    /// Worst margin over the profiles.
    pub worst_margin: f64,
    pub payload_bytes_per_sec: f64,
    /// Resolved tile grid (columns, rows) the throughput was measured with.
    #[serde(default)]
    pub tiles: (u32, u32),
}

/// Result of [`sweep`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepReport {
    pub profiles: Vec<String>,
    pub rows: Vec<SweepRow>,
    /// Highest payload throughput first.
    pub ranked: Vec<RankedSettings>,
}

fn or_base<T: Clone>(list: &[T], base: T) -> Vec<T> {
    if list.is_empty() {
        vec![base]
    } else {
        list.to_vec()
    }
}

/// The cartesian product of candidate settings for `opts`.
pub fn sweep_candidates(opts: &SweepOptions) -> Vec<SweepSettings> {
    let base = &opts.base.encode;
    let repeats = or_base(&opts.repeat, base.layout.repeat);
    let mut codecs = Vec::new();
    match &base.codec {
        CodecParams::Qr {
            version,
            ecc,
            module_px,
            quiet_zone,
        } => {
            for &v in &or_base(&opts.qr.version, *version) {
                for &e in &or_base(&opts.qr.ecc, *ecc) {
                    for &m in &or_base(&opts.qr.module_px, *module_px) {
                        codecs.push(CodecParams::Qr {
                            version: v,
                            ecc: e,
                            module_px: m,
                            quiet_zone: *quiet_zone,
                        });
                    }
                }
            }
        }
        CodecParams::Grid {
            block_px,
            levels,
            rs_parity,
        } => {
            for &b in &or_base(&opts.grid.block_px, *block_px) {
                for &l in &or_base(&opts.grid.levels, *levels) {
                    for &r in &or_base(&opts.grid.rs_parity, *rs_parity) {
                        codecs.push(CodecParams::Grid {
                            block_px: b,
                            levels: l,
                            rs_parity: r,
                        });
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    for codec in codecs {
        for &repeat in &repeats {
            out.push(SweepSettings {
                codec: codec.clone(),
                repeat,
            });
        }
    }
    out
}

/// The encode options for one candidate: base options plus the candidate's
/// codec and repeat count, with the QR tile grid reset to automatic under
/// [`SweepLayout::Auto`] so it is resolved for the candidate's tile size.
pub(crate) fn candidate_encode(opts: &SweepOptions, settings: &SweepSettings) -> EncodeOptions {
    let mut enc = opts.base.encode.clone();
    enc.codec = settings.codec.clone();
    enc.layout.repeat = settings.repeat;
    if opts.layout == SweepLayout::Auto {
        enc.layout.tiles = (0, 0);
    }
    enc
}

/// Run [`simulate`] for every candidate setting and rank the survivors:
/// settings that succeed on all profiles with margin >= `min_margin`, best
/// payload throughput first. Settings that cannot be encoded (invalid
/// parameters) produce failed rows instead of an error.
///
/// QR tile grids are resolved per candidate according to
/// [`SweepOptions::layout`]; throughput and rankings use the resolved grid.
pub fn sweep(
    input: &Path,
    opts: &SweepOptions,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<SweepReport> {
    let profiles = resolve_profiles(&opts.base.profiles, &opts.base.extra_profiles)?;
    let candidates = sweep_candidates(opts);
    let runs = candidates.len() * profiles.len();
    if runs > opts.max_runs {
        return Err(Error::InvalidInput(format!(
            "sweep has {} settings x {} profiles = {runs} runs, over the limit of {}",
            candidates.len(),
            profiles.len(),
            opts.max_runs
        )));
    }
    let cfg = FfmpegConfig::discover(opts.base.encode.tools.ffmpeg.as_deref())?;

    let mut rows = Vec::new();
    let mut ranked = Vec::new();
    for (i, settings) in candidates.iter().enumerate() {
        cancel.check()?;
        progress.event(Event::Warning {
            message: format!("sweep: settings {} of {}", i + 1, candidates.len()),
        });
        let enc = candidate_encode(opts, settings);
        let tiles = resolve_layout(&enc).map(|l| l.tiles).unwrap_or((0, 0));
        match simulate_with(&cfg, input, &opts.base, &enc, &profiles, progress, cancel) {
            Ok(rep) => {
                for r in &rep.profiles {
                    rows.push(SweepRow {
                        settings: settings.clone(),
                        profile: r.profile.clone(),
                        success: r.success,
                        recovery_margin: r.recovery_margin,
                        packet_loss_rate: r.packet_loss_rate,
                        payload_bytes_per_sec: r.payload_bytes_per_sec,
                        tiles: rep.encode.layout.tiles,
                        failure: r.failure.clone(),
                    });
                }
                let worst = rep
                    .profiles
                    .iter()
                    .map(|r| r.recovery_margin.unwrap_or(f64::NEG_INFINITY))
                    .fold(f64::INFINITY, f64::min);
                if rep.all_succeeded() && worst >= opts.min_margin {
                    ranked.push(RankedSettings {
                        rank: 0,
                        settings: settings.clone(),
                        worst_margin: worst,
                        payload_bytes_per_sec: rep.encode.payload_bytes_per_sec,
                        tiles: rep.encode.layout.tiles,
                    });
                }
            }
            Err(e @ (Error::InvalidInput(_) | Error::Codec(_) | Error::Format(_))) => {
                for p in &profiles {
                    rows.push(SweepRow {
                        settings: settings.clone(),
                        profile: p.name.clone(),
                        success: false,
                        recovery_margin: None,
                        packet_loss_rate: 1.0,
                        payload_bytes_per_sec: 0.0,
                        tiles,
                        failure: Some(e.to_string()),
                    });
                }
            }
            Err(e) => return Err(e),
        }
    }
    ranked.sort_by(|a, b| {
        b.payload_bytes_per_sec
            .total_cmp(&a.payload_bytes_per_sec)
            .then(b.worst_margin.total_cmp(&a.worst_margin))
    });
    for (i, r) in ranked.iter_mut().enumerate() {
        r.rank = i + 1;
    }
    Ok(SweepReport {
        profiles: profiles.into_iter().map(|p| p.name).collect(),
        rows,
        ranked,
    })
}

/// Human-readable one-line summary of a codec setting (for tables).
pub fn describe_settings(s: &SweepSettings) -> String {
    let c = match &s.codec {
        CodecParams::Qr {
            version,
            ecc,
            module_px,
            ..
        } => format!("qr v{version} {ecc:?} m{module_px}"),
        CodecParams::Grid {
            block_px,
            levels,
            rs_parity,
        } => format!("grid b{block_px} L{levels} rs{rs_parity}"),
    };
    format!("{c} x{}", s.repeat)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::LayoutParams;
    use crate::progress::NoProgress;
    use crate::video::ffmpeg::ffmpeg_available;

    struct Rng(u64);
    impl Rng {
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n)
                .map(|_| {
                    self.0 ^= self.0 << 13;
                    self.0 ^= self.0 >> 7;
                    self.0 ^= self.0 << 17;
                    self.0 as u8
                })
                .collect()
        }
    }

    fn small_encode(codec: CodecParams) -> EncodeOptions {
        EncodeOptions {
            codec,
            layout: LayoutParams {
                width: 640,
                height: 640,
                fps: 30,
                repeat: 1,
                tiles: (0, 0),
            },
            repair_permille: 300,
            lead_in_secs: 0.2,
            manifest_interval_secs: 1.0,
            lead_out_secs: 0.2,
            ..EncodeOptions::default()
        }
    }

    fn small_grid(block_px: u32) -> CodecParams {
        CodecParams::Grid {
            block_px,
            levels: 2,
            rs_parity: 32,
        }
    }

    fn input_file(dir: &Path, n: usize) -> PathBuf {
        let p = dir.join("sim.bin");
        std::fs::write(&p, Rng(7).bytes(n)).unwrap();
        p
    }

    fn sim(profiles: &[&str], codec: CodecParams, extra: Vec<Profile>) -> SimulateReport {
        let dir = tempfile::tempdir().unwrap();
        let input = input_file(dir.path(), 6_000);
        let opts = SimulateOptions {
            encode: small_encode(codec),
            profiles: profiles.iter().map(|s| s.to_string()).collect(),
            extra_profiles: extra,
            decode_threads: Some(4),
            temp_dir: Some(dir.path().to_path_buf()),
        };
        simulate(&input, &opts, &NoProgress, &CancelToken::new()).unwrap()
    }

    #[test]
    fn profile_table_is_sane() {
        let all = builtin_profiles();
        let mut names: Vec<_> = all.iter().map(|p| p.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all.len());
        for p in &all {
            assert_eq!(&parse_profile(&p.name).unwrap(), p);
            assert!(!p.description.is_empty());
        }
        for n in default_profile_names() {
            parse_profile(&n).unwrap();
        }
        assert!(parse_profile("nope").is_err());
        assert_eq!(profile_list().len(), all.len());
    }

    #[test]
    fn step_args_scale_with_frame_size() {
        let step = Step {
            scale_height: Some(720),
            scale_back: true,
            fps: Some(25),
            ..Step::new(StepCodec::Vp9, 1500)
        };
        let a = step.ffmpeg_args(1920, 1080).join(" ");
        assert!(
            a.contains("fps=25,scale=1280:720:flags=bicubic,scale=1920:1080"),
            "{a}"
        );
        assert!(a.contains("-b:v 1500k"), "{a}");
        let a = step.ffmpeg_args(640, 640).join(" ");
        assert!(a.contains("scale=428:428"), "{a}");
        assert!(a.contains("-b:v 296k"), "{a}");
        assert_eq!(scaled_kbps(1, 16, 16), MIN_KBPS);
    }

    #[test]
    fn sweep_refuses_huge_products() {
        let opts = SweepOptions {
            grid: GridSweep {
                block_px: (3..13).collect(),
                levels: vec![2, 4],
                rs_parity: vec![16, 32, 64],
            },
            base: SimulateOptions {
                encode: EncodeOptions {
                    codec: CodecParams::default_grid(),
                    ..EncodeOptions::default()
                },
                ..SimulateOptions::default()
            },
            ..SweepOptions::default()
        };
        assert_eq!(sweep_candidates(&opts).len(), 60);
        let err = sweep(Path::new("x"), &opts, &NoProgress, &CancelToken::new());
        // Without ffmpeg the size check still comes first.
        assert!(matches!(err, Err(Error::InvalidInput(_))), "{err:?}");
    }

    #[test]
    fn options_round_trip_json() {
        let o = SweepOptions::default();
        let j = serde_json::to_string(&o).unwrap();
        assert_eq!(serde_json::from_str::<SweepOptions>(&j).unwrap(), o);
    }

    #[test]
    fn clean_and_avc_succeed() {
        if ffmpeg_available().is_none() {
            return;
        }
        let rep = sim(&["clean", "yt-1080p-avc"], small_grid(8), vec![]);
        for r in &rep.profiles {
            assert!(r.success && r.sha_match, "{r:?}");
            assert!(r.recovery_margin.unwrap() >= 0.0, "{r:?}");
            assert!(r.packet_loss_rate < 1.0);
            assert!(r.records_rejected < r.tiles_decoded);
        }
        assert_eq!(rep.profiles[0].transcoded_bytes, rep.encoded_bytes);
        assert!(rep.profiles[1].video_size == Some((640, 640)));
        serde_json::to_string(&rep).unwrap();
    }

    #[test]
    fn destructive_profile_reports_failure_not_error() {
        if ffmpeg_available().is_none() {
            return;
        }
        let awful = Profile {
            name: "awful".into(),
            description: "tiny and tiny".into(),
            steps: vec![Step {
                scale_height: Some(60),
                scale_back: true,
                ..Step::new(StepCodec::H264, 5)
            }],
        };
        let rep = sim(&["awful"], small_grid(4), vec![awful]);
        let r = &rep.profiles[0];
        assert!(!r.success, "{r:?}");
        assert!(r.failure.is_some());
        assert!(r.packet_loss_rate > 0.0);
    }

    #[test]
    fn two_by_two_sweep_ranks() {
        if ffmpeg_available().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = input_file(dir.path(), 4_000);
        let opts = SweepOptions {
            base: SimulateOptions {
                encode: small_encode(small_grid(8)),
                profiles: vec!["yt-1080p-avc".into()],
                decode_threads: Some(4),
                temp_dir: Some(dir.path().to_path_buf()),
                ..SimulateOptions::default()
            },
            grid: GridSweep {
                block_px: vec![8, 10],
                levels: vec![2],
                rs_parity: vec![32, 64],
            },
            min_margin: 0.0,
            ..SweepOptions::default()
        };
        let rep = sweep(&input, &opts, &NoProgress, &CancelToken::new()).unwrap();
        assert_eq!(rep.rows.len(), 4);
        assert!(!rep.ranked.is_empty(), "{rep:?}");
        assert!(
            rep.ranked
                .windows(2)
                .all(|w| w[0].payload_bytes_per_sec >= w[1].payload_bytes_per_sec)
        );
        assert_eq!(rep.ranked[0].rank, 1);
    }

    fn qr(version: u8, ecc: QrEcc, module_px: u32) -> CodecParams {
        CodecParams::Qr {
            version,
            ecc,
            module_px,
            quiet_zone: 4,
        }
    }

    /// 1080p base with the library default tile count (2, 1) and a QR codec.
    fn qr_sweep_opts(layout: SweepLayout) -> SweepOptions {
        SweepOptions {
            base: SimulateOptions {
                encode: EncodeOptions {
                    codec: qr(40, QrEcc::M, 5),
                    ..EncodeOptions::default()
                },
                ..SimulateOptions::default()
            },
            layout,
            ..SweepOptions::default()
        }
    }

    fn tile_of(codec: &CodecParams, layout: &LayoutParams) -> (u32, u32) {
        crate::pipeline::make_codec(codec, layout)
            .unwrap()
            .tile_size()
    }

    fn setting(codec: CodecParams, repeat: u32) -> SweepSettings {
        SweepSettings { codec, repeat }
    }

    /// F3 reproduction (no ffmpeg): at 1080p, version 35 with 6 px modules
    /// makes 990 px tiles. The old sweep kept (2, 1) and could not lay them
    /// out; direct encoding fits one column.
    #[test]
    fn v35_six_px_resolves_to_one_column_like_direct_encode() {
        let cand = setting(qr(35, QrEcc::M, 6), 2);
        let auto = candidate_encode(&qr_sweep_opts(SweepLayout::Auto), &cand);
        let l = resolve_layout(&auto).unwrap();
        assert_eq!(tile_of(&auto.codec, &l), (990, 990));
        assert_eq!(l.tiles, (1, 1));
        crate::layout::Layout::new(&l, (990, 990)).unwrap();

        // What a direct encode with the same settings resolves.
        let direct = EncodeOptions {
            codec: cand.codec.clone(),
            layout: LayoutParams {
                tiles: (0, 0),
                ..LayoutParams::default()
            },
            ..EncodeOptions::default()
        };
        assert_eq!(resolve_layout(&direct).unwrap(), l);

        // The explicit (2, 1) constraint is preserved, and does not fit.
        let explicit = candidate_encode(&qr_sweep_opts(SweepLayout::Explicit), &cand);
        let l = resolve_layout(&explicit).unwrap();
        assert_eq!(l.tiles, (2, 1));
        assert!(crate::layout::Layout::new(&l, (990, 990)).is_err());
    }

    #[test]
    fn smaller_tiles_get_more_slots_and_grid_stays_one() {
        let opts = qr_sweep_opts(SweepLayout::Auto);
        let slots = |m: u32| {
            let enc = candidate_encode(&opts, &setting(qr(20, QrEcc::M, m), 2));
            let t = resolve_layout(&enc).unwrap().tiles;
            t.0 * t.1
        };
        // v20 tiles: (97 + 8) * m px.
        assert_eq!(slots(2), 9 * 5); // 210 px tiles
        assert!(slots(2) > slots(4) && slots(4) > slots(8));
        assert_eq!(slots(8), 2); // 840 px tiles

        let mut g = qr_sweep_opts(SweepLayout::Auto);
        g.base.encode.codec = small_grid(4);
        g.base.encode.layout.tiles = (3, 3);
        let enc = candidate_encode(&g, &setting(small_grid(4), 1));
        assert_eq!(resolve_layout(&enc).unwrap().tiles, (1, 1));
    }

    #[test]
    fn candidate_products_match_direct_resolution() {
        let mut opts = qr_sweep_opts(SweepLayout::Auto);
        opts.qr = QrSweep {
            version: vec![10, 25, 35, 40],
            ecc: vec![QrEcc::L, QrEcc::H],
            module_px: vec![3, 6],
        };
        opts.repeat = vec![1, 3];
        let cands = sweep_candidates(&opts);
        assert_eq!(cands.len(), 4 * 2 * 2 * 2);
        for c in &cands {
            let enc = candidate_encode(&opts, c);
            assert_eq!(enc.layout.repeat, c.repeat);
            let direct = EncodeOptions {
                codec: c.codec.clone(),
                layout: LayoutParams {
                    repeat: c.repeat,
                    tiles: (0, 0),
                    ..LayoutParams::default()
                },
                ..EncodeOptions::default()
            };
            let got = resolve_layout(&enc);
            let want = resolve_layout(&direct);
            match (got, want) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "{}", describe_settings(c)),
                (Err(_), Err(_)) => {}
                (a, b) => panic!("{}: {a:?} vs {b:?}", describe_settings(c)),
            }
        }
        // Version 40 at 6 px (1110 px tiles) cannot fit 1080 rows: both agree.
        let big = setting(qr(40, QrEcc::L, 6), 1);
        assert!(resolve_layout(&candidate_encode(&opts, &big)).is_err());
    }

    #[test]
    fn sweep_options_without_layout_field_default_to_auto() {
        let mut v = serde_json::to_value(SweepOptions::default()).unwrap();
        v.as_object_mut().unwrap().remove("layout");
        let o: SweepOptions = serde_json::from_value(v).unwrap();
        assert_eq!(o.layout, SweepLayout::Auto);
    }

    fn small_qr_base(dir: &Path) -> SimulateOptions {
        SimulateOptions {
            encode: EncodeOptions {
                // Library default-style explicit (2, 1) at a small frame.
                layout: LayoutParams {
                    width: 640,
                    height: 640,
                    fps: 30,
                    repeat: 1,
                    tiles: (2, 1),
                },
                ..small_encode(qr(10, QrEcc::M, 4))
            },
            profiles: vec!["clean".into()],
            decode_threads: Some(4),
            temp_dir: Some(dir.to_path_buf()),
            ..SimulateOptions::default()
        }
    }

    /// Valid candidates that need a different grid (v25 at 4 px is 500 px:
    /// one column in 640 px) succeed with Auto, agree with direct
    /// simulation, and an invalid candidate yields failed rows only.
    #[test]
    fn qr_sweep_resolves_layout_per_candidate_and_mixes_invalid() {
        if ffmpeg_available().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = input_file(dir.path(), 3_000);
        let base = small_qr_base(dir.path());
        let opts = SweepOptions {
            base: base.clone(),
            qr: QrSweep {
                version: vec![10, 25, 41],
                ..QrSweep::default()
            },
            min_margin: 0.0,
            ..SweepOptions::default()
        };
        let rep = sweep(&input, &opts, &NoProgress, &CancelToken::new()).unwrap();
        assert_eq!(rep.rows.len(), 3);
        let row = |v: u8| {
            rep.rows
                .iter()
                .find(
                    |r| matches!(r.settings.codec, CodecParams::Qr { version, .. } if version == v),
                )
                .unwrap()
        };
        assert!(row(10).success, "{:?}", row(10));
        assert!(row(25).success, "{:?}", row(25));
        assert_eq!(row(10).tiles, (2, 2)); // 260 px tiles in 640x640
        assert_eq!(row(25).tiles, (1, 1));
        assert!(!row(41).success && row(41).failure.is_some());
        assert_eq!(row(41).tiles, (0, 0));
        assert_eq!(rep.ranked.len(), 2);
        // Rankings carry the resolved grid and are ordered by throughput.
        assert!(
            rep.ranked
                .windows(2)
                .all(|w| w[0].payload_bytes_per_sec >= w[1].payload_bytes_per_sec)
        );
        for r in &rep.ranked {
            let CodecParams::Qr { version, .. } = r.settings.codec else {
                unreachable!()
            };
            assert_eq!(r.tiles, row(version).tiles);
        }

        // Direct simulation of v25 agrees with its sweep row.
        let mut direct = base.clone();
        direct.encode.codec = qr(25, QrEcc::M, 4);
        direct.encode.layout.tiles = (0, 0);
        let d = simulate(&input, &direct, &NoProgress, &CancelToken::new()).unwrap();
        assert!(d.all_succeeded());
        assert_eq!(d.encode.layout.tiles, row(25).tiles);
        assert_eq!(
            d.encode.payload_bytes_per_sec,
            rep.ranked
                .iter()
                .find(|r| r.tiles == (1, 1))
                .unwrap()
                .payload_bytes_per_sec
        );

        // Explicit constraint: (2, 1) is kept, so v25 fails and v10 succeeds.
        let mut ex = opts.clone();
        ex.layout = SweepLayout::Explicit;
        ex.qr.version = vec![10, 25];
        let rep = sweep(&input, &ex, &NoProgress, &CancelToken::new()).unwrap();
        assert!(rep.rows[0].success && rep.rows[0].tiles == (2, 1));
        assert!(!rep.rows[1].success);

        // The margin rule still applies: an unreachable margin ranks nothing.
        let mut strict = opts.clone();
        strict.qr.version = vec![10];
        strict.min_margin = 1000.0;
        let rep = sweep(&input, &strict, &NoProgress, &CancelToken::new()).unwrap();
        assert!(rep.rows[0].success && rep.ranked.is_empty());
    }

    /// Several module/ECC/repeat combinations: every sweep row matches the
    /// direct simulation of the same settings.
    #[test]
    fn qr_sweep_matches_direct_simulation_for_combinations() {
        if ffmpeg_available().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = input_file(dir.path(), 2_000);
        let base = small_qr_base(dir.path());
        let opts = SweepOptions {
            base: base.clone(),
            qr: QrSweep {
                version: vec![12],
                ecc: vec![QrEcc::L, QrEcc::Q],
                module_px: vec![3, 4],
            },
            repeat: vec![1, 2],
            min_margin: 0.0,
            ..SweepOptions::default()
        };
        let rep = sweep(&input, &opts, &NoProgress, &CancelToken::new()).unwrap();
        assert_eq!(rep.rows.len(), 8);
        for row in &rep.rows {
            let mut d = base.clone();
            d.encode.codec = row.settings.codec.clone();
            d.encode.layout.repeat = row.settings.repeat;
            d.encode.layout.tiles = (0, 0);
            let d = simulate(&input, &d, &NoProgress, &CancelToken::new()).unwrap();
            assert_eq!(
                row.success,
                d.all_succeeded(),
                "{}",
                describe_settings(&row.settings)
            );
            assert_eq!(row.tiles, d.encode.layout.tiles);
            assert_eq!(
                row.payload_bytes_per_sec,
                d.profiles[0].payload_bytes_per_sec
            );
        }
    }

    #[test]
    fn cancelled_before_start() {
        let dir = tempfile::tempdir().unwrap();
        let input = input_file(dir.path(), 1000);
        let cancel = CancelToken::new();
        cancel.cancel();
        let opts = SimulateOptions {
            temp_dir: Some(dir.path().to_path_buf()),
            ..SimulateOptions::default()
        };
        // Either ffmpeg is missing or the run is cancelled; never a success.
        assert!(simulate(&input, &opts, &NoProgress, &cancel).is_err());
    }

    /// Real 1080p run on a file given by `DF2V_SIM_INPUT` (SPEC §11).
    #[test]
    #[ignore = "slow: full 1080p simulation"]
    fn real_1080p_default_grid() {
        if ffmpeg_available().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = input_file(dir.path(), 300_000);
        let opts = SimulateOptions {
            encode: EncodeOptions {
                codec: CodecParams::default_grid(),
                ..EncodeOptions::default()
            },
            temp_dir: Some(dir.path().to_path_buf()),
            ..SimulateOptions::default()
        };
        let rep = simulate(&input, &opts, &NoProgress, &CancelToken::new()).unwrap();
        for r in &rep.profiles {
            eprintln!(
                "{}: success={} margin={:?}",
                r.profile, r.success, r.recovery_margin
            );
        }
        assert!(rep.profiles[0].success);
    }
}
