//! QR-code frame codec (SPEC §8.2).
//!
//! Each frame record is stored in one byte-mode QR code of a fixed version and
//! ECC level. Decoding uses `rqrr`'s raw-bytes API so arbitrary binary data
//! round-trips (its `String` API would reject non-UTF-8 payloads).

use image::{GrayImage, Luma};
use qrcode::bits::Bits;
use qrcode::{Color, EcLevel, QrCode, Version};

use super::FrameCodec;
use crate::params::{CodecParams, QrEcc};
use crate::{Error, Result};

#[cfg(not(any(feature = "rxing", feature = "rqrr")))]
compile_error!("df2v-core needs at least one QR reader feature: `rxing` or `rqrr`");

/// Which QR reader `detect` uses (SPEC §8.2). This is a decode-side choice
/// and is not recorded in the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QrDecoder {
    /// rxing only: fast and robust (see `docs/notes/qr-decoder-eval.md`).
    #[cfg(feature = "rxing")]
    Rxing,
    /// rqrr only, with extra thresholding and blank-and-retry rounds.
    #[cfg(feature = "rqrr")]
    Rqrr,
    /// rxing first; rqrr only when rxing finds fewer codes than expected
    /// (see [`QrCodec::with_expected_tiles`]), merging the results.
    #[cfg(all(feature = "rxing", feature = "rqrr"))]
    RxingWithFallback,
}

impl Default for QrDecoder {
    fn default() -> Self {
        #[cfg(all(feature = "rxing", feature = "rqrr"))]
        return QrDecoder::RxingWithFallback;
        #[cfg(all(feature = "rxing", not(feature = "rqrr")))]
        return QrDecoder::Rxing;
        #[cfg(all(feature = "rqrr", not(feature = "rxing")))]
        return QrDecoder::Rqrr;
    }
}

/// Frame codec that draws one QR code per tile (SPEC §8.2).
#[derive(Debug, Clone)]
pub struct QrCodec {
    version: u8,
    ecc: QrEcc,
    module_px: u32,
    quiet_zone: u32,
    capacity: usize,
    decoder: QrDecoder,
    expected_tiles: Option<usize>,
}

impl QrCodec {
    /// Validate `params` (must be `CodecParams::Qr`) and build the codec.
    pub fn new(params: CodecParams) -> Result<QrCodec> {
        let CodecParams::Qr {
            version,
            ecc,
            module_px,
            quiet_zone,
        } = params
        else {
            return Err(Error::InvalidInput("QrCodec needs CodecParams::Qr".into()));
        };
        if !(1..=40).contains(&version) {
            return Err(Error::InvalidInput(format!(
                "QR version must be 1..=40, got {version}"
            )));
        }
        if module_px < 1 {
            return Err(Error::InvalidInput("module_px must be at least 1".into()));
        }
        // Keep the tile size well inside u32 and the image allocation sane.
        if module_px > 256 || quiet_zone > 1024 {
            return Err(Error::InvalidInput(
                "module_px or quiet_zone is unreasonably large".into(),
            ));
        }
        let capacity = byte_capacity(version, ecc)?;
        Ok(QrCodec {
            version,
            ecc,
            module_px,
            quiet_zone,
            capacity,
            decoder: QrDecoder::default(),
            expected_tiles: None,
        })
    }

    /// Choose the QR reader used by `detect`.
    pub fn with_decoder(mut self, decoder: QrDecoder) -> Self {
        self.decoder = decoder;
        self
    }

    /// Tell `detect` how many codes a frame normally holds (the layout's slot
    /// count). With [`QrDecoder::RxingWithFallback`], rqrr runs only when rxing
    /// finds fewer than this; without it, only when rxing finds none.
    pub fn with_expected_tiles(mut self, n: usize) -> Self {
        self.expected_tiles = Some(n);
        self
    }

    pub fn decoder(&self) -> QrDecoder {
        self.decoder
    }
}

fn ec_level(ecc: QrEcc) -> EcLevel {
    match ecc {
        QrEcc::L => EcLevel::L,
        QrEcc::M => EcLevel::M,
        QrEcc::Q => EcLevel::Q,
        QrEcc::H => EcLevel::H,
    }
}

