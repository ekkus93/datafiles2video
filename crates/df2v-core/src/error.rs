//! Core error type (SPEC §12.4).

use std::path::PathBuf;

/// Result alias used throughout the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("I/O error on {path}: {source}")]
    IoPath {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("ffmpeg/ffprobe not found: {0}")]
    FfmpegNotFound(String),

    #[error("ffmpeg failed: {message}\n{stderr_tail}")]
    FfmpegFailed {
        message: String,
        stderr_tail: String,
    },

    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Malformed or unsupported data (frame record, manifest, packet).
    #[error("format error: {0}")]
    Format(String),

    #[error("frame codec error: {0}")]
    Codec(String),

    #[error("error correction (FEC) error: {0}")]
    Fec(String),

    #[error("no manifest found in the input")]
    ManifestMissing,

    #[error("not enough data to rebuild the file yet")]
    Incomplete(Box<crate::pipeline::DecodeStatus>),

    #[error("integrity check failed: expected SHA-256 {expected}, got {actual}")]
    IntegrityMismatch { expected: String, actual: String },

    #[error("frame belongs to a different or incompatible set")]
    IncompatibleSet,

    #[error("operation cancelled")]
    Cancelled,
}
