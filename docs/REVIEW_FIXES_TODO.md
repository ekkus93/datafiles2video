# Review Fixes TODO

Implementation plan for [REVIEW_FIXES_SPEC.md](REVIEW_FIXES_SPEC.md), covering
the findings from the review of [TODO.md](TODO.md).

All boxes start unchecked because this document plans future work. Complete
F1 first because it can lose existing output. F2, F3, and F4 are independent;
V1 builds on F1's output lifecycle. Finish documentation and validation after
the relevant fixes. Update this checklist with concrete verification evidence.

## F1: Preserve existing videos on failed encoding

- [x] Reproduce deletion using an existing destination and `--force --width 641 --height 640`; add a regression asserting original bytes survive.
- [x] Validate shared and ffmpeg-specific settings before writer creation (spec §2).
- [x] Stage each output in an owned temporary file beside its final destination; ensure MP4 container selection still works.
- [x] Publish only after writer completion and a cancellation check; support forced replacement and no-clobber publication without a check-then-overwrite race.
- [x] Restrict cleanup to owned temporary artifacts; preserve existing destinations on every failure path.
- [x] Document the writer factory's staging-path contract; update custom/test factories and final-path/size reports.
- [x] Cover factory, rendering/write, finish, publication, and cancellation failures with injected backends.
- [x] Cover new-file success, forced replacement, refusal without force, and a destination created between preflight and publication.
- [x] Run a real ffmpeg encode/decode round trip through the staging path; assert no temporary artifacts remain.

## F2: Restore read-only metadata successfully

- [x] Add an ordinary-user Unix regression for a `0444` input with a known modified time (spec §3).
- [x] Restore timestamps using a writable handle before setting final restrictive permissions; retain the `0o777` mask and path-aware errors.
- [x] Verify exact payload bytes, final mode/time, successful CLI exit, and `metadata_restored = true`.
- [x] Cover writable files, absent metadata/`--no-name`, and `--no-restore-metadata`; verify fallback permissions and the false restoration report.
- [x] Keep platform-specific code gated and verify other supported targets still compile; ensure privileged execution does not mask the permission regression.

## F3: Resolve each QR sweep layout

- [x] Reproduce the version-35/six-pixel 1080p sweep failure and compare it with successful direct simulation (spec §4).
- [x] Represent automatic versus explicit layout constraints clearly in option mapping/API documentation.
- [x] Resolve automatic QR layouts after applying candidate settings, using the same fitting rules as direct encoding; preserve explicit library constraints.
- [x] Verify smaller tiles increase automatic slot counts and throughput/rankings use the resolved layout.
- [x] Cover module size, version, ECC, and repeat combinations; compare equivalent direct/sweep results.
- [x] Cover mixed valid/invalid candidates, explicit constraints, unchanged grid behavior, and existing run-limit/margin rules.
- [x] Add CLI coverage for JSON results, human sweep summaries, and successful selection of the previously rejected valid candidate.

## F4: Declare and test the actual Rust minimum

- [x] Inspect source/API and locked dependency requirements; reproduce the 1.85.1 failure and identify a compatible minimum (spec §5).
- [x] Verify the candidate minimum with locked workspace build/tests before declaring it.
- [x] Update workspace Rust-version metadata and all minimum-version guidance; retain stable development tooling.
- [x] Add an exact-minimum CI job running locked workspace build/tests with ffmpeg installed; retain stable formatting/Clippy/tests.
- [x] Verify individual `rxing` and `rqrr` reader configurations on the minimum toolchain; retain the intentional no-reader rejection.
- [x] Record the chosen version and command outcomes, including lockfile compatibility.

## V1: Exercise cancellation after work starts

- [x] Add synchronized cancellation tests for encode lead-in/data/lead-out and finalization (spec §6).
- [x] Add active decoder read/detection and transcode-process cancellation tests.
- [x] Cover blocked pipe reads/writes and process waits with bounded harness timeouts and guaranteed fixture-child cleanup.
- [x] Fix any exposed interruption gaps; check cancellation before publishing outputs.
- [x] Verify `Error::Cancelled`, CLI exit 130, child reaping, temporary-file removal, and preservation of existing destinations without a second Ctrl-C.
- [x] Keep process invocation inside the video module, preserve safe Rust, and exercise ffmpeg 4.4-compatible arguments.

## D1: Correct documentation and task status

- [x] Expand README with purpose, verified Rust minimum, ffmpeg/ffprobe requirements, usage, and SPEC §1.3 caveats (spec §7).
- [x] Link the follow-up documents from the original spec/TODO when implementation begins.
- [x] Update original SPEC §§6.5, 11, 13.4, and 15 to match the implemented fixes and checks.
- [x] Reconcile M5 metadata and M7 sweep status with passing regression evidence; do not retain unqualified completion claims while their defects remain.
- [x] Verify and update the existing M8 output-naming and missing-video/per-block-shortfall entries; distinguish those helpers/reports from unfinished persisted status and resume.
- [x] Validate touched examples against CLI help, including `--grid-block-px 8`; retain evaluation history and uncalibrated-profile caveats.
- [x] Keep remaining M8, M9, and Later work in the original TODO; retain the absence of real-upload results unless new evidence is supplied.

## Final verification

- [x] Run `cargo fmt --all -- --check`.
- [x] Run `cargo clippy --workspace --all-targets -- -D warnings`.
- [x] Run `cargo test --workspace --locked`.
- [x] With ffmpeg/ffprobe installed, run `cargo test --workspace --locked -- --include-ignored`.
- [x] Using the verified minimum toolchain, run `cargo +<minimum> build --workspace --locked` and `cargo +<minimum> test --workspace --locked`. Done on 1.90.0 (regular suite; the ignored suite was not run locally on 1.90 and runs in the `msrv` CI job).
- [x] Run minimum-toolchain core checks for `--no-default-features --features rxing` and `--no-default-features --features rqrr`.
- [x] Verify the read-only regression as an ordinary user and confirm active cancellation tests terminate and reap children.
- [x] Record actual results and any skips (see the final report and the notes above); verify each F1–F4 acceptance criterion and V1/D1 requirement has evidence before marking this follow-up complete.