/// Byte-mode data capacity of a QR version at an ECC level (ISO 18004).
fn byte_capacity(version: u8, ecc: QrEcc) -> Result<usize> {
    let bits = Bits::new(Version::Normal(i16::from(version)));
    let data_bits = bits
        .max_len(ec_level(ecc))
        .map_err(|e| Error::Codec(format!("QR capacity lookup failed: {e}")))?;
    // 4-bit mode indicator plus the character-count field (8 bits for
    // versions 1..=9, 16 bits otherwise).
    let header = 4 + if version <= 9 { 8 } else { 16 };
    Ok((data_bits - header) / 8)
}

impl FrameCodec for QrCodec {
    fn params(&self) -> CodecParams {
        CodecParams::Qr {
            version: self.version,
            ecc: self.ecc,
            module_px: self.module_px,
            quiet_zone: self.quiet_zone,
        }
    }

    /// Byte-mode capacity, e.g. 2331 bytes for version 40-M.
    fn tile_capacity(&self) -> usize {
        self.capacity
    }

    fn tile_size(&self) -> (u32, u32) {
        let side = (17 + 4 * u32::from(self.version) + 2 * self.quiet_zone) * self.module_px;
        (side, side)
    }

    fn render(&self, record: &[u8]) -> Result<GrayImage> {
        if record.len() > self.capacity {
            return Err(Error::Codec(format!(
                "record of {} bytes exceeds QR capacity of {} bytes",
                record.len(),
                self.capacity
            )));
        }
        let level = ec_level(self.ecc);
        let version = Version::Normal(i16::from(self.version));
        let mut bits = Bits::new(version);
        bits.push_byte_data(record)
            .and_then(|()| bits.push_terminator(level))
            .map_err(|e| Error::Codec(format!("QR encoding failed: {e}")))?;
        let code = QrCode::with_bits(bits, level)
            .map_err(|e| Error::Codec(format!("QR encoding failed: {e}")))?;

        let modules = code.width();
        let colors = code.to_colors();
        let (side, _) = self.tile_size();
        let mut img = GrayImage::from_pixel(side, side, Luma([255]));
        let mp = self.module_px;
        let qz = self.quiet_zone;
        for (i, c) in colors.iter().enumerate() {
            if *c != Color::Dark {
                continue;
            }
            let x0 = (u32::try_from(i % modules).unwrap_or(0) + qz) * mp;
            let y0 = (u32::try_from(i / modules).unwrap_or(0) + qz) * mp;
            for y in y0..y0 + mp {
                for x in x0..x0 + mp {
                    img.put_pixel(x, y, Luma([0]));
                }
            }
        }
        Ok(img)
    }

    fn detect(&self, frame: &GrayImage) -> Vec<Vec<u8>> {
        if frame.width() == 0 || frame.height() == 0 {
            return Vec::new();
        }
        match self.decoder {
            #[cfg(feature = "rxing")]
            QrDecoder::Rxing => rxing_detect(frame),
            #[cfg(feature = "rqrr")]
            QrDecoder::Rqrr => decode_all(frame),
            #[cfg(all(feature = "rxing", feature = "rqrr"))]
            QrDecoder::RxingWithFallback => {
                let mut found = rxing_detect(frame);
                let wanted = self.expected_tiles.unwrap_or(1);
                if found.len() < wanted {
                    for p in decode_all(frame) {
                        if !found.contains(&p) {
                            found.push(p);
                        }
                    }
                }
                found
            }
        }
    }
}

/// Find and decode every QR code in `frame` with rxing, keeping raw bytes.
///
/// `getText()` is a lossy text decode, but `getRawBytes()` returns the exact
/// byte-mode payload. Duplicates are removed. Failures yield an empty list.
#[cfg(feature = "rxing")]
fn rxing_detect(frame: &GrayImage) -> Vec<Vec<u8>> {
    use rxing::{BarcodeFormat, DecodeHints};
    let mut hints = DecodeHints {
        PossibleFormats: Some(std::collections::HashSet::from([BarcodeFormat::QR_CODE])),
        TryHarder: Some(true),
        ..Default::default()
    };
    let Ok(results) = rxing::helpers::detect_multiple_in_luma_with_hints(
        frame.as_raw().clone(),
        frame.width(),
        frame.height(),
        &mut hints,
    ) else {
        return Vec::new();
    };
    let mut found: Vec<Vec<u8>> = Vec::new();
    for r in &results {
        let bytes = r.getRawBytes().to_vec();
        if !found.contains(&bytes) {
            found.push(bytes);
        }
    }
    found
}

