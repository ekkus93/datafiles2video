//! Block-grid frame codec (SPEC §8.3).
//!
//! One grid fills the whole video frame. Layout (§8.3.2): white margin,
//! four QR-style finders, a timing/calibration border, data cells. Payload
//! bytes are Reed-Solomon coded and interleaved (§8.3.4); decoding locates
//! the finders, maps cells bilinearly, calibrates levels from the timing
//! border and reads the cells (§8.3.5). Design choices are in
//! `docs/notes/grid-eval.md`.

use image::imageops::{self, FilterType};
use image::{GrayImage, Luma};
use reed_solomon::{Decoder, Encoder};

use super::FrameCodec;
use crate::params::CodecParams;
use crate::{Error, Result};

/// Cells of white margin on every side (§8.3.2).
const MARGIN: u32 = 2;
/// Side of the finder area (7 x 7 finder plus one separator cell).
const FINDER_AREA: u32 = 8;
/// Codeword length in bytes (GF(2^8)).
const CW_LEN: usize = 255;
/// Finder search radius, in cells, around the expected position.
const SEARCH_CELLS: i32 = 6;
/// Minimum normalized correlation for a finder to count as found.
const MIN_FINDER_SCORE: f32 = 0.35;
/// Minimum brightness gap between the darkest and brightest level.
const MIN_LEVEL_GAP: f32 = 40.0;
/// Finder center, in cells from the grid corner.
const FINDER_CENTER: f32 = MARGIN as f32 + 3.5;

/// What a cell is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cell {
    /// Fixed cell with the given level index.
    Fixed(u8),
    /// Timing cell with the given level index.
    Timing(u8),
    Data,
}

/// Block-grid codec (SPEC §8.3).
#[derive(Debug, Clone)]
pub struct GridCodec {
    block_px: u32,
    levels: u8,
    parity: usize,
    frame: (u32, u32),
    cols: u32,
    rows: u32,
    /// Pixel offset of the grid inside the frame (leftover pixels, split evenly).
    origin: (u32, u32),
    /// Number of data cells in the layout.
    data_cell_count: usize,
    /// Codewords per tile (n).
    codewords: usize,
    /// Data bytes per codeword (k).
    k: usize,
    capacity: usize,
    /// Level index of every non-data cell (data cells hold the white level).
    base: Vec<u8>,
    /// Data cells (cell index) that carry the byte stream, in reading order.
    stream_cells: Vec<u32>,
    /// Timing cells: (cell index, level index).
    timing: Vec<(u32, u8)>,
    /// Zero-mean finder template, 9 x 9 cells of `block_px` pixels.
    template: Vec<f32>,
    template_norm: f32,
}

fn gray_of(level: u8, levels: u8) -> u8 {
    (u32::from(level) * 255 / (u32::from(levels) - 1)) as u8
}

/// Level index to the bits it carries (§8.3.3).
fn level_to_bits(level: u8, levels: u8) -> u8 {
    if levels == 2 {
        1 - level
    } else {
        [0b10, 0b11, 0b01, 0b00][usize::from(level & 3)]
    }
}

/// Bits to the level index that carries them (§8.3.3).
fn bits_to_level(bits: u8, levels: u8) -> u8 {
    if levels == 2 {
        1 - (bits & 1)
    } else {
        [3, 2, 0, 1][usize::from(bits & 3)]
    }
}

/// Is cell (i, j) of a 7 x 7 finder (relative to its corner) black?
fn finder_black(i: u32, j: u32) -> bool {
    let ring = i == 0 || i == 6 || j == 0 || j == 6;
    let center = (2..=4).contains(&i) && (2..=4).contains(&j);
    ring || center
}

