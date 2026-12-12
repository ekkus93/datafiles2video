//! Manifest struct, serialization, splitting into parts (SPEC §6).

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::params::{CodecParams, FecParams, LayoutParams};

/// Manifest format version written and accepted by this crate (SPEC §6.1).
pub const FORMAT_VERSION: u16 = 1;
/// Per-part header inside a manifest-part body: `part_count` + `manifest_len`.
pub const PART_HEADER_LEN: usize = 6;

/// The manifest describing a whole set of videos (SPEC §6.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Must stay the first field so versions can be sniffed (SPEC §6.2).
    pub format_version: u16,
    pub tool_version: String,
    #[serde(with = "hex8")]
    pub set_id: [u8; 8],
    pub created_unix: u64,
    pub file: FileInfo,
    pub codec: CodecParams,
    pub layout: LayoutParams,
    pub fec: FecParams,
    pub videos: Vec<VideoPlan>,
}

/// Byte arrays as hex strings in human-readable formats (JSON), raw bytes in
/// binary ones (postcard, so the manifest format is unchanged).
macro_rules! hex_array {
    ($name:ident, $n:expr) => {
        mod $name {
            use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

            pub fn serialize<S: Serializer>(b: &[u8; $n], s: S) -> Result<S::Ok, S::Error> {
                if s.is_human_readable() {
                    s.serialize_str(&crate::pipeline::hex(b))
                } else {
                    b.serialize(s)
                }
            }

            pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; $n], D::Error> {
                if !d.is_human_readable() {
                    return <[u8; $n]>::deserialize(d);
                }
                let text = String::deserialize(d)?;
                if text.len() != 2 * $n || !text.is_ascii() {
                    return Err(D::Error::custom(format!("expected {} hex digits", 2 * $n)));
                }
                let mut out = [0u8; $n];
                for (i, byte) in out.iter_mut().enumerate() {
                    *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)
                        .map_err(|_| D::Error::custom("invalid hex digit"))?;
                }
                Ok(out)
            }
        }
    };
}
hex_array!(hex8, 8);
hex_array!(hex32, 32);

/// Original file description (SPEC §6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInfo {
    /// File name only; clean with `sanitize::sanitize_file_name` before use.
    /// `None` when encoded with `--no-name` (SPEC §6.5).
    pub name: Option<String>,
    pub size: u64,
    #[serde(with = "hex32")]
    pub sha256: [u8; 32],
    /// Last-modified time, seconds since the Unix epoch (may be negative).
    pub modified_unix: Option<i64>,
    /// Unix permission bits, masked to `0o777`; `None` on other platforms.
    pub unix_mode: Option<u32>,
}

/// Packet range carried by one video (SPEC §6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoPlan {
    pub index: u16,
    /// Inclusive.
    pub first_seq: u32,
    /// Inclusive.
    pub last_seq: u32,
}

impl Manifest {
    /// Serialize with postcard (SPEC §6.2).
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_stdvec(self).map_err(|e| Error::Format(format!("manifest encode: {e}")))
    }

    /// Deserialize; an unsupported `format_version` gives [`Error::Format`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (version, _) = postcard::take_from_bytes::<u16>(bytes)
            .map_err(|e| Error::Format(format!("manifest version: {e}")))?;
        if version != FORMAT_VERSION {
            return Err(Error::Format(format!(
                "unsupported manifest format version {version}"
            )));
        }
        postcard::from_bytes(bytes).map_err(|e| Error::Format(format!("manifest decode: {e}")))
    }

    /// Split the serialized manifest into part bodies (SPEC §6.3), each at
    /// most `max_body` bytes including the 6-byte part header. Index in the
    /// returned vector is the part number (the record header's `seq`).
    pub fn to_parts(&self, max_body: usize) -> Result<Vec<Vec<u8>>> {
        split_parts(&self.to_bytes()?, max_body)
    }

    /// Total number of packets over all videos (sum of inclusive ranges).
    pub fn total_packets(&self) -> u64 {
        self.videos
            .iter()
            .map(|v| u64::from(v.last_seq).saturating_sub(u64::from(v.first_seq)) + 1)
            .sum()
    }

    /// Index of the video whose range contains `seq`, if any.
    pub fn video_for_seq(&self, seq: u32) -> Option<u16> {
        self.videos
            .iter()
            .find(|v| v.first_seq <= seq && seq <= v.last_seq)
            .map(|v| v.index)
    }
}