/// Decode every grid rqrr locates; returns payloads with their bounding boxes
/// (x0, y0, x1, y1). Failures are dropped silently.
#[cfg(feature = "rqrr")]
macro_rules! decode_grids {
    ($prepared:expr) => {
        $prepared
            .detect_grids()
            .into_iter()
            .filter_map(|grid| {
                let mut out = Vec::new();
                grid.decode_to(&mut out).ok()?;
                let xs = grid.bounds.map(|p| p.x);
                let ys = grid.bounds.map(|p| p.y);
                let bbox = (
                    xs.iter().copied().min().unwrap_or(0),
                    ys.iter().copied().min().unwrap_or(0),
                    xs.iter().copied().max().unwrap_or(0),
                    ys.iter().copied().max().unwrap_or(0),
                );
                Some((out, bbox))
            })
            .collect::<Vec<(Vec<u8>, (i32, i32, i32, i32))>>()
    };
}

/// Upper bound on blank-and-retry rounds per stage in [`decode_all`].
#[cfg(feature = "rqrr")]
const MAX_ROUNDS: usize = 8;

/// Find and decode every QR code in `frame` with rqrr, keeping raw bytes.
///
/// Stage 1 searches the frame as is, stage 2 searches what is left after an
/// unsharp mask (which recovers some tiles lost to resampling blur). Within a
/// stage, each round runs two binarisations, rqrr's own adaptive one and a
/// global Otsu threshold, which find different tiles on degraded frames.
/// Decoded tiles are painted white and the search repeats, because rqrr can
/// mis-group finder patterns of neighbouring tiles; a stage ends when a round
/// finds nothing new. See `docs/notes/qr-decoder-eval.md`.
#[cfg(feature = "rqrr")]
fn decode_all(frame: &GrayImage) -> Vec<Vec<u8>> {
    let mut found: Vec<Vec<u8>> = Vec::new();
    if frame.width() == 0 || frame.height() == 0 {
        return found;
    }
    let mut img = frame.clone();
    search_rounds(&mut img, &mut found);
    let mut sharpened = image::imageops::unsharpen(&img, 2.0, 5);
    search_rounds(&mut sharpened, &mut found);
    found
}

/// Repeat detection on `img`, whitening each decoded tile, until a round finds
/// nothing new. New payloads are appended to `found`.
#[cfg(feature = "rqrr")]
fn search_rounds(img: &mut GrayImage, found: &mut Vec<Vec<u8>>) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    for _ in 0..MAX_ROUNDS {
        let raw = img.as_raw();
        let thr = otsu(img);
        let mut adaptive = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| raw[y * w + x]);
        let mut hits = decode_grids!(adaptive);
        let mut global =
            rqrr::PreparedImage::prepare_from_bitmap(w, h, |x, y| raw[y * w + x] <= thr);
        hits.extend(decode_grids!(global));

        let mut progressed = false;
        for (payload, (x0, y0, x1, y1)) in hits {
            let x0 = x0.clamp(0, img.width() as i32) as u32;
            let y0 = y0.clamp(0, img.height() as i32) as u32;
            let x1 = (x1.max(0) as u32).min(img.width() - 1);
            let y1 = (y1.max(0) as u32).min(img.height() - 1);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    img.put_pixel(x, y, Luma([255]));
                }
            }
            if !found.contains(&payload) {
                found.push(payload);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
}

