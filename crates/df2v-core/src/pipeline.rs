//! Top-level operations used by every frontend (SPEC §12). TODO(M5).

use serde::{Deserialize, Serialize};

/// Decoding progress: what is known and what is still missing (SPEC §12.2).
/// Fields are filled in during milestone M5.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecodeStatus {}
