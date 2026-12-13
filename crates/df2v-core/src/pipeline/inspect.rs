//! Read the manifest from the start of a video (SPEC §12.1, §13.1).

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{hex, manifest_codec_params};
use crate::codec::FrameCodec;
use crate::codec::qr::QrCodec;
use crate::container::{FrameKind, FrameRecord};
use crate::manifest::{Manifest, ManifestAssembler};
use crate::progress::{CancelToken, Event, ProgressSink, Stage};
use crate::video::ffmpeg::{FfmpegConfig, FfmpegReader};
use crate::video::{VideoInfo, VideoReader};
use crate::{Error, Result};

/// Inspection settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectOptions {
    /// Stop after this many frames; `None` reads the whole video.
    pub max_frames: Option<u64>,
    /// Explicit ffmpeg path.
    pub ffmpeg: Option<std::path::PathBuf>,
}

impl Default for InspectOptions {
    fn default() -> Self {
        InspectOptions {
            // Lead-in is 2 s; leave room for damaged starts and 60 fps.
            max_frames: Some(600),
            ffmpeg: None,
        }
    }
}

/// What `inspect` found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectReport {
    pub video: VideoInfo,
    pub frames_scanned: u64,
    pub manifest: Option<Manifest>,
    pub set_id: Option<String>,
    /// This video's index in its set.
    pub video_index: Option<u16>,
    /// Sequence range this video carries, from the manifest's video plan.
    pub packet_range: Option<(u32, u32)>,
}

/// Inspect the video at `path` through ffmpeg.
pub fn inspect(
    path: &Path,
    opts: &InspectOptions,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<InspectReport> {
    let cfg = FfmpegConfig::discover(opts.ffmpeg.as_deref())?;
    let reader = FfmpegReader::open(&cfg, path)?;
    inspect_with(Box::new(reader), opts, progress, cancel)
}

/// Inspect frames from `reader`. Stops as soon as the manifest is complete.
pub fn inspect_with(
    mut reader: Box<dyn VideoReader + Send>,
    opts: &InspectOptions,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<InspectReport> {
    reader.set_cancel(cancel);
    let qr = QrCodec::new(manifest_codec_params())?.with_expected_tiles(1);
    let info = reader.info().clone();
    progress.event(Event::StageStarted {
        stage: Stage::Reading,
        total: opts.max_frames.or(info.frame_count),
    });
    let mut asm = ManifestAssembler::new();
    let mut asm_set = None;
    let mut manifest = None;
    let mut video_index = None;
    let mut scanned = 0u64;
    while opts.max_frames.is_none_or(|m| scanned < m) {
        cancel.check()?;
        let Some(frame) = reader.next() else { break };
        let frame = frame?;
        scanned += 1;
        for bytes in qr.detect(&frame) {
            let Ok(rec) = FrameRecord::parse(&bytes) else {
                continue;
            };
            if rec.kind != FrameKind::Manifest {
                continue;
            }
            if asm_set != Some(rec.set_id) {
                asm = ManifestAssembler::new();
                asm_set = Some(rec.set_id);
            }
            video_index = Some(rec.video_index);
            if let Ok(true) = asm.add_part(rec.seq, &rec.body)
                && let Ok(Some(m)) = asm.finish()
            {
                manifest = Some(m);
            }
        }
        if scanned.is_multiple_of(30) {
            progress.event(Event::Progress {
                stage: Stage::Reading,
                done: scanned,
                total: opts.max_frames.or(info.frame_count),
            });
        }
        if manifest.is_some() {
            break;
        }
    }
    progress.event(Event::StageFinished {
        stage: Stage::Reading,
    });
    if manifest.is_none() && scanned == 0 {
        return Err(Error::InvalidInput("the video has no frames".into()));
    }
    let packet_range = match (&manifest, video_index) {
        (Some(m), Some(i)) => m
            .videos
            .iter()
            .find(|v| v.index == i)
            .map(|v| (v.first_seq, v.last_seq)),
        _ => None,
    };
    Ok(InspectReport {
        video: info,
        frames_scanned: scanned,
        set_id: manifest.as_ref().map(|m: &Manifest| hex(&m.set_id)),
        manifest,
        video_index,
        packet_range,
    })
}