/// Global Otsu threshold: pixels `<=` the result are treated as dark.
#[cfg(feature = "rqrr")]
fn otsu(frame: &GrayImage) -> u8 {
    let mut hist = [0u64; 256];
    for p in frame.pixels() {
        hist[usize::from(p.0[0])] += 1;
    }
    let total: u64 = hist.iter().sum();
    let sum_all: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let (mut wb, mut sb, mut best, mut thr) = (0u64, 0f64, -1f64, 128u8);
    for (t, &c) in hist.iter().enumerate() {
        wb += c;
        if wb == 0 {
            continue;
        }
        let wf = total - wb;
        if wf == 0 {
            break;
        }
        sb += t as f64 * c as f64;
        let mb = sb / wb as f64;
        let mf = (sum_all - sb) / wf as f64;
        let var = wb as f64 * wf as f64 * (mb - mf) * (mb - mf);
        if var > best {
            best = var;
            thr = t as u8;
        }
    }
    thr
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::imageops::{self, FilterType};

    /// Small deterministic PRNG (xorshift64*), avoids a rand dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            let mut v: Vec<u8> = (0..n).map(|_| (self.next() >> 24) as u8).collect();
            if n >= 2 {
                v[0] = 0x00;
                v[n - 1] = 0xFF;
            }
            v
        }
        /// Uniform-ish float in (0, 1).
        fn unit(&mut self) -> f64 {
            ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let (u1, u2) = (self.unit(), self.unit());
            (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
        }
    }

    fn codec(version: u8, ecc: QrEcc, module_px: u32) -> QrCodec {
        QrCodec::new(CodecParams::Qr {
            version,
            ecc,
            module_px,
            quiet_zone: 4,
        })
        .unwrap()
    }

    fn default_codec() -> QrCodec {
        QrCodec::new(CodecParams::default_qr()).unwrap()
    }

    /// Paste tiles onto a white canvas at the given positions.
    fn compose(w: u32, h: u32, tiles: &[(&GrayImage, u32, u32)]) -> GrayImage {
        let mut canvas = GrayImage::from_pixel(w, h, Luma([255]));
        for (tile, x, y) in tiles {
            imageops::replace(&mut canvas, *tile, i64::from(*x), i64::from(*y));
        }
        canvas
    }

    /// Two default tiles on a 1920x1080 canvas, plus their payloads.
    pub(super) fn two_tile_frame(seed: u64) -> (GrayImage, Vec<Vec<u8>>) {
        let c = default_codec();
        let mut rng = Rng(seed);
        let a = rng.bytes(c.tile_capacity());
        let b = rng.bytes(c.tile_capacity());
        let (ta, tb) = (c.render(&a).unwrap(), c.render(&b).unwrap());
        let (tw, th) = c.tile_size();
        let y = (1080 - th) / 2;
        let frame = compose(1920, 1080, &[(&ta, 20, y), (&tb, 20 + tw + 20, y)]);
        (frame, vec![a, b])
    }

    fn found_all(c: &QrCodec, frame: &GrayImage, expect: &[Vec<u8>]) -> usize {
        let got = c.detect(frame);
        expect.iter().filter(|e| got.contains(e)).count()
    }

    pub(super) fn blur(img: &GrayImage, sigma: f32) -> GrayImage {
        imageops::blur(img, sigma)
    }

    pub(super) fn jpeg(img: &GrayImage, quality: u8) -> GrayImage {
        let mut buf = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
        img.write_with_encoder(enc).unwrap();
        image::load_from_memory_with_format(&buf, image::ImageFormat::Jpeg)
            .unwrap()
            .to_luma8()
    }

    pub(super) fn rescale(img: &GrayImage, w: u32, h: u32) -> GrayImage {
        let down = imageops::resize(img, w, h, FilterType::Triangle);
        imageops::resize(&down, img.width(), img.height(), FilterType::Triangle)
    }

    pub(super) fn noise(img: &GrayImage, sigma: f64, seed: u64) -> GrayImage {
        let mut rng = Rng(seed);
        let mut out = img.clone();
        for p in out.pixels_mut() {
            let v = f64::from(p.0[0]) + sigma * rng.gauss();
            p.0[0] = v.round().clamp(0.0, 255.0) as u8;
        }
        out
    }

    #[test]
    fn capacities_match_standard() {
        // ISO/IEC 18004 byte-mode capacities.
        let cases = [
            (1, QrEcc::L, 17),
            (1, QrEcc::M, 14),
            (1, QrEcc::Q, 11),
            (1, QrEcc::H, 7),
            (10, QrEcc::M, 213),
            (40, QrEcc::L, 2953),
            (40, QrEcc::M, 2331),
            (40, QrEcc::Q, 1663),
            (40, QrEcc::H, 1273),
        ];
        for (v, ecc, cap) in cases {
            assert_eq!(codec(v, ecc, 1).tile_capacity(), cap, "v{v} {ecc:?}");
        }
    }

    #[test]
    fn tile_size_formula() {
        let c = default_codec();
        assert_eq!(c.tile_size(), (925, 925));
        let img = c.render(b"hi").unwrap();
        assert_eq!(img.dimensions(), c.tile_size());
    }

    #[test]
    fn rejects_bad_params() {
        for (version, module_px) in [(0, 5), (41, 5), (10, 0)] {
            let r = QrCodec::new(CodecParams::Qr {
                version,
                ecc: QrEcc::M,
                module_px,
                quiet_zone: 4,
            });
            assert!(matches!(r, Err(Error::InvalidInput(_))));
        }
    }

    #[test]
    fn oversize_record_is_codec_error() {
        let c = codec(5, QrEcc::M, 3);
        let r = c.render(&vec![0u8; c.tile_capacity() + 1]);
        assert!(matches!(r, Err(Error::Codec(_))));
        assert!(c.render(&vec![0u8; c.tile_capacity()]).is_ok());
    }

    #[test]
    fn render_is_pure_black_white_with_quiet_zone() {
        let c = codec(3, QrEcc::Q, 4);
        let img = c.render(&[1, 2, 3]).unwrap();
        assert!(img.pixels().all(|p| p.0[0] == 0 || p.0[0] == 255));
        let (w, _) = c.tile_size();
        let qz = 4 * 4;
        for i in 0..w {
            for k in 0..qz {
                assert_eq!(img.get_pixel(i, k).0[0], 255);
                assert_eq!(img.get_pixel(k, i).0[0], 255);
            }
        }
        // Top-left finder pattern corner module is dark.
        assert_eq!(img.get_pixel(qz, qz).0[0], 0);
    }

    #[test]
    fn clean_round_trip_all_levels() {
        let mut rng = Rng(7);
        for version in [1u8, 2, 10, 25] {
            for ecc in [QrEcc::L, QrEcc::M, QrEcc::Q, QrEcc::H] {
                let c = codec(version, ecc, 3);
                let cap = c.tile_capacity();
                for len in [0, 1, cap / 2, cap] {
                    let rec = rng.bytes(len);
                    let img = c.render(&rec).unwrap();
                    let got = c.detect(&img);
                    assert_eq!(got, vec![rec], "v{version} {ecc:?} len {len}");
                }
            }
        }
    }

    #[test]
    fn version_40_full_capacity_all_levels() {
        let mut rng = Rng(9);
        for ecc in [QrEcc::L, QrEcc::M, QrEcc::Q, QrEcc::H] {
            let c = codec(40, ecc, 2);
            let rec = rng.bytes(c.tile_capacity());
            assert_eq!(c.detect(&c.render(&rec).unwrap()), vec![rec], "{ecc:?}");
        }
    }

    #[test]
    fn all_byte_values_round_trip() {
        let c = codec(20, QrEcc::M, 4);
        let rec: Vec<u8> = (0..=255u8).cycle().take(600).collect();
        assert_eq!(c.detect(&c.render(&rec).unwrap()), vec![rec]);
    }

    #[test]
    fn two_tiles_side_by_side() {
        let (frame, expect) = two_tile_frame(1);
        let got = default_codec().detect(&frame);
        assert_eq!(got.len(), 2);
        for e in &expect {
            assert!(got.contains(e));
        }
    }

    #[test]
    fn several_tiles_at_odd_positions() {
        let c = codec(20, QrEcc::M, 4);
        let mut rng = Rng(3);
        let recs: Vec<Vec<u8>> = (0..6).map(|_| rng.bytes(c.tile_capacity())).collect();
        let tiles: Vec<GrayImage> = recs.iter().map(|r| c.render(r).unwrap()).collect();
        let (tw, _) = c.tile_size(); // (97 + 8) * 4 = 420
        let pos = [
            (13, 7),
            (13 + tw + 11, 31),
            (13 + 2 * (tw + 11), 5),
            (17, 7 + tw + 40),
            (17 + tw + 9, 7 + tw + 44),
            (17 + 2 * (tw + 9), 7 + tw + 48),
        ];
        let placed: Vec<(&GrayImage, u32, u32)> =
            tiles.iter().zip(pos).map(|(t, (x, y))| (t, x, y)).collect();
        let frame = compose(1920, 1080, &placed);
        assert_eq!(found_all(&c, &frame, &recs), 6);
    }

    #[test]
    fn empty_frame_finds_nothing() {
        let c = default_codec();
        let blank = GrayImage::from_pixel(640, 480, Luma([255]));
        assert!(c.detect(&blank).is_empty());
        assert!(c.detect(&GrayImage::new(0, 0)).is_empty());
    }

    // ---- degradations at default settings (v40, M, 5 px) ----

    #[test]
    fn degraded_mild_blur_passes() {
        let (frame, expect) = two_tile_frame(11);
        let c = default_codec();
        let n = found_all(&c, &blur(&frame, 1.0), &expect);
        eprintln!("blur sigma 1.0: {n}/2");
        assert_eq!(n, 2, "blur sigma 1.0");
    }

    #[test]
    fn degraded_jpeg_passes() {
        let (frame, expect) = two_tile_frame(12);
        let c = default_codec();
        let n = found_all(&c, &jpeg(&frame, 50), &expect);
        eprintln!("jpeg q50: {n}/2");
        assert_eq!(n, 2, "jpeg q50");
    }

    #[test]
    fn degraded_rescale_and_noise() {
        let (frame, expect) = two_tile_frame(13);
        let c = default_codec();
        let n = found_all(&c, &rescale(&frame, 1280, 720), &expect);
        eprintln!("1080p->720p->1080p: {n}/2");
        assert_eq!(n, 2, "720p round trip");
        let n = found_all(&c, &noise(&frame, 10.0, 5), &expect);
        eprintln!("noise sigma 10: {n}/2");
        assert_eq!(n, 2, "noise sigma 10");
    }

    /// Harsher levels: results are recorded, not asserted.
    #[test]
    #[ignore = "slow sweep; prints results"]
    fn degradation_sweep() {
        let (frame, expect) = two_tile_frame(21);
        let c = default_codec();
        for sigma in [1.25, 1.5, 2.0, 3.0] {
            let n = found_all(&c, &blur(&frame, sigma), &expect);
            eprintln!("blur {sigma}: {n}/2");
        }
        for q in [30u8, 15] {
            let n = found_all(&c, &jpeg(&frame, q), &expect);
            eprintln!("jpeg q{q}: {n}/2");
        }
        for (w, h) in [(960, 540), (854, 480)] {
            let n = found_all(&c, &rescale(&frame, w, h), &expect);
            eprintln!("rescale {w}x{h}: {n}/2");
        }
        for s in [20.0, 30.0, 40.0] {
            let n = found_all(&c, &noise(&frame, s, 9), &expect);
            eprintln!("noise {s}: {n}/2");
        }
    }

    #[test]
    #[ignore = "timing; run with --release -- --ignored --nocapture"]
    fn detect_timing() {
        let (frame, expect) = two_tile_frame(31);
        let c = default_codec();
        let t = std::time::Instant::now();
        let n = 5;
        for _ in 0..n {
            assert_eq!(found_all(&c, &frame, &expect), 2);
        }
        eprintln!(
            "rqrr detect, 2 x v40 in 1080p: {:?} per frame",
            t.elapsed() / n
        );
    }

    /// rqrr vs rxing comparison (SPEC §17 Q2); see docs/notes/qr-decoder-eval.md.
    #[cfg(all(feature = "rxing", feature = "rqrr"))]
    mod rxing_eval {
        use super::*;
        use std::time::{Duration, Instant};

        /// Plain rqrr: only its built-in adaptive binarisation, no extras.
        fn rqrr_plain(frame: &GrayImage) -> Vec<Vec<u8>> {
            let (w, h) = (frame.width() as usize, frame.height() as usize);
            let raw = frame.as_raw();
            let mut p = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| raw[y * w + x]);
            decode_grids!(p).into_iter().map(|(b, _)| b).collect()
        }

        type Decoder = fn(&GrayImage) -> Vec<Vec<u8>>;

        fn run(dec: Decoder, frames: &[(GrayImage, Vec<Vec<u8>>)]) -> (usize, usize, Duration) {
            let (mut ok, mut total) = (0, 0);
            let t = Instant::now();
            for (img, expect) in frames {
                let got = dec(img);
                ok += expect.iter().filter(|e| got.contains(e)).count();
                total += expect.len();
            }
            (ok, total, t.elapsed() / frames.len() as u32)
        }

        /// Raw bytes from rxing must equal the payload for any length.
        #[test]
        #[ignore = "rxing evaluation"]
        fn rxing_raw_bytes_round_trip() {
            let mut rng = Rng(5);
            for (v, ecc) in [(5u8, QrEcc::M), (40, QrEcc::M), (12, QrEcc::H)] {
                let c = codec(v, ecc, 4);
                for len in [0usize, 1, 80, c.tile_capacity()] {
                    let rec = rng.bytes(len);
                    let got = rxing_detect(&c.render(&rec).unwrap());
                    eprintln!("RXLEN v{v} {ecc:?} len {len}: {}", got == vec![rec.clone()]);
                }
            }
        }

        #[test]
        #[ignore = "evaluation; run with --release --features rxing -- --ignored --nocapture"]
        fn rqrr_vs_rxing() {
            let clean: Vec<_> = (100..104).map(two_tile_frame).collect();
            type Degrade = Box<dyn Fn(&GrayImage) -> GrayImage>;
            let degradations: Vec<(&str, Degrade)> = vec![
                ("clean", Box::new(|i| i.clone())),
                ("blur 0.5", Box::new(|i| blur(i, 0.5))),
                ("blur 1.0", Box::new(|i| blur(i, 1.0))),
                ("blur 1.5", Box::new(|i| blur(i, 1.5))),
                ("blur 2.0", Box::new(|i| blur(i, 2.0))),
                ("blur 3.0", Box::new(|i| blur(i, 3.0))),
                ("jpeg q90", Box::new(|i| jpeg(i, 90))),
                ("jpeg q70", Box::new(|i| jpeg(i, 70))),
                ("jpeg q50", Box::new(|i| jpeg(i, 50))),
                ("jpeg q30", Box::new(|i| jpeg(i, 30))),
                ("jpeg q10", Box::new(|i| jpeg(i, 10))),
                ("720p round trip", Box::new(|i| rescale(i, 1280, 720))),
                ("540p round trip", Box::new(|i| rescale(i, 960, 540))),
                ("noise s=10", Box::new(|i| noise(i, 10.0, 77))),
                ("480p round trip", Box::new(|i| rescale(i, 854, 480))),
                ("noise s=30", Box::new(|i| noise(i, 30.0, 78))),
                ("noise s=50", Box::new(|i| noise(i, 50.0, 79))),
                ("blur 1.0 + jpeg q50", Box::new(|i| jpeg(&blur(i, 1.0), 50))),
            ];
            eprintln!("RESULT | degradation | rqrr plain | rqrr tuned (detect) | rxing");
            for (name, f) in &degradations {
                let frames: Vec<_> = clean.iter().map(|(i, e)| (f(i), e.clone())).collect();
                let a = run(rqrr_plain, &frames);
                let b = run(decode_all, &frames);
                let r = run(rxing_detect, &frames);
                eprintln!(
                    "RESULT | {name} | {}/{} {:?} | {}/{} {:?} | {}/{} {:?}",
                    a.0, a.1, a.2, b.0, b.1, b.2, r.0, r.1, r.2
                );
            }
        }
    }
}
