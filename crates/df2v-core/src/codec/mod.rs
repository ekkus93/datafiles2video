//! Frame codecs: turn a frame record's bytes into a tile image and back
//! (SPEC §8).

use image::GrayImage;

use crate::Result;
use crate::params::CodecParams;

pub mod grid;
pub mod qr;

pub trait FrameCodec: Send + Sync {
    /// Codec settings, recorded in the manifest.
    fn params(&self) -> CodecParams;

    /// Largest frame record, in bytes, that one tile can hold.
    fn tile_capacity(&self) -> usize;

    /// Tile size in pixels (width, height), including any quiet zone.
    fn tile_size(&self) -> (u32, u32);

    /// Draw one frame record as a grayscale tile of exactly `tile_size()`.
    fn render(&self, record: &[u8]) -> Result<GrayImage>;

    /// Find and decode every tile in a picture (usually a whole video frame).
    /// Returns the raw bytes of each tile it could read, in any order.
    fn detect(&self, frame: &GrayImage) -> Vec<Vec<u8>>;
}
