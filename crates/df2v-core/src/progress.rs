//! Progress events and cancellation (SPEC §12.3).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Hashing,
    Fec,
    Rendering,
    Writing,
    Reading,
    Detecting,
    Rebuilding,
    Verifying,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    StageStarted {
        stage: Stage,
        total: Option<u64>,
    },
    Progress {
        stage: Stage,
        done: u64,
        total: Option<u64>,
    },
    StageFinished {
        stage: Stage,
    },
    VideoStarted {
        index: Option<u16>,
        path: PathBuf,
    },
    Warning {
        message: String,
    },
}

/// Receives progress events. Implemented by each frontend.
pub trait ProgressSink: Send + Sync {
    fn event(&self, e: Event);
}

/// A sink that ignores every event.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn event(&self, _e: Event) {}
}

/// Shared cancellation flag. Cloning shares the same flag.
#[derive(Debug, Default, Clone)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Returns `Err(Error::Cancelled)` if cancellation was requested.
    pub fn check(&self) -> crate::Result<()> {
        if self.is_cancelled() {
            Err(crate::Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_is_shared_between_clones() {
        let a = CancelToken::new();
        let b = a.clone();
        assert!(a.check().is_ok());
        b.cancel();
        assert!(matches!(a.check(), Err(crate::Error::Cancelled)));
    }

    #[test]
    fn event_serializes_with_type_tag() {
        let e = Event::Progress {
            stage: Stage::Rendering,
            done: 3,
            total: Some(10),
        };
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(
            json,
            r#"{"type":"progress","stage":"rendering","done":3,"total":10}"#
        );
    }
}
