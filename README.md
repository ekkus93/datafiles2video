# datafiles2video (`df2v`)

`df2v` turns any file into a set of videos made of machine-readable frames,
and turns downloaded copies of those videos back into the exact original file.
The frames are designed to survive re-encoding by video hosts such as YouTube.
Every decode is checked with SHA-256, and the decoder can use any subset of the
videos that carries enough data.

The default frame format is a block grid with Reed-Solomon error correction.
QR codes are available with `--codec qr`.

## Requirements

- **Rust 1.90 or newer** to build (the workspace `rust-version`; `raptorq` needs
  it). CI checks this exact version.
- **ffmpeg and ffprobe, major version 4 or newer** (tested with 4.4) on `PATH`,
  or pointed to with `--ffmpeg` or `DF2V_FFMPEG`. Without them, encoding and
  decoding video won't work.

## Build and install

```sh
cargo build --release -p df2v-cli
# binary: target/release/df2v
```

## Use

```sh
# Encode: writes one or more videos into the output folder.
df2v encode report.pdf -o videos/

# Upload videos/report.df2v.mp4 (or each video, if there are several).
# Download them again, in any order, and decode:
df2v decode videos/*.mp4 -o restored/report.pdf

# Hide the file name and metadata in the videos:
df2v encode report.pdf --no-name -o videos/

# Check how well a file survives recompression (needs ffmpeg):
df2v simulate report.pdf --profile clean --profile yt-1080p-avc

# Try block sizes and levels for the grid codec and rank them:
df2v simulate report.pdf --sweep --sweep-block-px 4,6,8

# Show what a video contains:
df2v inspect videos/report.df2v.mp4
```

Run `df2v <command> --help` for every option. `--json` prints reports as JSON
for scripts.

Exit codes: `0` success, `1` error, `2` bad usage, `3` not finished (more
videos or frames are needed), `4` integrity failure (the SHA-256 doesn't match),
`130` cancelled.

## Status

- Encoding and decoding a single video work end to end, with simulation and
  inspection.
- **Not yet implemented:** splitting one file into several videos
  (`--max-duration`, `--max-size`, `--videos` N, `--survive-lost-videos`),
  resuming decoding across runs (`--work-dir`), and `df2v status`. These return
  "not implemented" errors. See `docs/TODO.md` (M8).
- The simulation profiles use **assumed** YouTube bitrates. They are not
  calibrated against real uploads yet. See `docs/CALIBRATION.md` and
  `docs/TODO.md` (M9).

## Important caveats

- **Terms of service.** Using YouTube or another video host as file storage may
  break its terms. Uploads can be removed, and accounts can be closed.
  **`df2v` must not be the only copy of important data.** Keep your own backups.
- **Platform changes.** Hosts change their encoders over time. The defaults
  need to be checked against real uploads and re-tuned when needed.
- **Throughput.** Expect tens to a few hundred KB of payload per second of
  video. Large files mean long videos.
- **Privacy.** The manifest is not encrypted, so anyone who decodes a video can
  read the stored file name and metadata. Use `--no-name` to leave them out, and
  encrypt sensitive files before encoding.

## Documentation

- `docs/SPEC.md`: design and file formats.
- `docs/TODO.md`: milestones.
- `docs/REVIEW_FIXES_SPEC.md` and `docs/REVIEW_FIXES_TODO.md`: the follow-up
  work from the code review.
- `docs/notes/`: evaluation results for QR decoders, the grid codec, and
  simulations.

## License

Apache-2.0.
