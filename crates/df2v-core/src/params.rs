//! Parameter types shared between modules and recorded in the manifest
//! (SPEC §6.1, §8, §9).

use serde::{Deserialize, Serialize};

/// QR error-correction level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QrEcc {
    L,
    M,
    Q,
    H,
}

/// Frame-codec settings (SPEC §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodecParams {
    Qr {
        /// QR version, 1..=40.
        version: u8,
        ecc: QrEcc,
        /// Pixels per module.
        module_px: u32,
        /// White border, in modules.
        quiet_zone: u32,
    },
    /// Block grid filling the whole video frame (SPEC §8.3).
    Grid {
        /// Pixels per block (cell) side.
        block_px: u32,
        /// Brightness levels per block: 2 (1 bit) or 4 (2 bits).
        levels: u8,
        /// Reed-Solomon parity bytes per 255-byte codeword.
        rs_parity: u8,
    },
}

impl CodecParams {
    /// Grid defaults (SPEC §8.3): 4 px cells, 2 levels, RS(255, 223).
    /// Chosen with `simulate` (docs/notes/simulation-results.md).
    pub fn default_grid() -> Self {
        CodecParams::Grid {
            block_px: 4,
            levels: 2,
            rs_parity: 32,
        }
    }

    /// QR defaults (SPEC §8.2): version 40, ECC M, 5 px modules.
    pub fn default_qr() -> Self {
        CodecParams::Qr {
            version: 40,
            ecc: QrEcc::M,
            module_px: 5,
            quiet_zone: 4,
        }
    }
}

impl Default for CodecParams {
    /// The block grid is the default codec (SPEC §8).
    fn default() -> Self {
        Self::default_grid()
    }
}

/// Video-frame layout settings (SPEC §9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Each picture is shown for this many consecutive video frames (R).
    pub repeat: u32,
    /// Tiles per video frame, as (columns, rows).
    pub tiles: (u32, u32),
}

impl Default for LayoutParams {
    fn default() -> Self {
        LayoutParams {
            width: 1920,
            height: 1080,
            fps: 30,
            repeat: 2,
            tiles: (2, 1),
        }
    }
}

/// RaptorQ settings recorded in the manifest (SPEC §6.1, §7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FecParams {
    /// RaptorQ ObjectTransmissionInformation, serialized (12 bytes).
    pub oti: [u8; 12],
    pub symbol_size: u16,
    pub source_blocks: u16,
    /// Total source symbols over all blocks.
    pub source_symbols: u32,
    /// Total repair symbols over all blocks.
    pub repair_symbols: u32,
    /// Repair overhead in thousandths, e.g. 150 = 15%.
    pub repair_ratio_permille: u16,
}
