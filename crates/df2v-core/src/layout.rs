//! Arrange tiles in a video frame (SPEC §9.1).
//!
//! A tile is one rendered picture (a QR code including its own quiet zone).
//! A frame holds a `columns × rows` grid of equally sized tiles on a white
//! background. Space left over after placing the grid is split evenly into a
//! centered white margin.

use image::{GrayImage, Luma};

use crate::error::{Error, Result};
use crate::params::LayoutParams;

const WHITE: u8 = 255;

/// Placement of tiles inside a video frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    width: u32,
    height: u32,
    tile: (u32, u32),
    tiles: (u32, u32),
    origin: (u32, u32),
}

impl Layout {
    /// Build a layout for `params` with tiles of `tile` = (width, height)
    /// pixels. Fails with `Error::InvalidInput` if the grid doesn't fit or
    /// any dimension is zero.
    pub fn new(params: &LayoutParams, tile: (u32, u32)) -> Result<Self> {
        let (tw, th) = tile;
        let (cols, rows) = params.tiles;
        if params.width == 0 || params.height == 0 {
            return Err(Error::InvalidInput("frame size must be non-zero".into()));
        }
        if tw == 0 || th == 0 {
            return Err(Error::InvalidInput("tile size must be non-zero".into()));
        }
        if cols == 0 || rows == 0 {
            return Err(Error::InvalidInput(
                "tile grid must have at least one column and one row".into(),
            ));
        }
        let grid_w = u64::from(cols) * u64::from(tw);
        let grid_h = u64::from(rows) * u64::from(th);
        if grid_w > u64::from(params.width) || grid_h > u64::from(params.height) {
            return Err(Error::InvalidInput(format!(
                "{cols}x{rows} tiles of {tw}x{th} px ({grid_w}x{grid_h} px) do not fit in a {}x{} frame",
                params.width, params.height
            )));
        }
        let origin = (
            (params.width - grid_w as u32) / 2,
            (params.height - grid_h as u32) / 2,
        );
        Ok(Layout {
            width: params.width,
            height: params.height,
            tile,
            tiles: (cols, rows),
            origin,
        })
    }

    /// Frame size in pixels.
    pub fn frame_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Tile size in pixels.
    pub fn tile_size(&self) -> (u32, u32) {
        self.tile
    }

    /// Number of tiles per frame (columns × rows).
    pub fn slots(&self) -> usize {
        self.tiles.0 as usize * self.tiles.1 as usize
    }

    /// Top-left corner of the tile grid (the margin on the left and top).
    pub fn origin(&self) -> (u32, u32) {
        self.origin
    }

    /// Top-left pixel position of slot `index` (row-major), or `None` if out
    /// of range.
    pub fn tile_position(&self, index: usize) -> Option<(u32, u32)> {
        if index >= self.slots() {
            return None;
        }
        let cols = self.tiles.0 as usize;
        let (c, r) = ((index % cols) as u32, (index / cols) as u32);
        Some((
            self.origin.0 + c * self.tile.0,
            self.origin.1 + r * self.tile.1,
        ))
    }

    /// Positions of all slots in row-major order.
    pub fn positions(&self) -> Vec<(u32, u32)> {
        (0..self.slots())
            .filter_map(|i| self.tile_position(i))
            .collect()
    }

    /// Compose a white frame with `tiles` placed in row-major order. Fewer
    /// tiles than slots leaves the rest white; more tiles, or a tile of the
    /// wrong size, is an error.
    pub fn compose(&self, tiles: &[GrayImage]) -> Result<GrayImage> {
        if tiles.len() > self.slots() {
            return Err(Error::InvalidInput(format!(
                "{} tiles given but the layout has only {} slots",
                tiles.len(),
                self.slots()
            )));
        }
        let mut frame = GrayImage::from_pixel(self.width, self.height, Luma([WHITE]));
        let tile_w = self.tile.0 as usize;
        let frame_w = self.width as usize;
        for (i, tile) in tiles.iter().enumerate() {
            if tile.dimensions() != self.tile {
                return Err(Error::InvalidInput(format!(
                    "tile {i} is {}x{} px, expected {}x{}",
                    tile.width(),
                    tile.height(),
                    self.tile.0,
                    self.tile.1
                )));
            }
            let (x0, y0) = self.tile_position(i).expect("index checked above");
            let src = tile.as_raw();
            let dst: &mut [u8] = &mut frame;
            for row in 0..self.tile.1 as usize {
                let d = (y0 as usize + row) * frame_w + x0 as usize;
                dst[d..d + tile_w].copy_from_slice(&src[row * tile_w..(row + 1) * tile_w]);
            }
        }
        Ok(frame)
    }
}