/// Split serialized manifest bytes into part bodies (SPEC §6.3).
pub fn split_parts(manifest: &[u8], max_body: usize) -> Result<Vec<Vec<u8>>> {
    if max_body <= PART_HEADER_LEN {
        return Err(Error::InvalidInput(format!(
            "max manifest body {max_body} too small (need > {PART_HEADER_LEN})"
        )));
    }
    let manifest_len = u32::try_from(manifest.len())
        .map_err(|_| Error::InvalidInput("manifest too large".into()))?;
    let chunk = max_body - PART_HEADER_LEN;
    let count = manifest.len().div_ceil(chunk).max(1);
    let part_count = u16::try_from(count)
        .map_err(|_| Error::InvalidInput(format!("manifest needs {count} parts; at most 65535")))?;
    Ok(manifest
        .chunks(chunk)
        .chain(manifest.is_empty().then_some(&[][..]))
        .map(|c| {
            let mut body = Vec::with_capacity(PART_HEADER_LEN + c.len());
            body.extend_from_slice(&part_count.to_le_bytes());
            body.extend_from_slice(&manifest_len.to_le_bytes());
            body.extend_from_slice(c);
            body
        })
        .collect())
}

/// Collects manifest parts (any order, duplicates allowed) until complete.
#[derive(Debug, Default)]
pub struct ManifestAssembler {
    /// `(part_count, manifest_len)` fixed by the first part seen.
    shape: Option<(u16, u32)>,
    parts: Vec<Option<Vec<u8>>>,
}