impl GridCodec {
    /// Build a codec for frames of `frame` pixels (§8.3.1).
    pub fn new(params: CodecParams, frame: (u32, u32)) -> Result<GridCodec> {
        let CodecParams::Grid {
            block_px,
            levels,
            rs_parity,
        } = params
        else {
            return Err(Error::InvalidInput(
                "GridCodec needs grid codec parameters".into(),
            ));
        };
        if block_px < 2 {
            return Err(Error::InvalidInput(
                "grid block_px must be at least 2".into(),
            ));
        }
        if levels != 2 && levels != 4 {
            return Err(Error::InvalidInput("grid levels must be 2 or 4".into()));
        }
        if rs_parity % 2 != 0 || !(2..=128).contains(&rs_parity) {
            return Err(Error::InvalidInput(
                "grid rs_parity must be even, in 2..=128".into(),
            ));
        }
        let (w, h) = frame;
        let (cols, rows) = (w / block_px, h / block_px);
        let min_cells = 2 * (MARGIN + FINDER_AREA) + 3;
        if cols < min_cells || rows < min_cells {
            return Err(Error::InvalidInput(format!(
                "frame {w}x{h} is too small for a grid with {block_px}px cells"
            )));
        }
        let origin = ((w - cols * block_px) / 2, (h - rows * block_px) / 2);
        let white = levels - 1;

        // Classify every cell.
        let mut kinds = vec![Cell::Data; (cols * rows) as usize];
        let mut set = |c: u32, r: u32, k: Cell| kinds[(r * cols + c) as usize] = k;
        for r in 0..rows {
            for c in 0..cols {
                if c < MARGIN || r < MARGIN || c >= cols - MARGIN || r >= rows - MARGIN {
                    set(c, r, Cell::Fixed(white));
                }
            }
        }
        // Finder areas (8 x 8) in each corner, finder aligned to the outer corner.
        for (right, bottom) in [(false, false), (true, false), (false, true), (true, true)] {
            let x0 = if right {
                cols - MARGIN - FINDER_AREA
            } else {
                MARGIN
            };
            let y0 = if bottom {
                rows - MARGIN - FINDER_AREA
            } else {
                MARGIN
            };
            for dj in 0..FINDER_AREA {
                for di in 0..FINDER_AREA {
                    // Position within the 7x7 finder; None on the separator.
                    let i = if right { di.checked_sub(1) } else { Some(di) };
                    let j = if bottom { dj.checked_sub(1) } else { Some(dj) };
                    let black = match (i, j) {
                        (Some(i), Some(j)) if i < 7 && j < 7 => finder_black(i, j),
                        _ => false,
                    };
                    set(x0 + di, y0 + dj, Cell::Fixed(if black { 0 } else { white }));
                }
            }
        }
        // Timing lines between the finder areas.
        let t_lo = MARGIN + FINDER_AREA;
        for (idx, c) in (t_lo..cols - t_lo).enumerate() {
            let lv = (idx % usize::from(levels)) as u8;
            set(c, MARGIN, Cell::Timing(lv));
            set(c, rows - MARGIN - 1, Cell::Timing(lv));
        }
        for (idx, r) in (t_lo..rows - t_lo).enumerate() {
            let lv = (idx % usize::from(levels)) as u8;
            set(MARGIN, r, Cell::Timing(lv));
            set(cols - MARGIN - 1, r, Cell::Timing(lv));
        }

        let mut base = vec![white; kinds.len()];
        let mut timing = Vec::new();
        let mut data = Vec::new();
        for (i, k) in kinds.iter().enumerate() {
            match *k {
                Cell::Fixed(l) => base[i] = l,
                Cell::Timing(l) => {
                    base[i] = l;
                    timing.push((i as u32, l));
                }
                Cell::Data => data.push(i as u32),
            }
        }

        let bpc = if levels == 2 { 1 } else { 2 };
        let codewords = data.len() * bpc / 8 / CW_LEN;
        let k = CW_LEN - usize::from(rs_parity);
        if codewords == 0 {
            return Err(Error::InvalidInput(format!(
                "frame {w}x{h} is too small to hold one codeword"
            )));
        }
        // The 2-byte length prefix limits a record to 65535 bytes.
        let capacity = (codewords * k - 2).min(usize::from(u16::MAX));
        let data_cell_count = data.len();
        data.truncate(codewords * CW_LEN * 8 / bpc);

        // Finder template: 9 x 9 cells, finder in the middle, white around it.
        let b = block_px as usize;
        let side = 9 * b;
        let mut template = vec![0f32; side * side];
        for y in 0..side {
            for x in 0..side {
                let (ci, cj) = (x / b, y / b);
                let black = (1..=7).contains(&ci)
                    && (1..=7).contains(&cj)
                    && finder_black((ci - 1) as u32, (cj - 1) as u32);
                template[y * side + x] = if black { 0.0 } else { 255.0 };
            }
        }
        let mean = template.iter().sum::<f32>() / template.len() as f32;
        for t in &mut template {
            *t -= mean;
        }
        let template_norm = template.iter().map(|t| t * t).sum::<f32>().sqrt();

        Ok(GridCodec {
            block_px,
            levels,
            parity: usize::from(rs_parity),
            frame,
            cols,
            rows,
            origin,
            data_cell_count,
            codewords,
            k,
            capacity,
            base,
            stream_cells: data,
            timing,
            template,
            template_norm,
        })
    }

    /// Cells per row and number of rows (§8.3.2).
    pub fn grid_size(&self) -> (u32, u32) {
        (self.cols, self.rows)
    }

    /// Number of data cells in the layout (§8.3.2).
    pub fn data_cells(&self) -> usize {
        self.data_cell_count
    }

    /// Reed-Solomon codewords per tile (n in §8.3.4).
    pub fn codewords(&self) -> usize {
        self.codewords
    }

    /// Bits carried by one cell: 1 or 2.
    pub fn bits_per_cell(&self) -> u32 {
        if self.levels == 2 { 1 } else { 2 }
    }

    /// Bytes each codeword can repair at most (parity / 2).
    pub fn correctable_bytes_per_codeword(&self) -> usize {
        self.parity / 2
    }

