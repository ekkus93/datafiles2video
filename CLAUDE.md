# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

`df2v` (datafiles2video): Rust tool that encodes a file into QR-code (later block-grid) video frames that survive YouTube re-encoding, and decodes downloaded videos back. The design is fixed in the spec; work follows the TODO milestones.

@docs/SPEC.md
@docs/TODO.md

## Workflow
- Before implementing a milestone or TODO item, propose a short plan and wait for approval.
- Follow the spec. Ask before deviating from it; once a deviation is agreed, update `docs/SPEC.md` in the same change.
- Tick the matching `docs/TODO.md` checkbox when an item is finished.
- Run `/check` (fmt, clippy `-D warnings`, tests) before reporting work as done.
- Commit directly to `master`, and only when asked.

## Architecture rules (SPEC §3.3)
- `df2v-core` never prints, reads stdin, or exits; it returns typed errors (`thiserror`) and reports progress via `ProgressSink` events with a `CancelToken`. Only `df2v-cli` uses `anyhow`, progress bars, and exit codes.
- Options, reports and status structs derive serde `Serialize`/`Deserialize` (they back `--json` and future TUI/Tauri/MCP frontends).
- ffmpeg/ffprobe are invoked only inside the `video` module. Integration tests that need ffmpeg must skip with a clear message when it's absent.
- The decoder must never rely on video file names, frame timing, or the repeat count; everything comes from frame-record content.

## Environment
- System ffmpeg here is 4.4 (no `-fps_mode`; use `-vsync`). Keep ffmpeg arguments compatible with 4.4.
