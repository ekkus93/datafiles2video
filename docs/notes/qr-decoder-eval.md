# QR decoder evaluation: rqrr vs rxing (SPEC §17 Q2)

Setup: two v40-M tiles (5 px modules, quiet zone 4, full-capacity random
binary payloads, 925 px each) on a white 1920x1080 canvas, 4 frames (8 tiles)
per row. Degradations come from the `image` crate (Gaussian blur, JPEG
re-encode, Triangle-filter down/up scaling, additive Gaussian noise). Release
build, single thread. Reproduce with
`cargo test -p df2v-core --release --features rxing --lib rxing_ -- --ignored --nocapture --test-threads 1`
(tests in `crates/df2v-core/src/codec/qr.rs`).

Columns: tiles decoded with exactly the right bytes / 8, and mean time per
frame.

- rqrr plain: `PreparedImage::prepare_from_greyscale` + `decode_to` into `Vec<u8>`.
- rqrr tuned: what `QrCodec::detect` does (adaptive + Otsu binarisation,
  whiten decoded tiles and retry, unsharp-mask second stage).
- rxing: `helpers::detect_multiple_in_luma_with_hints` (QR only, TryHarder).

| Degradation | rqrr plain | rqrr tuned | rxing |
|---|---|---|---|
| clean | 8/8, 97 ms | 8/8, 244 ms | 8/8, 9 ms |
| blur 0.5 | 3/8 | 8/8 | 8/8 |
| blur 1.0 | 0/8 | 8/8 | 8/8 |
| blur 1.5 | 0/8 | 0/8 | 8/8 |
| blur 2.0 | 0/8 | 5/8 | 8/8 |
| blur 3.0 | 0/8 | 0/8 | 0/8 |
| JPEG q90 | 8/8 | 8/8 | 8/8 |
| JPEG q70 | 4/8 | 8/8 | 8/8 |
| JPEG q50 | 0/8 | 8/8 | 8/8 |
| JPEG q30 | 0/8 | 8/8 | 8/8 |
| JPEG q10 | 0/8 | 8/8 | 7/8 |
| 1080p->720p->1080p | 4/8 | 8/8 | 8/8 |
| 1080p->540p->1080p | 0/8 | 4/8 | 8/8 |
| 1080p->480p->1080p | 0/8 | 4/8 | 8/8 |
| noise sigma 10 | 8/8 | 8/8 | 8/8 |
| noise sigma 30 | 2/8 | 8/8 | 8/8 |
| noise sigma 50 | 0/8 | 0/8 | 4/8 |
| blur 1.0 + JPEG q50 | 0/8 | 8/8 | 8/8 |

Time per 1080p frame (two v40 tiles, clean): rqrr plain ~97 ms, rqrr tuned
~241-244 ms (degraded frames 85-260 ms), rxing ~9-16 ms.

## Findings

- rqrr locates finder patterns poorly on soft or compressed frames. Failures
  are mostly in detection and grouping (no grid found), not in
  Reed-Solomon decoding. Its built-in thresholding (window = width/8) is the
  main weakness: a global Otsu threshold fixes JPEG and mild blur, an unsharp
  mask helps rescaling. Even so, results near the edge are erratic from frame
  to frame. rqrr also mis-groups finder patterns of neighbouring tiles; the
  tuned decoder blanks decoded tiles and retries.
- rxing built without trouble (feature `rxing`, no extra system deps). Raw
  bytes: `RXingResult::getText()` is a lossy text decode, and the
  `BYTE_SEGMENTS` metadata is not populated for these results, but
  `getRawBytes()` returns the exact byte-mode payload. Verified for lengths 0,
  1, 80 and full capacity at v5-M, v12-H and v40-M.
- rxing decodes every case the tuned rqrr does, plus blur 1.5-2.0 and the
  540p/480p round trips, at roughly 20-25x the speed, with no preprocessing.
  Its only softer spots are JPEG q10 (7/8) and noise sigma 50 (4/8).
- Neither decodes blur sigma 3.0 at 5 px modules (that is about half a
  module of blur, below what v40-M error correction tolerates).
- Caveat: synthetic degradations on a clean white background; real YouTube
  output (chroma subsampling, deblocking, scaling filters) still needs the M7
  tuning runs with real video.

## Recommendation

Use rxing as the primary `detect()` implementation: much higher robustness
and about 20x faster, which matters for decoding thousands of frames. Keep
rqrr as a fallback only if a pure-small-dependency build is wanted; the tuned
rqrr path in `QrCodec::detect` is a working default for now. Switching needs
a shared-file change (`Cargo.toml`: make `rxing` a regular dependency or a
default feature); the call would be `detect_multiple_in_luma_with_hints` with
`PossibleFormats = {QR_CODE}`, `TryHarder = true`, then `getRawBytes()` per
result. Re-run the comparison on real encoded video in M7 before deciding
finally.
