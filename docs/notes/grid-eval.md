# Grid codec evaluation (M5b)

Implementation: `crates/df2v-core/src/codec/grid.rs`, following SPEC §8.3.
All numbers below come from the in-file tests (`cargo test --release -p
df2v-core grid:: -- --ignored --nocapture`), using the `image` crate to degrade
a rendered 1920x1080 frame with defaults (4 px cells, parity 32). Each cell of
the table is passes out of 3 random full-capacity payloads. These are
synthetic degradations, not YouTube; M7 (`simulate` and real uploads) decides
the real margins.

## Capacity (1080p, 4 px cells, parity 32)

| levels | grid | data cells | codewords | tile capacity |
|---|---|---|---|---|
| 2 | 480 x 270 | 124,940 | 61 | 13,601 bytes |
| 4 | 480 x 270 | 124,940 | 122 | 27,204 bytes |

Matches the spec estimate (about 13.6 KB, 61 codewords).

## Design choices where the spec left room

- **Layout details.** Finder area is 8 x 8 cells with the 7 x 7 finder against
  the outer corner and the white separator on the inner sides. Timing lines run
  from cell 10 to `cols-11` (rows likewise) on the lines at cell 2 and
  `cols-3` / `rows-3`, starting at level 0 (black) at the first cell. Cells
  beyond `n x 255` stream bytes stay white.
- **Capacity cap.** `tile_capacity = min(n*k - 2, 65535)` because of the 2-byte
  length prefix (matters only for very large frames).
- **Finder search.** Normalized cross-correlation of a 9 x 9 cell template (the
  7 x 7 finder plus one white cell around it) against the frame pixels, over
  +-6 cells around the expected center. Coarse pass on a 2 px lattice, 3 x 3 pixel
  refinement, then a parabolic fit on each axis for a sub-pixel center.
  Out-of-frame pixels repeat the edge pixel (the margin is white, so this is
  right for small shifts). A finder with score < 0.35 aborts the frame; a flat
  image (variance ~0) scores 0, so blank frames cost under 1 ms.
- **Cell to pixel mapping.** Bilinear between the 4 measured centers, as in the
  spec. No timing-based refinement.
- **Sampling.** Mean of an n x n grid of bilinear taps over the middle half of
  the cell (n = block_px/2, 1..4; 2 x 2 taps for 4 px cells).
- **Calibration.** Mean of each level over all timing cells on the four sides;
  thresholds at midpoints. The frame is rejected if the level means are not
  strictly increasing or the black-white gap is under 40.
- **Wrong sizes.** Any frame whose size differs from the codec's is rescaled
  with a triangle filter first.
- **No panics.** Tested on empty, tiny, flat, noise, and odd-shaped frames.

## Optional steps tried

- **Erasures from low-confidence cells** (bytes whose least certain cell is
  closest to a threshold; on a failed codeword retry with the 1/4, 1/2, 3/4 and
  all-parity lowest-confidence bytes as erasures). No change in any case of the
  main or edge sweeps (same pass/fail on every row). The failure edges are
  cliffs: just past them, errors are far beyond even 2x the budget. Removed.
- **Local thresholds** (per-level means interpolated from the four border
  sides). Fixed a synthetic left-to-right gain ramp 1.0 to 0.6 for 4 levels
  (global thresholds fail there; they pass up to 1.0 to 0.7), but broke the
  4-level 1.02 zoom case, where the side timing lines are cropped out of the
  frame and their garbage values get extrapolated. Not worth the risk with
  nothing in the realistic tests needing it. Removed. The finders also give
  black and white references and could stabilize this if M7 shows uneven
  brightness.
- **Timing-based position refinement.** Not tried: shifts of 7 px, and zooms of
  1% and 2% (about 20 px of drift at the edges, 5 cells), all pass with finders
  alone.
- **Smaller sampling window** (middle quarter instead of half): no change at
  the failure edges.

## Results at defaults (1080p, 4 px, parity 32)

| degradation | 2 levels | 4 levels |
|---|---|---|
| blur sigma 0.6 / 0.8 / 1.0 / 1.2 | 3/3 | 3/3 |
| blur 1.3 / 1.4 / 1.5 | 3/3 | 0/3 |
| blur 1.6 | 3/3 | 0/3 |
| blur 1.8 / 2.0 | 0/3 | 0/3 |
| JPEG quality 90 / 75 / 60 / 40 / 25 / 15 | 3/3 | 3/3 |
| JPEG quality 5 | 3/3 | 0/3 |
| 720p down and up | 3/3 | 3/3 |
| 540p down and up | 3/3 | 0/3 |
| 480p down and up | 3/3 | 0/3 |
| 360p down and up | 0/3 | 0/3 |
| noise sigma 5 / 10 / 20 / 30 | 3/3 | 3/3 |
| noise sigma 45 / 60 | 3/3 | 0/3 |
| shift (3, 2) and (-7, 5) px | 3/3 | 3/3 |
| zoom 1.01, 1.02 (center crop) | 3/3 | 3/3 |
| gain ramp 1.0 to 0.7 | 3/3 | 3/3 |
| gain ramp 1.0 to 0.6 | 3/3 | 0/3 |
| 720p + JPEG 60 | 3/3 | 3/3 |
| 540p + JPEG 40 | 3/3 | 0/3 |
| blur 0.8 + JPEG 50 + noise 5 | 3/3 | 3/3 |
| blur 1.2 + noise 15 | 3/3 | 3/3 |

Reading: 2 levels survive everything up to about blur 1.6 or a 480p round
trip, with a wide margin on JPEG and noise. 4 levels hold to blur 1.2, 720p
and moderate noise, then fail all at once (cliff, not gradual). Blur and
rescaling are the limiting factors, not compression noise: the question for M7
is how much YouTube blurs a 4 px grid, since at 720p-equivalent resolution 4 px
cells are about 2.7 px.

## Timing (release build, 1080p)

| | 2 levels | 4 levels |
|---|---|---|
| render | 1.2 ms | 0.9 ms |
| detect, clean frame | 8.7 ms | 9.7 ms |
| detect, blank frame | 0.6 ms | 0.6 ms |

Detect is well under the 50 ms target. A debug build is about 20 to 30 times slower; the default
test run takes about 5 s.

## Spec notes

No change recommended. The spec's step 6 (erasures) and step 3/5 refinements
are not needed for the cases tested; they are left out and can come back if M7
data shows a need. Minor: the spec's text lists 61 codewords at defaults
(matches); `tile_capacity` is additionally capped at 65535 by the u16 length.