    // ---- decoding -------------------------------------------------------

    /// Normalized correlation of the finder template with the image patch
    /// whose top-left pixel is (x0, y0). Out-of-image pixels repeat the edge.
    fn finder_score(&self, img: &GrayImage, x0: i32, y0: i32) -> f32 {
        let side = 9 * self.block_px as usize;
        let (w, h) = (img.width() as i32, img.height() as i32);
        let raw = img.as_raw();
        let (mut sp, mut spp, mut spt) = (0f32, 0f32, 0f32);
        let inside = x0 >= 0 && y0 >= 0 && x0 + side as i32 <= w && y0 + side as i32 <= h;
        for y in 0..side {
            let yy = (y0 + y as i32).clamp(0, h - 1) as usize;
            let row = &raw[yy * w as usize..(yy + 1) * w as usize];
            let trow = &self.template[y * side..(y + 1) * side];
            if inside {
                let px = &row[x0 as usize..x0 as usize + side];
                for (p, t) in px.iter().zip(trow) {
                    let p = f32::from(*p);
                    sp += p;
                    spp += p * p;
                    spt += p * t;
                }
            } else {
                for (x, t) in trow.iter().enumerate() {
                    let xx = (x0 + x as i32).clamp(0, w - 1) as usize;
                    let p = f32::from(row[xx]);
                    sp += p;
                    spp += p * p;
                    spt += p * t;
                }
            }
        }
        let n = (side * side) as f32;
        let var = spp - sp * sp / n;
        if var <= 1.0 {
            return 0.0;
        }
        spt / (self.template_norm * var.sqrt())
    }

