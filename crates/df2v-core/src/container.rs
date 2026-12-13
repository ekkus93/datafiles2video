//! Frame record format: build, parse, CRC check, `set_id` (SPEC §5).

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// Magic bytes at the start of every frame record.
pub const MAGIC: [u8; 4] = *b"DF2V";
/// Container format version written and accepted by this crate.
pub const VERSION: u8 = 1;
/// Fixed per-record overhead: 26-byte header plus 4-byte CRC (SPEC §5).
pub const RECORD_OVERHEAD: usize = 30;
pub(crate) const HEADER_LEN: usize = 26;

/// What a frame record's body contains (SPEC §5, `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    /// A manifest part (SPEC §6.3).
    Manifest = 0,
    /// A FEC packet (SPEC §7.3).
    Packet = 1,
}

impl FrameKind {
    fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(FrameKind::Manifest),
            1 => Ok(FrameKind::Packet),
            other => Err(Error::Format(format!("unknown frame kind {other}"))),
        }
    }
}

/// One frame record (SPEC §5): header fields plus body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRecord {
    pub kind: FrameKind,
    /// Flag bits; zero in v1. Unknown bits are ignored by decoders.
    pub flags: u8,
    pub set_id: [u8; 8],
    /// Packet: global sequence number. Manifest part: part index.
    pub seq: u32,
    pub video_index: u16,
    pub video_count: u16,
    pub body: Vec<u8>,
}

impl FrameRecord {
    /// Serialized length in bytes.
    pub fn encoded_len(&self) -> usize {
        RECORD_OVERHEAD + self.body.len()
    }

    /// Serialize to bytes (little-endian, CRC-32 IEEE trailer).
    ///
    /// Fails with [`Error::InvalidInput`] if the body exceeds 65535 bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let body_len = u16::try_from(self.body.len()).map_err(|_| {
            Error::InvalidInput(format!(
                "frame record body of {} bytes exceeds 65535",
                self.body.len()
            ))
        })?;
        let mut out = Vec::with_capacity(self.encoded_len());
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.push(self.kind as u8);
        out.push(self.flags);
        out.push(0); // reserved
        out.extend_from_slice(&self.set_id);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.video_index.to_le_bytes());
        out.extend_from_slice(&self.video_count.to_le_bytes());
        out.extend_from_slice(&body_len.to_le_bytes());
        out.extend_from_slice(&self.body);
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        Ok(out)
    }

    /// Parse and validate a frame record (SPEC §5.2): magic, version,
    /// `body_len` against the input length, and CRC. Malformed input gives
    /// [`Error::Format`].
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < RECORD_OVERHEAD {
            return Err(Error::Format(format!(
                "frame record too short: {} bytes",
                bytes.len()
            )));
        }
        if bytes[0..4] != MAGIC {
            return Err(Error::Format("bad magic".into()));
        }
        if bytes[4] != VERSION {
            return Err(Error::Format(format!(
                "unsupported container version {}",
                bytes[4]
            )));
        }
        let body_len = usize::from(u16::from_le_bytes([bytes[24], bytes[25]]));
        if bytes.len() != RECORD_OVERHEAD + body_len {
            return Err(Error::Format(format!(
                "body_len {body_len} inconsistent with record length {}",
                bytes.len()
            )));
        }
        let crc_at = HEADER_LEN + body_len;
        let stored = u32::from_le_bytes(bytes[crc_at..].try_into().expect("4 bytes"));
        if crc32fast::hash(&bytes[..crc_at]) != stored {
            return Err(Error::Format("CRC mismatch".into()));
        }
        let kind = FrameKind::from_u8(bytes[5])?;
        Ok(FrameRecord {
            kind,
            flags: bytes[6],
            set_id: bytes[8..16].try_into().expect("8 bytes"),
            seq: u32::from_le_bytes(bytes[16..20].try_into().expect("4 bytes")),
            video_index: u16::from_le_bytes([bytes[20], bytes[21]]),
            video_count: u16::from_le_bytes([bytes[22], bytes[23]]),
            body: bytes[HEADER_LEN..crc_at].to_vec(),
        })
    }

    /// Check this record against a known manifest's `set_id` and
    /// `video_count` (SPEC §5.2). Mismatch gives [`Error::IncompatibleSet`].
    pub fn check_against(&self, set_id: &[u8; 8], video_count: u16) -> Result<()> {
        if &self.set_id == set_id && self.video_count == video_count {
            Ok(())
        } else {
            Err(Error::IncompatibleSet)
        }
    }
}

