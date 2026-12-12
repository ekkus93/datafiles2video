//! In-memory video writer and reader for tests (SPEC §10.4). They skip
//! ffmpeg entirely.

use std::sync::{Arc, Mutex};

use image::GrayImage;

use super::{VideoInfo, VideoReader, VideoWriter};
use crate::{Error, Result};

/// Collects written frames into a shared vector that stays readable after
/// `finish` (keep a [`MemoryWriter::frames`] handle).
#[derive(Debug, Default)]
pub struct MemoryWriter {
    frames: Arc<Mutex<Vec<GrayImage>>>,
}

impl MemoryWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Shared handle to the collected frames.
    pub fn frames(&self) -> Arc<Mutex<Vec<GrayImage>>> {
        Arc::clone(&self.frames)
    }
}

impl VideoWriter for MemoryWriter {
    fn write_frame(&mut self, frame: &GrayImage) -> Result<()> {
        let mut frames = self
            .frames
            .lock()
            .map_err(|_| Error::InvalidInput("memory writer lock poisoned".into()))?;
        if let Some(first) = frames.first()
            && first.dimensions() != frame.dimensions()
        {
            return Err(Error::InvalidInput(format!(
                "frame is {}x{}, expected {}x{}",
                frame.width(),
                frame.height(),
                first.width(),
                first.height()
            )));
        }
        frames.push(frame.clone());
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<()> {
        Ok(())
    }
}

/// Yields the given frames in order.
#[derive(Debug)]
pub struct MemoryReader {
    info: VideoInfo,
    frames: std::vec::IntoIter<GrayImage>,
}

impl MemoryReader {
    /// Reader over `frames` reporting `info` as given.
    pub fn new(frames: Vec<GrayImage>, info: VideoInfo) -> Self {
        MemoryReader {
            info,
            frames: frames.into_iter(),
        }
    }

    /// Reader whose `VideoInfo` is derived from the frames (size of the first
    /// frame, count) and `fps`. Fails if `frames` is empty.
    pub fn from_frames(frames: Vec<GrayImage>, fps: f64) -> Result<Self> {
        let first = frames
            .first()
            .ok_or_else(|| Error::InvalidInput("no frames".into()))?;
        let info = VideoInfo {
            width: first.width(),
            height: first.height(),
            fps,
            frame_count: Some(frames.len() as u64),
        };
        Ok(Self::new(frames, info))
    }
}

impl Iterator for MemoryReader {
    type Item = Result<GrayImage>;

    fn next(&mut self) -> Option<Self::Item> {
        self.frames.next().map(Ok)
    }
}

impl VideoReader for MemoryReader {
    fn info(&self) -> &VideoInfo {
        &self.info
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    fn img(w: u32, h: u32, v: u8) -> GrayImage {
        GrayImage::from_pixel(w, h, Luma([v]))
    }

    #[test]
    fn writer_collects_and_handle_survives_finish() {
        let mut w = MemoryWriter::new();
        let handle = w.frames();
        w.write_frame(&img(4, 4, 1)).unwrap();
        w.write_frame(&img(4, 4, 2)).unwrap();
        Box::new(w).finish().unwrap();
        let frames = handle.lock().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1].get_pixel(0, 0).0[0], 2);
    }

    #[test]
    fn writer_rejects_size_change() {
        let mut w = MemoryWriter::new();
        w.write_frame(&img(4, 4, 1)).unwrap();
        assert!(matches!(
            w.write_frame(&img(5, 4, 1)),
            Err(Error::InvalidInput(_))
        ));
    }

    #[test]
    fn reader_yields_in_order_then_ends() {
        let r = MemoryReader::from_frames(vec![img(3, 2, 7), img(3, 2, 8)], 30.0).unwrap();
        assert_eq!(r.info().width, 3);
        assert_eq!(r.info().frame_count, Some(2));
        let got: Vec<u8> = r.map(|f| f.unwrap().get_pixel(0, 0).0[0]).collect();
        assert_eq!(got, vec![7, 8]);
        assert!(MemoryReader::from_frames(vec![], 30.0).is_err());
    }
}