    /// Find a finder center near the expected pixel position (continuous
    /// coordinates, pixel i covers [i, i+1)). Returns (x, y, score).
    fn locate_finder(&self, img: &GrayImage, ex: f32, ey: f32) -> (f32, f32, f32) {
        let half = 4.5 * self.block_px as f32;
        let bx = (ex - half).round() as i32;
        let by = (ey - half).round() as i32;
        let reach = SEARCH_CELLS * self.block_px as i32;
        // Coarse search on a 2 px lattice, then a 3 x 3 refinement.
        let (mut best, mut bdx, mut bdy) = (f32::MIN, 0, 0);
        for dy in (-reach..=reach).step_by(2) {
            for dx in (-reach..=reach).step_by(2) {
                let s = self.finder_score(img, bx + dx, by + dy);
                if s > best {
                    (best, bdx, bdy) = (s, dx, dy);
                }
            }
        }
        let (cx, cy) = (bdx, bdy);
        for dy in -1..=1 {
            for dx in -1..=1 {
                let s = self.finder_score(img, bx + cx + dx, by + cy + dy);
                if s > best {
                    (best, bdx, bdy) = (s, cx + dx, cy + dy);
                }
            }
        }
        let (px, py) = (bx + bdx, by + bdy);
        let parab = |m: f32, c: f32, p: f32| {
            let d = m - 2.0 * c + p;
            if d < -1e-6 {
                (0.5 * (m - p) / d).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        };
        let sx = parab(
            self.finder_score(img, px - 1, py),
            best,
            self.finder_score(img, px + 1, py),
        );
        let sy = parab(
            self.finder_score(img, px, py - 1),
            best,
            self.finder_score(img, px, py + 1),
        );
        (px as f32 + half + sx, py as f32 + half + sy, best)
    }

    /// Decode one frame already at the layout size. `None` when no valid
    /// payload could be read.
    fn decode_exact(&self, img: &GrayImage) -> Option<Vec<u8>> {
        let (cols, rows) = (self.cols as f32, self.rows as f32);
        let b = self.block_px as f32;
        let (ox, oy) = (self.origin.0 as f32, self.origin.1 as f32);
        let fc = FINDER_CENTER;
        let corner = |cx: f32, cy: f32| (ox + cx * b, oy + cy * b);
        let expect = [
            corner(fc, fc),
            corner(cols - fc, fc),
            corner(fc, rows - fc),
            corner(cols - fc, rows - fc),
        ];
        let mut found = [(0f32, 0f32); 4];
        for (f, (ex, ey)) in found.iter_mut().zip(expect) {
            let (x, y, s) = self.locate_finder(img, ex, ey);
            if s < MIN_FINDER_SCORE {
                return None;
            }
            *f = (x, y);
        }
        let [tl, tr, bl, br] = found;
        let (span_x, span_y) = (cols - 2.0 * fc, rows - 2.0 * fc);
        let map = |cx: f32, cy: f32| {
            let u = (cx - fc) / span_x;
            let v = (cy - fc) / span_y;
            let top = (tl.0 + u * (tr.0 - tl.0), tl.1 + u * (tr.1 - tl.1));
            let bot = (bl.0 + u * (br.0 - bl.0), bl.1 + u * (br.1 - bl.1));
            (top.0 + v * (bot.0 - top.0), top.1 + v * (bot.1 - top.1))
        };

        // Sampling pattern inside the middle half of a cell.
        let n = (self.block_px / 2).clamp(1, 4) as usize;
        let offs: Vec<f32> = (0..n)
            .map(|i| ((i as f32 + 0.5) / n as f32 - 0.5) * b * 0.5)
            .collect();
        let (w, h) = (img.width() as usize, img.height() as usize);
        let raw = img.as_raw();
        let sample = |idx: u32| -> f32 {
            let (c, r) = (idx % self.cols, idx / self.cols);
            let (px, py) = map(c as f32 + 0.5, r as f32 + 0.5);
            let mut acc = 0.0;
            for dy in &offs {
                for dx in &offs {
                    acc += bilinear(raw, w, h, px + dx, py + dy);
                }
            }
            acc / (n * n) as f32
        };

        // Calibrate levels from the timing border.
        let lv = usize::from(self.levels);
        let mut sum = vec![0f32; lv];
        let mut cnt = vec![0f32; lv];
        for &(idx, l) in &self.timing {
            sum[usize::from(l)] += sample(idx);
            cnt[usize::from(l)] += 1.0;
        }
        let mut means = Vec::with_capacity(lv);
        for (s, c) in sum.iter().zip(&cnt) {
            if *c < 1.0 {
                return None;
            }
            means.push(s / c);
        }
        if means[lv - 1] - means[0] < MIN_LEVEL_GAP || means.windows(2).any(|m| m[1] <= m[0]) {
            return None;
        }
        let thresholds: Vec<f32> = means.windows(2).map(|m| 0.5 * (m[0] + m[1])).collect();

        // Read the stream.
        let bpc = self.bits_per_cell() as usize;
        let mut stream = vec![0u8; self.codewords * CW_LEN];
        for (t, &idx) in self.stream_cells.iter().enumerate() {
            let v = sample(idx);
            let level = thresholds.iter().filter(|th| v > **th).count() as u8;
            let bits = level_to_bits(level, self.levels);
            let bit_pos = t * bpc;
            let shift = 8 - bpc - bit_pos % 8;
            stream[bit_pos / 8] |= bits << shift;
        }

        self.finish(&stream)
    }

    /// De-interleave, correct and unwrap a byte stream (§8.3.4).
    fn finish(&self, stream: &[u8]) -> Option<Vec<u8>> {
        let n = self.codewords;
        let dec = Decoder::new(self.parity);
        let mut payload = Vec::with_capacity(n * self.k);
        let mut cw = [0u8; CW_LEN];
        for i in 0..n {
            for (j, byte) in cw.iter_mut().enumerate() {
                *byte = stream[j * n + i];
            }
            let fixed = dec.correct(&cw, None).ok()?;
            payload.extend_from_slice(fixed.data());
        }
        let len = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
        if len > self.capacity {
            return None;
        }
        Some(payload[2..2 + len].to_vec())
    }
}

/// Bilinear interpolation at continuous coordinates (pixel i covers [i, i+1)).
fn bilinear(raw: &[u8], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let x = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let p = |xx: usize, yy: usize| f32::from(raw[yy * w + xx]);
    let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
    let bot = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
    top * (1.0 - fy) + bot * fy
}

impl FrameCodec for GridCodec {
    fn params(&self) -> CodecParams {
        CodecParams::Grid {
            block_px: self.block_px,
            levels: self.levels,
            rs_parity: self.parity as u8,
        }
    }

    fn tile_capacity(&self) -> usize {
        self.capacity
    }

    fn tile_size(&self) -> (u32, u32) {
        self.frame
    }

    fn render(&self, record: &[u8]) -> Result<GrayImage> {
        if record.len() > self.capacity {
            return Err(Error::Codec(format!(
                "frame record of {} bytes exceeds grid capacity of {}",
                record.len(),
                self.capacity
            )));
        }
        let n = self.codewords;
        let mut payload = vec![0u8; n * self.k];
        payload[..2].copy_from_slice(&(record.len() as u16).to_le_bytes());
        payload[2..2 + record.len()].copy_from_slice(record);

        let enc = Encoder::new(self.parity);
        let mut stream = vec![0u8; n * CW_LEN];
        for (i, chunk) in payload.chunks(self.k).enumerate() {
            let cw = enc.encode(chunk);
            for (j, byte) in cw.iter().enumerate() {
                stream[j * n + i] = *byte;
            }
        }

        let mut levels = self.base.clone();
        let bpc = self.bits_per_cell() as usize;
        let mask = (1u8 << bpc) - 1;
        for (t, &idx) in self.stream_cells.iter().enumerate() {
            let bit_pos = t * bpc;
            let shift = 8 - bpc - bit_pos % 8;
            let bits = (stream[bit_pos / 8] >> shift) & mask;
            levels[idx as usize] = bits_to_level(bits, self.levels);
        }

        let (w, h) = self.frame;
        let b = self.block_px;
        let mut img = GrayImage::from_pixel(w, h, Luma([255]));
        let raw: &mut [u8] = &mut img;
        let (ox, oy) = self.origin;
        let mut row_px = vec![255u8; w as usize];
        for r in 0..self.rows {
            for c in 0..self.cols {
                let g = gray_of(levels[(r * self.cols + c) as usize], self.levels);
                let x = (ox + c * b) as usize;
                row_px[x..x + b as usize].fill(g);
            }
            for dy in 0..b {
                let y = (oy + r * b + dy) as usize;
                raw[y * w as usize..(y + 1) * w as usize].copy_from_slice(&row_px);
            }
        }
        Ok(img)
    }

