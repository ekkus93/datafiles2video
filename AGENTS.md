# Repository Guidelines

## Project Structure & Module Organization

This Rust workspace builds `df2v`, which converts data files into recoverable video frames.

- `crates/df2v-core/src/`: container records, manifests, FEC, QR/grid codecs, layout, video I/O, pipelines, and simulation.
- `crates/df2v-cli/src/`: command parsing, encode/decode/inspect/simulate commands, output, and progress reporting.
- Tests live beside core modules, in `crates/df2v-core/src/pipeline/tests.rs`, and in `crates/df2v-cli/tests/cli.rs`.
- `docs/SPEC.md` defines the design; `docs/TODO.md` tracks milestones. Calibration guidance and evaluation notes live under `docs/`.

## Build, Test, and Development Commands

Use stable Rust with rustfmt and Clippy (edition 2024; minimum Rust 1.90, enforced by the exact-1.90.0 CI job; raptorq 2.0.2 needs 1.90).

- `cargo build --workspace`: build both crates.
- `cargo run -p df2v-cli -- --help`: explore the CLI locally.
- `cargo fmt --all -- --check`: verify formatting; use `cargo fmt --all` to apply it.
- `cargo clippy --workspace --all-targets -- -D warnings`: lint all targets without warnings.
- `cargo test --workspace`: run workspace tests.
- `cargo test --workspace -- --include-ignored`: include ignored tests, matching integration CI; install ffmpeg and ffprobe first.

## Coding Style & Architecture

Use rustfmt defaults with four-space indentation. Use `snake_case` for modules/functions, `PascalCase` for types, and `SCREAMING_SNAKE_CASE` for constants. Unsafe code is forbidden.

Keep core code free of printing, stdin, and process exits. Return typed `thiserror` errors and report progress through `ProgressSink` and `CancelToken`; CLI code handles `anyhow`, terminal output, and exit codes. Derive serde serialization/deserialization for options and reports. Invoke ffmpeg/ffprobe only inside the video module and preserve ffmpeg 4.4 compatibility.

## Testing Guidelines

Use Rust `#[test]` tests and `proptest` for randomized payload/loss properties. Name tests descriptively, such as `empty_file_round_trips`. Cover round trips, corruption, loss, and failure behavior. ffmpeg-dependent tests must skip with a clear message when unavailable. No numeric coverage threshold is configured. Run formatting, Clippy, and tests before submitting.

## Commit & Pull Request Guidelines

History uses concise imperative subjects, sometimes prefixed by a component or milestone, such as `CLI:` or `M5:`. Follow that style. PR descriptions should explain behavior changes, reference relevant issues/spec sections, and list validation performed. Update completed TODO checkboxes and include agreed design changes in the spec. Commit only when explicitly requested.