impl ManifestAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a part body with its part index (the record header's `seq`).
    ///
    /// Returns `Ok(true)` once all parts are present. Inconsistent
    /// `part_count`/`manifest_len`, an out-of-range index, or a duplicate
    /// index with different content give [`Error::Format`] and leave the
    /// assembler unchanged.
    pub fn add_part(&mut self, index: u32, body: &[u8]) -> Result<bool> {
        if body.len() < PART_HEADER_LEN {
            return Err(Error::Format("manifest part too short".into()));
        }
        let part_count = u16::from_le_bytes([body[0], body[1]]);
        let manifest_len = u32::from_le_bytes(body[2..6].try_into().expect("4 bytes"));
        if part_count == 0 {
            return Err(Error::Format("manifest part_count is zero".into()));
        }
        if index >= u32::from(part_count) {
            return Err(Error::Format(format!(
                "manifest part index {index} out of range (part_count {part_count})"
            )));
        }
        if let Some(shape) = self.shape
            && shape != (part_count, manifest_len)
        {
            return Err(Error::Format(
                "inconsistent manifest part_count/manifest_len between parts".into(),
            ));
        }
        let data = &body[PART_HEADER_LEN..];
        let slot_idx = index as usize;
        if self.shape.is_none() {
            self.shape = Some((part_count, manifest_len));
            self.parts = vec![None; usize::from(part_count)];
        }
        match &self.parts[slot_idx] {
            Some(existing) if existing != data => {
                return Err(Error::Format(format!(
                    "conflicting duplicate manifest part {index}"
                )));
            }
            Some(_) => {}
            None => self.parts[slot_idx] = Some(data.to_vec()),
        }
        Ok(self.is_complete())
    }

    /// Whether every part has been received.
    pub fn is_complete(&self) -> bool {
        self.shape.is_some() && self.parts.iter().all(Option::is_some)
    }

    /// Parts received so far and the total expected (if known).
    pub fn progress(&self) -> (usize, Option<usize>) {
        (
            self.parts.iter().flatten().count(),
            self.shape.map(|(c, _)| usize::from(c)),
        )
    }

    /// The manifest, if all parts are present; `Ok(None)` if still incomplete.
    /// Fails with [`Error::Format`] if the joined length or content is bad.
    pub fn finish(&self) -> Result<Option<Manifest>> {
        let Some((_, manifest_len)) = self.shape else {
            return Ok(None);
        };
        if !self.is_complete() {
            return Ok(None);
        }
        let bytes: Vec<u8> = self.parts.iter().flatten().flatten().copied().collect();
        if bytes.len() as u64 != u64::from(manifest_len) {
            return Err(Error::Format(format!(
                "manifest length {} does not match declared {manifest_len}",
                bytes.len()
            )));
        }
        Manifest::from_bytes(&bytes).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(videos: usize) -> Manifest {
        Manifest {
            format_version: FORMAT_VERSION,
            tool_version: "0.1.0".into(),
            set_id: [9; 8],
            created_unix: 1_700_000_000,
            file: FileInfo {
                name: Some("data.bin".into()),
                size: 123_456_789,
                sha256: [0xAB; 32],
                modified_unix: Some(1_699_999_000),
                unix_mode: Some(0o644),
            },
            codec: CodecParams::default(),
            layout: LayoutParams::default(),
            fec: FecParams {
                oti: [1; 12],
                symbol_size: 1000,
                source_blocks: 1,
                source_symbols: 5000,
                repair_symbols: 750,
                repair_ratio_permille: 150,
            },
            videos: (0..videos)
                .map(|i| VideoPlan {
                    index: i as u16,
                    first_seq: (i * 100) as u32,
                    last_seq: (i * 100 + 99) as u32,
                })
                .collect(),
        }
    }

    #[test]
    fn round_trip() {
        let m = sample(3);
        assert_eq!(Manifest::from_bytes(&m.to_bytes().unwrap()).unwrap(), m);
    }

    #[test]
    fn json_uses_hex_for_hashes() {
        let m = sample(1);
        let json = serde_json::to_value(&m).unwrap();
        assert_eq!(json["set_id"], "0909090909090909");
        assert_eq!(json["file"]["sha256"], "ab".repeat(32));
        let back: Manifest = serde_json::from_value(json).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn round_trip_without_name_or_metadata() {
        let mut m = sample(1);
        m.file.name = None;
        m.file.modified_unix = None;
        m.file.unix_mode = None;
        assert_eq!(Manifest::from_bytes(&m.to_bytes().unwrap()).unwrap(), m);
    }

    #[test]
    fn rejects_unsupported_version() {
        let mut m = sample(1);
        m.format_version = 2;
        let e = Manifest::from_bytes(&m.to_bytes().unwrap()).unwrap_err();
        assert!(matches!(e, Error::Format(_)));
        assert!(e.to_string().contains("version"));
    }

    #[test]
    fn rejects_garbage_and_truncation() {
        assert!(matches!(Manifest::from_bytes(&[]), Err(Error::Format(_))));
        let b = sample(2).to_bytes().unwrap();
        assert!(matches!(
            Manifest::from_bytes(&b[..b.len() - 3]),
            Err(Error::Format(_))
        ));
    }

    #[test]
    fn helpers() {
        let m = sample(3);
        assert_eq!(m.total_packets(), 300);
        assert_eq!(m.video_for_seq(0), Some(0));
        assert_eq!(m.video_for_seq(99), Some(0));
        assert_eq!(m.video_for_seq(100), Some(1));
        assert_eq!(m.video_for_seq(299), Some(2));
        assert_eq!(m.video_for_seq(300), None);
        assert_eq!(sample(0).total_packets(), 0);
    }

    #[test]
    fn small_manifest_is_one_part() {
        let m = sample(2);
        let parts = m.to_parts(2000).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(&parts[0][0..2], &1u16.to_le_bytes());
        assert_eq!(
            &parts[0][2..6],
            &(m.to_bytes().unwrap().len() as u32).to_le_bytes()
        );
    }

    #[test]
    fn large_manifest_splits_and_reassembles() {
        let m = sample(2000);
        let parts = m.to_parts(500).unwrap();
        assert!(parts.len() > 3, "got {}", parts.len());
        assert!(parts.iter().all(|p| p.len() <= 500));
        let mut asm = ManifestAssembler::new();
        for (i, p) in parts.iter().enumerate() {
            let done = asm.add_part(i as u32, p).unwrap();
            assert_eq!(done, i == parts.len() - 1);
        }
        assert_eq!(asm.finish().unwrap().unwrap(), m);
    }

    #[test]
    fn out_of_order_with_duplicates() {
        let m = sample(500);
        let parts = m.to_parts(300).unwrap();
        assert!(parts.len() >= 3);
        let mut asm = ManifestAssembler::new();
        for i in (0..parts.len()).rev() {
            asm.add_part(i as u32, &parts[i]).unwrap();
            asm.add_part(i as u32, &parts[i]).unwrap();
        }
        assert!(asm.is_complete());
        assert_eq!(asm.finish().unwrap().unwrap(), m);
    }

    #[test]
    fn missing_part_is_incomplete() {
        let m = sample(500);
        let parts = m.to_parts(300).unwrap();
        let mut asm = ManifestAssembler::new();
        assert_eq!(asm.finish().unwrap(), None);
        for (i, p) in parts.iter().enumerate().skip(1) {
            assert!(!asm.add_part(i as u32, p).unwrap());
        }
        assert!(!asm.is_complete());
        assert_eq!(asm.finish().unwrap(), None);
        assert_eq!(asm.progress(), (parts.len() - 1, Some(parts.len())));
        assert!(asm.add_part(0, &parts[0]).unwrap());
        assert_eq!(asm.finish().unwrap().unwrap(), m);
    }

    #[test]
    fn inconsistent_parts_rejected() {
        let m = sample(500);
        let parts = m.to_parts(300).unwrap();
        let mut asm = ManifestAssembler::new();
        asm.add_part(0, &parts[0]).unwrap();

        let mut bad_count = parts[1].clone();
        bad_count[0] = bad_count[0].wrapping_add(1);
        assert!(matches!(asm.add_part(1, &bad_count), Err(Error::Format(_))));

        let mut bad_len = parts[1].clone();
        bad_len[2] ^= 1;
        assert!(matches!(asm.add_part(1, &bad_len), Err(Error::Format(_))));

        // Conflicting duplicate, out-of-range index, short body.
        let mut conflict = parts[0].clone();
        *conflict.last_mut().unwrap() ^= 1;
        assert!(matches!(asm.add_part(0, &conflict), Err(Error::Format(_))));
        assert!(matches!(
            asm.add_part(parts.len() as u32, &parts[1]),
            Err(Error::Format(_))
        ));
        assert!(matches!(asm.add_part(0, &[1, 2]), Err(Error::Format(_))));

        // Still usable afterwards.
        for (i, p) in parts.iter().enumerate() {
            asm.add_part(i as u32, p).unwrap();
        }
        assert_eq!(asm.finish().unwrap().unwrap(), m);
    }

    #[test]
    fn declared_length_mismatch_rejected() {
        let mut asm = ManifestAssembler::new();
        let mut body = vec![1, 0];
        body.extend_from_slice(&99u32.to_le_bytes());
        body.extend_from_slice(&[1, 2, 3]);
        assert!(asm.add_part(0, &body).unwrap());
        assert!(matches!(asm.finish(), Err(Error::Format(_))));
    }

    #[test]
    fn split_rejects_tiny_max_body() {
        let m = sample(1);
        assert!(matches!(m.to_parts(6), Err(Error::InvalidInput(_))));
        assert!(m.to_parts(7).is_ok());
    }

    #[test]
    fn split_exact_boundary() {
        let parts = split_parts(&[1u8; 20], 6 + 10).unwrap();
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|p| p.len() == 16));
        let parts = split_parts(&[1u8; 21], 6 + 10).unwrap();
        assert_eq!(parts.len(), 3);
    }
}