/// `set_id` = first 8 bytes of `SHA-256(file_sha256 ‖ settings)` (SPEC §5.1).
/// `settings` is the caller's canonical serialization of the encoding settings.
pub fn compute_set_id(file_sha256: &[u8; 32], settings: &[u8]) -> [u8; 8] {
    let mut h = Sha256::new();
    h.update(file_sha256);
    h.update(settings);
    let digest = h.finalize();
    digest[..8].try_into().expect("8 bytes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample(body: Vec<u8>) -> FrameRecord {
        FrameRecord {
            kind: FrameKind::Packet,
            flags: 0,
            set_id: [1, 2, 3, 4, 5, 6, 7, 8],
            seq: 0x0102_0304,
            video_index: 3,
            video_count: 9,
            body,
        }
    }

    /// Recompute the CRC trailer after tampering with a field.
    fn refresh_crc(b: &mut [u8]) {
        let n = b.len() - 4;
        let crc = crc32fast::hash(&b[..n]);
        b[n..].copy_from_slice(&crc.to_le_bytes());
    }

    #[test]
    fn layout_matches_spec() {
        let b = sample(vec![0xAA, 0xBB]).encode().unwrap();
        assert_eq!(b.len(), RECORD_OVERHEAD + 2);
        assert_eq!(&b[0..4], b"DF2V");
        assert_eq!(b[4], 1);
        assert_eq!(b[5], 1);
        assert_eq!(&b[16..20], &[4, 3, 2, 1]);
        assert_eq!(&b[20..22], &[3, 0]);
        assert_eq!(&b[22..24], &[9, 0]);
        assert_eq!(&b[24..26], &[2, 0]);
        assert_eq!(&b[26..28], &[0xAA, 0xBB]);
    }

    #[test]
    fn round_trip_both_kinds_and_empty_body() {
        for kind in [FrameKind::Manifest, FrameKind::Packet] {
            for body in [vec![], vec![7u8; 1000]] {
                let mut r = sample(body);
                r.kind = kind;
                let bytes = r.encode().unwrap();
                assert_eq!(bytes.len(), r.encoded_len());
                assert_eq!(FrameRecord::parse(&bytes).unwrap(), r);
            }
        }
    }

    #[test]
    fn max_body_round_trips_and_oversize_rejected() {
        let r = sample(vec![1; 65535]);
        assert_eq!(FrameRecord::parse(&r.encode().unwrap()).unwrap(), r);
        let r = sample(vec![1; 65536]);
        assert!(matches!(r.encode(), Err(Error::InvalidInput(_))));
    }

    #[test]
    fn every_flipped_bit_is_rejected() {
        let bytes = sample(vec![9, 8, 7, 6, 5]).encode().unwrap();
        for i in 0..bytes.len() {
            for bit in 0..8 {
                let mut m = bytes.clone();
                m[i] ^= 1 << bit;
                assert!(
                    matches!(FrameRecord::parse(&m), Err(Error::Format(_))),
                    "byte {i} bit {bit} accepted"
                );
            }
        }
    }

    #[test]
    fn rejects_wrong_magic_with_valid_crc() {
        let mut b = sample(vec![1]).encode().unwrap();
        b[0] = b'X';
        refresh_crc(&mut b);
        let e = FrameRecord::parse(&b).unwrap_err();
        assert!(e.to_string().contains("magic"), "{e}");
    }

    #[test]
    fn rejects_unsupported_version_with_valid_crc() {
        let mut b = sample(vec![1]).encode().unwrap();
        b[4] = 2;
        refresh_crc(&mut b);
        let e = FrameRecord::parse(&b).unwrap_err();
        assert!(e.to_string().contains("version"), "{e}");
    }

    #[test]
    fn rejects_truncated_and_trailing_input() {
        let b = sample(vec![1, 2, 3]).encode().unwrap();
        for n in 0..b.len() {
            assert!(matches!(FrameRecord::parse(&b[..n]), Err(Error::Format(_))));
        }
        let mut longer = b.clone();
        longer.push(0);
        assert!(matches!(FrameRecord::parse(&longer), Err(Error::Format(_))));
    }

    #[test]
    fn unknown_flag_bits_accepted() {
        let mut r = sample(vec![5]);
        r.flags = 0b1010_0101;
        let parsed = FrameRecord::parse(&r.encode().unwrap()).unwrap();
        assert_eq!(parsed.flags, 0b1010_0101);
    }

    #[test]
    fn unknown_kind_rejected() {
        let mut b = sample(vec![1]).encode().unwrap();
        b[5] = 7;
        refresh_crc(&mut b);
        assert!(matches!(FrameRecord::parse(&b), Err(Error::Format(_))));
    }

    #[test]
    fn check_against_manifest() {
        let r = sample(vec![]);
        assert!(r.check_against(&r.set_id, 9).is_ok());
        assert!(matches!(
            r.check_against(&[0; 8], 9),
            Err(Error::IncompatibleSet)
        ));
        assert!(matches!(
            r.check_against(&r.set_id, 10),
            Err(Error::IncompatibleSet)
        ));
    }

    #[test]
    fn set_id_is_deterministic_and_sensitive() {
        let h = [7u8; 32];
        let a = compute_set_id(&h, b"settings-a");
        assert_eq!(a, compute_set_id(&h, b"settings-a"));
        assert_ne!(a, compute_set_id(&h, b"settings-b"));
        assert_ne!(a, compute_set_id(&[8u8; 32], b"settings-a"));
    }

    #[test]
    fn set_id_matches_sha256_prefix() {
        let h = [0u8; 32];
        let mut cat = h.to_vec();
        cat.extend_from_slice(b"abc");
        let full = Sha256::digest(&cat);
        assert_eq!(compute_set_id(&h, b"abc")[..], full[..8]);
    }

    proptest! {
        #[test]
        fn prop_round_trip(
            body in proptest::collection::vec(any::<u8>(), 0..2000),
            seq in any::<u32>(),
            vi in any::<u16>(),
            vc in any::<u16>(),
            flags in any::<u8>(),
            set_id in any::<[u8; 8]>(),
            manifest in any::<bool>(),
        ) {
            let r = FrameRecord {
                kind: if manifest { FrameKind::Manifest } else { FrameKind::Packet },
                flags, set_id, seq, video_index: vi, video_count: vc, body,
            };
            prop_assert_eq!(FrameRecord::parse(&r.encode().unwrap()).unwrap(), r);
        }

        #[test]
        fn prop_parse_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            let _ = FrameRecord::parse(&bytes);
        }
    }
}