/// Largest `(columns, rows)` grid of `tile`-sized tiles that fits in a
/// `width × height` frame. Returns `(0, 0)` if not even one tile fits or a
/// dimension is zero.
pub fn max_tiles(width: u32, height: u32, tile: (u32, u32)) -> (u32, u32) {
    if tile.0 == 0 || tile.1 == 0 {
        return (0, 0);
    }
    let (c, r) = (width / tile.0, height / tile.1);
    if c == 0 || r == 0 { (0, 0) } else { (c, r) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(w: u32, h: u32, tiles: (u32, u32)) -> LayoutParams {
        LayoutParams {
            width: w,
            height: h,
            tiles,
            ..LayoutParams::default()
        }
    }

    fn solid(w: u32, h: u32, v: u8) -> GrayImage {
        GrayImage::from_pixel(w, h, Luma([v]))
    }

    #[test]
    fn fits_and_centers() {
        let l = Layout::new(&params(1920, 1080, (2, 1)), (800, 800)).unwrap();
        assert_eq!(l.slots(), 2);
        assert_eq!(l.origin(), ((1920 - 1600) / 2, (1080 - 800) / 2));
        assert_eq!(l.tile_position(0), Some((160, 140)));
        assert_eq!(l.tile_position(1), Some((960, 140)));
        assert_eq!(l.tile_position(2), None);
    }

    #[test]
    fn odd_leftover_floors_the_margin() {
        let l = Layout::new(&params(101, 50, (1, 1)), (50, 50)).unwrap();
        assert_eq!(l.origin(), (25, 0));
    }

    #[test]
    fn exact_fit_has_no_margin() {
        let l = Layout::new(&params(100, 60, (2, 2)), (50, 30)).unwrap();
        assert_eq!(l.origin(), (0, 0));
        assert_eq!(l.positions(), vec![(0, 0), (50, 0), (0, 30), (50, 30)]);
    }

    #[test]
    fn rejects_non_fitting_and_degenerate() {
        for (p, t) in [
            (params(100, 100, (3, 1)), (40, 40)),
            (params(100, 100, (1, 3)), (40, 40)),
            (params(100, 100, (1, 1)), (0, 10)),
            (params(100, 100, (0, 1)), (10, 10)),
            (params(0, 100, (1, 1)), (10, 10)),
        ] {
            assert!(matches!(Layout::new(&p, t), Err(Error::InvalidInput(_))));
        }
    }

    #[test]
    fn compose_places_tiles_row_major() {
        let l = Layout::new(&params(10, 8, (2, 2)), (4, 3)).unwrap();
        // margin: x (10-8)/2=1, y (8-6)/2=1
        let tiles = [solid(4, 3, 10), solid(4, 3, 20), solid(4, 3, 30)];
        let f = l.compose(&tiles).unwrap();
        assert_eq!(f.dimensions(), (10, 8));
        assert_eq!(f.get_pixel(0, 0).0[0], 255);
        assert_eq!(f.get_pixel(1, 1).0[0], 10);
        assert_eq!(f.get_pixel(4, 3).0[0], 10);
        assert_eq!(f.get_pixel(5, 1).0[0], 20);
        assert_eq!(f.get_pixel(1, 4).0[0], 30);
        assert_eq!(f.get_pixel(4, 6).0[0], 30);
        // unused slot (bottom right) and margin stay white
        assert_eq!(f.get_pixel(5, 4).0[0], 255);
        assert_eq!(f.get_pixel(9, 7).0[0], 255);
        assert_eq!(f.get_pixel(0, 7).0[0], 255);
    }

    #[test]
    fn compose_empty_is_all_white() {
        let l = Layout::new(&params(10, 8, (1, 1)), (4, 3)).unwrap();
        let f = l.compose(&[]).unwrap();
        assert!(f.pixels().all(|p| p.0[0] == 255));
    }

    #[test]
    fn compose_errors() {
        let l = Layout::new(&params(10, 8, (1, 1)), (4, 3)).unwrap();
        let too_many = [solid(4, 3, 0), solid(4, 3, 0)];
        assert!(matches!(l.compose(&too_many), Err(Error::InvalidInput(_))));
        assert!(matches!(
            l.compose(&[solid(3, 4, 0)]),
            Err(Error::InvalidInput(_))
        ));
    }

    #[test]
    fn max_tiles_grid() {
        assert_eq!(max_tiles(1920, 1080, (800, 800)), (2, 1));
        assert_eq!(max_tiles(1920, 1080, (400, 400)), (4, 2));
        assert_eq!(max_tiles(100, 100, (101, 10)), (0, 0));
        assert_eq!(max_tiles(100, 100, (0, 10)), (0, 0));
        let (c, r) = max_tiles(3840, 2160, (333, 333));
        assert!(Layout::new(&params(3840, 2160, (c, r)), (333, 333)).is_ok());
    }
}
