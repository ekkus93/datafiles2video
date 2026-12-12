---
name: check
description: Run the project's quality gate (cargo fmt --check, clippy with -D warnings, workspace tests) and summarize failures. Use before reporting Rust work as done or before committing.
---

Run these from the repository root, in order, and keep going even if one fails so the user sees every problem:

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`

If there is no `Cargo.toml` yet, say so and stop.

Report a short result per step (pass / fail). For failures, quote the relevant error lines (file:line and message), not the whole log. Note any integration tests that were skipped because ffmpeg was unavailable.

Do not fix anything unless the user asked for fixes; if they did, fix, then rerun all three steps.
