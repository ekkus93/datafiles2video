//! Video input and output (SPEC §10). This is the only module that runs
//! ffmpeg or ffprobe.

use image::GrayImage;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::progress::CancelToken;

pub mod ffmpeg;
pub mod memory;
#[cfg(all(test, unix))]
pub(crate) mod testkit;

/// Basic facts about a video stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Frame count, if the container reports it.
    pub frame_count: Option<u64>,
}

/// Accepts grayscale frames and produces a video file.
pub trait VideoWriter {
    /// Called once before the first frame. A backend with blocking I/O (a
    /// child process) should make `write_frame` and `finish` return
    /// `Error::Cancelled` promptly once `cancel` fires, even while blocked.
    /// The default does nothing; callers still check the token themselves.
    fn set_cancel(&mut self, _cancel: &CancelToken) {}
    fn write_frame(&mut self, frame: &GrayImage) -> Result<()>;
    /// Flush and close. Must be called; dropping without it may leave a
    /// partial file.
    fn finish(self: Box<Self>) -> Result<()>;
}

/// Yields decoded grayscale frames at the video's native resolution.
pub trait VideoReader: Iterator<Item = Result<GrayImage>> {
    /// Like [`VideoWriter::set_cancel`]: once `cancel` fires, a blocked
    /// `next` should return `Some(Err(Error::Cancelled))`.
    fn set_cancel(&mut self, _cancel: &CancelToken) {}
    fn info(&self) -> &VideoInfo;
}
