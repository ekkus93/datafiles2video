# df2v TODO

Work plan for [SPEC.md](SPEC.md). Section numbers (§) refer to the spec.
Milestones are in order; each one should end with passing tests.

Follow-up work from the code review is planned in
[REVIEW_FIXES_SPEC.md](REVIEW_FIXES_SPEC.md) and tracked in
[REVIEW_FIXES_TODO.md](REVIEW_FIXES_TODO.md). Its fixes F1–F4 and V1 are merged;
the M5 metadata and M7 sweep items below are qualified by those fixes.

---

## M0: Project setup
- [x] Turn the repo into a Cargo workspace with `crates/df2v-core` (library) and `crates/df2v-cli` (binary `df2v`) (§3.1)
- [x] Shared workspace settings: edition, license `Apache-2.0`, version, lint settings
- [x] `rust-toolchain.toml` (stable) and `rustfmt.toml`
- [x] `.gitignore` for `target/` and generated videos
- [x] CI: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` (§15)
- [x] Update README: what the project is, ffmpeg requirement, YouTube terms-of-service caveat (§1.3)

## M1: Core foundations
- [x] `error` module: core `Error` enum with `thiserror` (§12.4)
- [x] `progress` module: `Stage`, `Event` (serde), `ProgressSink`, a no-op sink, `CancelToken` (§12.3)
- [x] `container` module: build and parse frame records, CRC32, validation rules (§5, §5.2)
  - [x] Tests: round trip; rejects a flipped bit, wrong magic, wrong version, wrong length
- [x] `set_id` calculation (§5.1)
- [x] `manifest` module: structs, postcard serialization, split into parts and reassemble (§6.1–6.3)
  - [x] Tests: round trip; reassembly with parts out of order, duplicated, or missing
- [x] File-name cleaning helper (§13.4) and tests
- [x] `FileInfo` metadata: optional name, modified time, Unix mode (§6.1, §6.5)

## M2: FEC layer
- [x] `fec` module wrapping `raptorq` (§7)
  - [x] Plan source blocks from file size, symbol size, and largest block size (§7.6)
  - [x] Make source and repair packets, one block at a time
  - [x] Transmission order: round-robin across blocks, repair symbols spread evenly (§7.4)
  - [x] Per-block decoders that report received and needed counts
- [x] `--survive-lost-videos` repair calculation (§7.5)
- [x] Tests: random loss below the limit rebuilds; heavy loss reports "incomplete" rather than failing badly; property tests with `proptest`

## M3: QR codec
- [x] `FrameCodec` trait (§8.1)
- [x] `QrCodec` rendering with `qrcode` (byte mode, version, ECC, module size, quiet zone) (§8.2)
- [x] `QrCodec` detection with `rqrr`, several codes per picture
- [x] `tile_capacity` table for each version and ECC level
- [x] Tests: clean round trip; blur, JPEG compression, scaling, noise (§15)
- [x] Compare `rqrr` and `rxing` on damaged images; write down the result (§17 Q2): see `docs/notes/qr-decoder-eval.md`

## M4: Layout and video I/O
- [x] `layout` module: arrange tiles in a frame, white background, margins (§9.1)
- [x] `video` module traits `VideoWriter` / `VideoReader` (§10.4) and an in-memory version for tests
- [x] Find ffmpeg and ffprobe, check the version, `--ffmpeg` / `DF2V_FFMPEG` (§10.1)
- [x] ffmpeg writer: raw gray frames to stdin, H.264 settings (§10.2)
- [x] ffmpeg reader: raw gray frames from stdout; ffprobe for size and frame count (§10.3)
- [x] Capture the end of ffmpeg's stderr for `FfmpegFailed` errors
- [x] Clean up child processes on errors and cancellation

## M5: Single-video pipeline
- [x] `encode`: hash → FEC → order → manifest → lead-in / periodic manifest / lead-out → render → write (§4.1, §6.4)
- [x] Manifest frames always QR with fixed settings; data frames use the chosen codec (§6.4)
- [x] `Decoder::new`, `add_video`, `status`, `finish` (§4.2, §12.1)
- [x] Parallel detection with a bounded queue (§10.3)
- [x] Discard repeated frame records by sequence number (§9.2)
- [x] Write to a temporary file, check SHA-256, then rename; `--force` rule (§13.4)
- [x] Record modified time and Unix mode on encode; restore on decode unless `--no-restore-metadata` (§6.5). Read-only outputs keep their timestamp since review fix F2 (regression test `read_only_input_round_trip_restores_metadata`).
- [x] `--no-name`: omit name/metadata from the manifest, generic video and output names (§6.5)
- [x] `inspect` (§12.1)
- [x] Integration test: encode → decode through ffmpeg with no recompression

## M5b: Grid codec (in parallel with M5)
- [x] `CodecParams::Grid` and `reed-solomon` dependency (§8.3.1)
- [x] `GridCodec::new`, capacity calculation (§8.3.1, §8.3.4)
- [x] Cell layout: margin, corner finders, timing and calibration border (§8.3.2)
- [x] 2-level and 4-level (Gray-coded) cells (§8.3.3)
- [x] Reed-Solomon codewords with interleaving (§8.3.4)
- [x] Decoding: rescale, locate finders, map cells, sample, calibrate, correct (§8.3.5)
- [x] Tests: clean round trip; blur, JPEG, rescale, noise, small shifts (§15)
- [x] Degradation sweep and timing; results in `docs/notes/grid-eval.md`

## M6: CLI
- [x] `clap` command definitions for `encode`, `decode`, `status`, `inspect` (§13.1); `status`/`--work-dir` and multi-video flags return "not implemented (M8)"
- [x] `simulate` command (after M7 lands)
- [x] Shared options: `--json`, `-q`, `-v`, `--ffmpeg`, `--threads` (§13.2)
- [x] `indicatif` progress display built on `ProgressSink`
- [x] Exit codes (§13.3)
- [x] Ctrl-C triggers `CancelToken` (`ctrlc` crate); exit code 130
- [x] Human-readable reports, plus JSON output

## M7: Simulation
- [x] Profile table: `clean`, `yt-1080p-avc`, `yt-1080p-vp9`, `yt-720p`, `harsh` (§11.2)
- [x] `simulate`: encode → recompress → decode → compare (§11.1)
- [x] Statistics, including recovery margin and throughput (§11.4)
- [x] `--sweep` across module size, ECC level, repeat count; print a table
- [x] Integration test with the `yt-1080p-avc` profile on a small fixture
- [x] Run sweeps (`docs/notes/simulation-results.md`); keep the starting QR and grid defaults until real uploads (M9) say otherwise (§17 Q1, Q6). Sweep candidates now resolve their QR layouts per candidate (review fix F3), so the sweep results before that fix are superseded.
- [x] Make the grid the default codec once it beats QR (§8)
- [x] Report actual vs target bitrate per profile; warn on encoder overshoot (§11.2)

## M8: Multiple videos and resuming
- [ ] Split into videos by `--max-duration` / `--max-size` / `--videos N`, evenly sized parts; `VideoPlan` in the manifest (§9.4)
- [ ] Output file naming (§9.4). Done so far: the naming helper `video_file_name` and the `<stem>.df2v.mp4` single-video name are in place. Multi-video names are not produced until encoding splits.
- [ ] Work directory: save manifest and received packets; `Decoder::open_work_dir` (§12.2)
- [ ] `df2v status --work-dir` (§13.1)
- [ ] Status report lists videos not yet seen and per-block shortfall. Done so far: `DecodeStatus` (library) reports `videos_missing` and per-block `received_unique`/`needed`. Not done: the persisted `df2v status` report.
- [ ] Tests: videos decoded in any order; across separate runs; one whole video missing with `--survive-lost-videos 1`

## M9: Real-world check
- [x] Write the YouTube calibration steps (§11.3): `docs/CALIBRATION.md`
- [ ] Upload test videos at 1080p and 4K (unlisted); download with `yt-dlp`; decode with `--stats`
- [ ] Compare against simulation profiles; adjust profile bitrates and defaults (§17 Q3, Q5)
- [ ] Record results in `docs/` (e.g. `docs/CALIBRATION.md`)

---

## Later (not scheduled)
- [ ] `df2v-tui` with ratatui (§14)
- [ ] `df2v-tauri` desktop app (§14)
- [ ] `df2v-mcp` server with rmcp (§14)
- [ ] zstd compression before encoding
- [ ] Encryption with `age`
- [ ] Built-in ffmpeg bindings instead of calling the program
- [ ] Several files in one set
- [ ] Automatic repair-ratio choice from simulation results (§17 Q4)