    fn detect(&self, frame: &GrayImage) -> Vec<Vec<u8>> {
        if frame.width() == 0 || frame.height() == 0 {
            return Vec::new();
        }
        let result = if frame.dimensions() == self.frame {
            self.decode_exact(frame)
        } else {
            let scaled = imageops::resize(frame, self.frame.0, self.frame.1, FilterType::Triangle);
            self.decode_exact(&scaled)
        };
        result.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            (0..n).map(|_| (self.next() >> 24) as u8).collect()
        }
        fn unit(&mut self) -> f64 {
            ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let (u1, u2) = (self.unit(), self.unit());
            (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
        }
    }

    fn codec(frame: (u32, u32), block_px: u32, levels: u8, rs_parity: u8) -> GridCodec {
        GridCodec::new(
            CodecParams::Grid {
                block_px,
                levels,
                rs_parity,
            },
            frame,
        )
        .unwrap()
    }

    const HD: (u32, u32) = (1920, 1080);

    fn default_codec(levels: u8) -> GridCodec {
        codec(HD, 4, levels, 32)
    }

    fn blur(img: &GrayImage, sigma: f32) -> GrayImage {
        imageops::blur(img, sigma)
    }

    fn jpeg(img: &GrayImage, quality: u8) -> GrayImage {
        let mut buf = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
        img.write_with_encoder(enc).unwrap();
        image::load_from_memory_with_format(&buf, image::ImageFormat::Jpeg)
            .unwrap()
            .to_luma8()
    }

    /// Downscale to (w, h), then upscale back.
    fn rescale(img: &GrayImage, w: u32, h: u32) -> GrayImage {
        let down = imageops::resize(img, w, h, FilterType::Triangle);
        imageops::resize(&down, img.width(), img.height(), FilterType::Triangle)
    }

    fn noise(img: &GrayImage, sigma: f64, seed: u64) -> GrayImage {
        let mut rng = Rng(seed | 1);
        let mut out = img.clone();
        for p in out.pixels_mut() {
            let v = f64::from(p.0[0]) + sigma * rng.gauss();
            p.0[0] = v.round().clamp(0.0, 255.0) as u8;
        }
        out
    }

    /// Translate by (dx, dy) pixels, filling with white.
    fn shift(img: &GrayImage, dx: i64, dy: i64) -> GrayImage {
        let mut out = GrayImage::from_pixel(img.width(), img.height(), Luma([255]));
        imageops::replace(&mut out, img, dx, dy);
        out
    }

    /// Scale by `f` around the center and crop back to the original size.
    fn zoom(img: &GrayImage, f: f32) -> GrayImage {
        let (w, h) = img.dimensions();
        let (nw, nh) = ((w as f32 * f).round() as u32, (h as f32 * f).round() as u32);
        let big = imageops::resize(img, nw, nh, FilterType::Triangle);
        imageops::crop_imm(&big, (nw - w) / 2, (nh - h) / 2, w, h).to_image()
    }

    /// Uneven brightness: gain falls linearly from 1.0 (left) to `low` (right).
    fn ramp(img: &GrayImage, low: f32) -> GrayImage {
        let mut out = img.clone();
        let w = img.width() as f32;
        for (x, _, p) in out.enumerate_pixels_mut() {
            let g = 1.0 - (1.0 - low) * x as f32 / w;
            p.0[0] = (f32::from(p.0[0]) * g).round() as u8;
        }
        out
    }

    fn roundtrip_ok(c: &GridCodec, rec: &[u8], degrade: &dyn Fn(&GrayImage) -> GrayImage) -> bool {
        let img = degrade(&c.render(rec).unwrap());
        c.detect(&img) == vec![rec.to_vec()]
    }

