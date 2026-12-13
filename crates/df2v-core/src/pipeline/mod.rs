//! Top-level operations used by every frontend (SPEC §4, §12).
//!
//! - [`encode`] / [`encode_with`]: file → video(s).
//! - [`Decoder`]: video(s) → file, incrementally.
//! - [`inspect`]: read the manifest from the start of a video.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::codec::FrameCodec;
use crate::codec::grid::GridCodec;
use crate::codec::qr::QrCodec;
use crate::container::RECORD_OVERHEAD;
use crate::fec::{FecStatus, PAYLOAD_ID_LEN, SYMBOL_ALIGNMENT};
use crate::layout::{Layout, max_tiles};
use crate::manifest::FileInfo;
use crate::params::{CodecParams, LayoutParams, QrEcc};
use crate::video::ffmpeg::X264Settings;
use crate::{Error, Result};

mod decode;
mod encode;
mod inspect;
mod split;
mod workdir;

pub use decode::{AddVideoReport, DecodeOptions, DecodeReport, Decoder};
pub(crate) use encode::resolve_layout;
pub use encode::{EncodeOptions, EncodeReport, OutputVideo, encode, encode_with};
pub use inspect::{InspectOptions, InspectReport, inspect, inspect_with};
pub use split::{
    ESTIMATED_BITS_PER_PIXEL, SplitPolicy, Timeline, estimated_bytes_per_sec, videos_needed,
};

/// Fixed QR settings for manifest frames, whatever the data codec (SPEC §6.4).
pub fn manifest_codec_params() -> CodecParams {
    CodecParams::Qr {
        version: 20,
        ecc: QrEcc::Q,
        module_px: 6,
        quiet_zone: 4,
    }
}

/// Decoding progress: what is known and what is still missing (SPEC §12.2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecodeStatus {
    /// The manifest has been read.
    pub manifest_found: bool,
    /// `set_id` as 16 hex digits, once known.
    pub set_id: Option<String>,
    pub file: Option<FileInfo>,
    /// Number of videos in the set, once known.
    pub videos_expected: Option<u16>,
    /// Video indices seen so far, ascending.
    pub videos_seen: Vec<u16>,
    /// Video indices not seen yet (empty until the manifest is known).
    pub videos_missing: Vec<u16>,
    /// Per-block error-correction progress, once the manifest is known.
    pub fec: Option<FecStatus>,
    /// Every block is rebuilt; `finish` can write the file.
    pub complete: bool,
    pub stats: DecodeStats,
}

/// Counters accumulated over all videos (SPEC §11.4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodeStats {
    pub frames_read: u64,
    /// Tiles decoded by a codec (before the frame-record check).
    pub tiles_decoded: u64,
    /// Tiles that failed the frame-record check (bad CRC, header, length).
    pub records_rejected: u64,
    /// Valid records from another set.
    pub records_incompatible: u64,
    /// Valid records already seen.
    pub records_duplicate: u64,
    pub manifest_records: u64,
    /// Unique packet records accepted.
    pub packets_unique: u64,
    /// Packets dropped because they arrived before the manifest and the
    /// holding buffer was full.
    pub packets_dropped_early: u64,
}

/// `set_id` as lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Build the frame codec described by `params` for frames of `layout`'s size.
pub fn make_codec(params: &CodecParams, layout: &LayoutParams) -> Result<Arc<dyn FrameCodec>> {
    Ok(match params {
        CodecParams::Qr { .. } => {
            let codec = QrCodec::new(params.clone())?;
            let slots = layout.tiles.0 as usize * layout.tiles.1 as usize;
            Arc::new(codec.with_expected_tiles(slots.max(1)))
        }
        CodecParams::Grid { .. } => Arc::new(GridCodec::new(
            params.clone(),
            (layout.width, layout.height),
        )?),
    })
}

/// The manifest QR codec and its layout for frames of `layout`'s size.
pub(crate) fn manifest_codec(layout: &LayoutParams) -> Result<(Arc<dyn FrameCodec>, Layout)> {
    let codec = QrCodec::new(manifest_codec_params())?.with_expected_tiles(1);
    let tile = codec.tile_size();
    let tiles = max_tiles(layout.width, layout.height, tile);
    if tiles.0 == 0 || tiles.1 == 0 {
        return Err(Error::InvalidInput(format!(
            "frame {}x{} is too small for a manifest QR code ({}x{} px)",
            layout.width, layout.height, tile.0, tile.1
        )));
    }
    let params = LayoutParams {
        tiles,
        ..layout.clone()
    };
    let layout = Layout::new(&params, tile)?;
    Ok((Arc::new(codec), layout))
}

/// RaptorQ symbol size for a codec's tile capacity (SPEC §7.2).
pub(crate) fn symbol_size_for(tile_capacity: usize) -> Result<u16> {
    let room = tile_capacity
        .saturating_sub(RECORD_OVERHEAD + PAYLOAD_ID_LEN)
        .min(usize::from(u16::MAX));
    let align = usize::from(SYMBOL_ALIGNMENT);
    let size = room / align * align;
    if size == 0 {
        return Err(Error::InvalidInput(format!(
            "tile capacity {tile_capacity} B is too small to carry a packet"
        )));
    }
    Ok(size as u16)
}

/// Canonical settings bytes hashed into `set_id` (SPEC §5.1).
pub(crate) fn settings_bytes(
    codec: &CodecParams,
    layout: &LayoutParams,
    symbol_size: u16,
    repair_permille: u16,
    max_block_bytes: u64,
    videos: u16,
) -> Result<Vec<u8>> {
    postcard::to_allocvec(&(
        crate::manifest::FORMAT_VERSION,
        codec,
        layout,
        symbol_size,
        repair_permille,
        max_block_bytes,
        videos,
    ))
    .map_err(|e| Error::Format(format!("settings serialization failed: {e}")))
}

/// Output video path for video `index` of `count` (SPEC §9.4).
pub(crate) fn video_file_name(stem: &str, index: u16, count: u16) -> String {
    if count <= 1 {
        format!("{stem}.df2v.mp4")
    } else {
        let width = count.to_string().len().max(2);
        format!(
            "{stem}.df2v.{:0width$}of{:0width$}.mp4",
            index + 1,
            count,
            width = width
        )
    }
}

/// File stem used in video names: the input's stem, or `df2v-<set_id>` with
/// `--no-name` (SPEC §6.5, §9.4).
pub(crate) fn output_stem(input: &Path, no_name: bool, set_id: &[u8; 8]) -> String {
    if no_name {
        return format!("df2v-{}", hex(set_id));
    }
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let clean = crate::sanitize::sanitize_file_name(&stem);
    if clean.is_empty() {
        format!("df2v-{}", hex(set_id))
    } else {
        clean
    }
}

/// Where ffmpeg lives and how to encode; shared by encode, decode, inspect.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoToolOptions {
    /// Explicit ffmpeg path (`--ffmpeg`); otherwise `DF2V_FFMPEG`, then `PATH`.
    pub ffmpeg: Option<PathBuf>,
    pub x264: X264Settings,
}

#[cfg(test)]
mod tests;
