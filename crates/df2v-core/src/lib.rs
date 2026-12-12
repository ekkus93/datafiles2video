//! df2v-core: encode files into machine-readable video frames that survive
//! YouTube re-encoding, and decode them back. See `docs/SPEC.md`.
//!
//! This crate never prints, reads stdin, or exits the process (SPEC §3.3).

pub mod codec;
pub mod container;
pub mod error;
pub mod fec;
pub mod layout;
pub mod manifest;
pub mod params;
pub mod pipeline;
pub mod progress;
pub mod sanitize;
pub mod simulate;
pub mod video;

pub use error::{Error, Result};
pub use image::GrayImage;
pub use progress::{CancelToken, Event, NoProgress, ProgressSink, Stage};