    #[test]
    fn capacity_1080p_defaults() {
        let c = default_codec(2);
        assert_eq!(c.grid_size(), (480, 270));
        assert_eq!(c.codewords(), 61);
        assert_eq!(c.tile_capacity(), 61 * 223 - 2);
        assert!((12_500..=14_000).contains(&c.tile_capacity()));
        assert_eq!(c.data_cells(), 124_940);
        assert_eq!(c.tile_size(), HD);
        assert_eq!(c.params(), CodecParams::default_grid());
        let c4 = default_codec(4);
        assert_eq!(c4.codewords(), 122);
        assert_eq!(c4.tile_capacity(), 122 * 223 - 2);
        assert!(c4.tile_capacity() > 2 * c.tile_capacity() - 1000);
    }

    #[test]
    fn capacity_other_settings() {
        // Smaller parity and cells give more or less data in the expected order.
        let a = codec(HD, 4, 2, 32).tile_capacity();
        assert!(codec(HD, 4, 2, 16).tile_capacity() > a);
        assert!(codec(HD, 4, 2, 64).tile_capacity() < a);
        assert!(codec(HD, 6, 2, 32).tile_capacity() < a);
        assert!(codec(HD, 3, 2, 32).tile_capacity() > a);
        // 720p with 4 px cells: 320 x 180 cells.
        let c = codec((1280, 720), 4, 2, 32);
        assert_eq!(c.grid_size(), (320, 180));
        assert!(c.tile_capacity() > 5_000 && c.tile_capacity() < 7_000);
        // Leftover pixels form a margin.
        let c = codec((1922, 1082), 4, 2, 32);
        assert_eq!(c.grid_size(), (480, 270));
    }

    #[test]
    fn rejects_bad_settings() {
        let p = |block_px, levels, rs_parity| CodecParams::Grid {
            block_px,
            levels,
            rs_parity,
        };
        for bad in [
            p(1, 2, 32),
            p(0, 2, 32),
            p(4, 3, 32),
            p(4, 1, 32),
            p(4, 2, 31),
            p(4, 2, 0),
            p(4, 2, 130),
        ] {
            assert!(
                matches!(GridCodec::new(bad.clone(), HD), Err(Error::InvalidInput(_))),
                "{bad:?}"
            );
        }
        assert!(GridCodec::new(CodecParams::default_qr(), HD).is_err());
        assert!(GridCodec::new(CodecParams::default_grid(), (100, 100)).is_err());
        assert!(GridCodec::new(CodecParams::default_grid(), (0, 0)).is_err());
        // Big enough for the finders, but not for one codeword.
        assert!(GridCodec::new(CodecParams::default_grid(), (200, 120)).is_err());
        assert!(GridCodec::new(p(2, 2, 128), HD).is_ok());
    }

    #[test]
    fn render_is_pure_levels_and_exact_size() {
        for levels in [2u8, 4] {
            let c = codec((640, 360), 4, levels, 32);
            let img = c.render(b"hello").unwrap();
            assert_eq!(img.dimensions(), (640, 360));
            let allowed: Vec<u8> = (0..levels).map(|l| gray_of(l, levels)).collect();
            assert!(img.pixels().all(|p| allowed.contains(&p.0[0])));
        }
        let c = codec((642, 363), 4, 2, 32);
        assert_eq!(c.render(&[]).unwrap().dimensions(), (642, 363));
    }

    #[test]
    fn render_rejects_oversize_record() {
        let c = codec((640, 360), 4, 2, 32);
        let big = vec![0u8; c.tile_capacity() + 1];
        assert!(matches!(c.render(&big), Err(Error::Codec(_))));
        assert!(c.render(&big[..c.tile_capacity()]).is_ok());
    }

    #[test]
    fn clean_roundtrip_small_frame() {
        let mut rng = Rng(7);
        for levels in [2u8, 4] {
            for parity in [2u8, 16, 32, 64, 128] {
                for block in [2u32, 3, 4, 5] {
                    let c = codec((640, 360), block, levels, parity);
                    for len in [0, 1, 100, c.tile_capacity()] {
                        let rec = rng.bytes(len);
                        assert!(
                            roundtrip_ok(&c, &rec, &|i| i.clone()),
                            "levels {levels} parity {parity} block {block} len {len}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn clean_roundtrip_1080p() {
        let mut rng = Rng(11);
        for levels in [2u8, 4] {
            let c = default_codec(levels);
            for len in [0, 5, c.tile_capacity()] {
                let rec = rng.bytes(len);
                assert!(roundtrip_ok(&c, &rec, &|i| i.clone()), "{levels} {len}");
            }
        }
        // Non-divisible frame size.
        let c = codec((1922, 1081), 4, 2, 32);
        let rec = rng.bytes(c.tile_capacity());
        assert!(roundtrip_ok(&c, &rec, &|i| i.clone()));
    }

    /// Flip `count` cells spread over the data area by inverting their pixels.
    fn flip_cells(c: &GridCodec, img: &GrayImage, count: usize, seed: u64) -> GrayImage {
        let mut out = img.clone();
        let mut rng = Rng(seed);
        let b = c.block_px;
        for _ in 0..count {
            let idx = c.stream_cells[(rng.next() % c.stream_cells.len() as u64) as usize];
            let (col, row) = (idx % c.cols, idx / c.cols);
            for dy in 0..b {
                for dx in 0..b {
                    let p = out.get_pixel_mut(c.origin.0 + col * b + dx, c.origin.1 + row * b + dy);
                    p.0[0] = 255 - p.0[0];
                }
            }
        }
        out
    }

    #[test]
    fn reed_solomon_corrects_within_budget() {
        let c = codec((640, 360), 4, 2, 32);
        let mut rng = Rng(3);
        let rec = rng.bytes(c.tile_capacity());
        let img = c.render(&rec).unwrap();
        // Each flipped cell damages one byte; spread over n interleaved
        // codewords this stays well within 16 bytes per codeword.
        let n = c.codewords();
        let ok = flip_cells(&c, &img, 8 * n, 1);
        assert_eq!(c.detect(&ok), vec![rec.clone()]);
        // Far beyond the budget: nothing, and no panic.
        let bad = flip_cells(&c, &img, 400 * n, 2);
        assert!(c.detect(&bad).is_empty());
    }

    #[test]
    fn reed_solomon_corrects_burst() {
        // A damaged patch touches many codewords a little (interleaving).
        let c = codec((640, 360), 4, 2, 32);
        let mut rng = Rng(5);
        let rec = rng.bytes(c.tile_capacity());
        let mut img = c.render(&rec).unwrap();
        for y in 150..170 {
            for x in 200..400 {
                img.put_pixel(x, y, Luma([128]));
            }
        }
        assert_eq!(c.detect(&img), vec![rec]);
    }

    #[test]
    fn detect_never_panics_on_junk() {
        let c = default_codec(2);
        let mut rng = Rng(99);
        let mut frames = vec![
            GrayImage::new(0, 0),
            GrayImage::new(1, 1),
            GrayImage::new(7, 300),
            GrayImage::from_pixel(1920, 1080, Luma([0])),
            GrayImage::from_pixel(1920, 1080, Luma([255])),
            GrayImage::from_pixel(1280, 720, Luma([128])),
            GrayImage::from_pixel(3000, 40, Luma([77])),
        ];
        let mut noise_img = GrayImage::new(1920, 1080);
        noise_img
            .pixels_mut()
            .for_each(|p| p.0[0] = rng.next() as u8);
        frames.push(noise_img);
        let mut small_noise = GrayImage::new(333, 211);
        small_noise
            .pixels_mut()
            .for_each(|p| p.0[0] = rng.next() as u8);
        frames.push(small_noise);
        for f in &frames {
            assert!(c.detect(f).is_empty());
        }
    }

    #[test]
    fn detect_rescales_other_sizes() {
        let c = codec((1280, 720), 4, 2, 32);
        let mut rng = Rng(21);
        let rec = rng.bytes(c.tile_capacity());
        let img = c.render(&rec).unwrap();
        for (w, h) in [(1920, 1080), (960, 540)] {
            let other = imageops::resize(&img, w, h, FilterType::Triangle);
            assert_eq!(c.detect(&other), vec![rec.clone()], "{w}x{h}");
        }
    }

    // ---- degradations at defaults, 1080p -----------------------------------

    type Degrade = Box<dyn Fn(&GrayImage) -> GrayImage>;

    fn degradations() -> Vec<(&'static str, Degrade)> {
        vec![
            ("blur 0.6", Box::new(|i| blur(i, 0.6))),
            ("blur 0.8", Box::new(|i| blur(i, 0.8))),
            ("blur 1.0", Box::new(|i| blur(i, 1.0))),
            ("blur 1.2", Box::new(|i| blur(i, 1.2))),
            ("blur 1.5", Box::new(|i| blur(i, 1.5))),
            ("blur 2.0", Box::new(|i| blur(i, 2.0))),
            ("jpeg 90", Box::new(|i| jpeg(i, 90))),
            ("jpeg 75", Box::new(|i| jpeg(i, 75))),
            ("jpeg 60", Box::new(|i| jpeg(i, 60))),
            ("jpeg 40", Box::new(|i| jpeg(i, 40))),
            ("jpeg 25", Box::new(|i| jpeg(i, 25))),
            ("jpeg 15", Box::new(|i| jpeg(i, 15))),
            ("720p round trip", Box::new(|i| rescale(i, 1280, 720))),
            ("540p round trip", Box::new(|i| rescale(i, 960, 540))),
            ("360p round trip", Box::new(|i| rescale(i, 640, 360))),
            ("noise 5", Box::new(|i| noise(i, 5.0, 1))),
            ("noise 10", Box::new(|i| noise(i, 10.0, 2))),
            ("noise 20", Box::new(|i| noise(i, 20.0, 3))),
            ("noise 30", Box::new(|i| noise(i, 30.0, 4))),
            ("shift 3,2", Box::new(|i| shift(i, 3, 2))),
            ("shift -7,5", Box::new(|i| shift(i, -7, 5))),
            ("zoom 1.01", Box::new(|i| zoom(i, 1.01))),
            ("zoom 1.02", Box::new(|i| zoom(i, 1.02))),
            ("gain ramp 0.6-1.0", Box::new(|i| ramp(i, 0.6))),
            ("gain ramp 0.7-1.0", Box::new(|i| ramp(i, 0.7))),
            (
                "720p + jpeg 60",
                Box::new(|i| jpeg(&rescale(i, 1280, 720), 60)),
            ),
            (
                "blur 0.8 + jpeg 50 + noise 5",
                Box::new(|i| noise(&jpeg(&blur(i, 0.8), 50), 5.0, 9)),
            ),
        ]
    }

    fn pass_count(c: &GridCodec, d: &Degrade, trials: u64) -> u64 {
        let mut ok = 0;
        for seed in 0..trials {
            let rec = Rng(1000 + seed).bytes(c.tile_capacity());
            ok += u64::from(roundtrip_ok(c, &rec, d.as_ref()));
        }
        ok
    }

    fn assert_passes(levels: u8, names: &[&str]) {
        let c = default_codec(levels);
        let all = degradations();
        for name in names {
            let (_, d) = all.iter().find(|(n, _)| n == name).expect(name);
            assert_eq!(pass_count(&c, d, 1), 1, "{levels} levels, {name}");
        }
    }

    #[test]
    fn degraded_two_levels() {
        assert_passes(
            2,
            &[
                "blur 0.8",
                "blur 1.0",
                "jpeg 75",
                "jpeg 40",
                "720p round trip",
                "noise 10",
                "shift 3,2",
                "zoom 1.01",
            ],
        );
    }

    #[test]
    fn degraded_four_levels_mild() {
        assert_passes(4, &["blur 0.6", "jpeg 90", "noise 5", "shift 3,2"]);
    }

    /// Full sweep: prints a pass-rate table (cargo test -- --ignored --nocapture).
    #[test]
    #[ignore = "slow sweep"]
    fn sweep_degradations() {
        let trials = 3;
        let (c2, c4) = (default_codec(2), default_codec(4));
        println!("{:<32} {:>8} {:>8}", "degradation", "2 levels", "4 levels");
        for (name, d) in degradations() {
            let a = pass_count(&c2, &d, trials);
            let b = pass_count(&c4, &d, trials);
            println!("{name:<32} {a:>5}/{trials} {b:>5}/{trials}");
        }
    }

    /// Finer sweep around the failure edge, used to compare decoder variants.
    #[test]
    #[ignore = "slow sweep"]
    fn sweep_edge() {
        let trials = 3;
        let (c2, c4) = (default_codec(2), default_codec(4));
        let cases: Vec<(String, Degrade)> = vec![
            ("blur 1.6".into(), Box::new(|i| blur(i, 1.6))),
            ("blur 1.8".into(), Box::new(|i| blur(i, 1.8))),
            ("blur 1.3".into(), Box::new(|i| blur(i, 1.3))),
            ("blur 1.4".into(), Box::new(|i| blur(i, 1.4))),
            ("noise 45".into(), Box::new(|i| noise(i, 45.0, 5))),
            ("noise 60".into(), Box::new(|i| noise(i, 60.0, 6))),
            ("480p round trip".into(), Box::new(|i| rescale(i, 854, 480))),
            ("jpeg 5".into(), Box::new(|i| jpeg(i, 5))),
            (
                "540p + jpeg 40".into(),
                Box::new(|i| jpeg(&rescale(i, 960, 540), 40)),
            ),
            (
                "blur 1.2 + noise 15".into(),
                Box::new(|i| noise(&blur(i, 1.2), 15.0, 7)),
            ),
        ];
        for (name, d) in cases {
            let a = pass_count(&c2, &d, trials);
            let b = pass_count(&c4, &d, trials);
            println!("{name:<32} {a:>5}/{trials} {b:>5}/{trials}");
        }
    }

    /// Release-build timing: cargo test --release -- --ignored --nocapture
    #[test]
    #[ignore = "timing"]
    fn timing() {
        use std::time::Instant;
        for levels in [2u8, 4] {
            let c = default_codec(levels);
            let rec = Rng(1).bytes(c.tile_capacity());
            let t = Instant::now();
            let img = c.render(&rec).unwrap();
            let render = t.elapsed();
            let t = Instant::now();
            let n = 10;
            for _ in 0..n {
                assert_eq!(c.detect(&img).len(), 1);
            }
            println!(
                "levels {levels}: render {render:?}, detect {:?} (clean, avg of {n})",
                t.elapsed() / n
            );
            let junk = GrayImage::from_pixel(1920, 1080, Luma([128]));
            let t = Instant::now();
            c.detect(&junk);
            println!("levels {levels}: detect on blank {:?}", t.elapsed());
        }
    }
}
