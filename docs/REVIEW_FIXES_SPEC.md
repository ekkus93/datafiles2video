# Review Fixes Specification

**Project:** datafiles2video / `df2v`  
**Date:** 2026-12-13  
**Status:** Planned; fixes have not been implemented  
**Implementation checklist:** [REVIEW_FIXES_TODO.md](REVIEW_FIXES_TODO.md)

## 1. Purpose and scope

Address the four confirmed defects and the documentation and regression-test
gaps identified in the audit of [TODO.md](TODO.md). This specification
supplements [SPEC.md](SPEC.md); update the corresponding original sections
when implementing behavior changes.

| ID | Review issue | Primary implementation areas |
|---|---|---|
| F1 | Failed forced encoding deletes an existing output | `pipeline/encode.rs`, `video/ffmpeg.rs` |
| F2 | Read-only metadata restoration fails after publishing decoded bytes | `pipeline/decode.rs` |
| F3 | QR sweeps retain an unsuitable base tile layout | `simulate.rs`, CLI encode/simulate option mapping |
| F4 | Declared Rust 1.85 minimum cannot build locked dependencies | Cargo manifests, toolchain documentation, CI |
| V1 | Cancellation during active I/O lacks sufficient coverage | Pipeline and video process lifecycle, CLI tests |
| D1 | README and original TODO do not accurately describe readiness | README, original spec/TODO, contributor guidance |

Core source paths above are relative to `crates/df2v-core/src/`.
The review baseline passed formatting, Clippy, and 151 tests, with nine ignored
tests. Those results do not establish that the defects are fixed.

Existing M8 splitting/resume work, M9 real-upload calibration, and the Later
features remain tracked in the original TODO. Their planned absence is not a
new defect. Do not invent calibration evidence or mark those features complete.

## 2. F1: Preserve existing videos until replacement succeeds

### Observed failure

With an existing `sample.df2v.mp4`, encoding `sample.bin` using
`--force --width 641 --height 640` fails validation in the writer and deletes
the existing video. `write_video` arms `RemoveOnDrop` for the destination
before calling the writer factory.

### Required behavior

1. Validate backend-independent settings before creating a writer. Validate
   ffmpeg-specific settings before launching its encoder.
2. Encode into an owned temporary file in the destination directory. Retain
   an appropriate extension, or explicitly select the container, so ffmpeg
   can produce MP4 output.
3. Finish the writer successfully and check cancellation before publishing.
   With `force`, replace the destination only after successful completion.
   Without `force`, publication must refuse an existing destination even if
   another process creates it after the initial existence check.
4. On creation, rendering, writing, finalization, publication, or cancellation
   failure, remove only temporary artifacts owned by this operation. Preserve
   an existing destination byte-for-byte; never delete it as cleanup.
5. Return the final destination in reports and calculate its size after
   publication. Document the staging-path contract for `WriterFactory` and
   adapt test/custom writer callers accordingly.

Use portable safe Rust and same-filesystem publication. Crash durability
across power loss is outside this change; ordinary errors and cancellation
must satisfy these guarantees.

### Acceptance criteria

Regression tests cover the odd-width reproduction, injected factory/write/
finish failures, cancellation, successful forced replacement, successful new
output, and no-force publication when a destination appears during encoding.
Assert destination bytes and removal of staging files, not just returned errors.
Run at least one real ffmpeg round trip using the staging path.

## 3. F2: Restore timestamps before restrictive permissions

### Observed failure

Decoding a file whose stored Unix mode is `0444` restores the bytes and mode,
then fails reopening the file for writing to restore its timestamp. The CLI
returns an error even though it has published the decoded file.

### Required behavior

Restore the modified time through an already-open writable file handle, or
before applying restrictive permissions. Apply the final Unix mode last,
masking it to `0o777`. Preserve SHA-256 verification and overwrite protection.

Honor `--no-restore-metadata`: do not apply the stored timestamp or mode, and
report `metadata_restored = false`. Preserve the existing fallback permission
policy when metadata is absent or disabled. Gate Unix-specific behavior so
other platforms continue to compile. Keep real metadata errors visible with
path context rather than silently declaring success.

### Acceptance criteria

A Unix round trip of a `0444` input succeeds as an ordinary user, with exact
payload bytes, stored modified time, final mode, and a successful report.
Also cover writable metadata, absent metadata/`--no-name`, and the opt-out.
Run the CLI regression without elevated privileges so root cannot mask the bug.

## 4. F3: Resolve QR layout for each sweep candidate

### Observed failure

At 1920x1080, sweeping QR version 35 with six-pixel modules retains the
default two-column layout and fails: two 990-pixel tiles require 1980 pixels.
Direct simulation of the same codec settings selects one column and succeeds.

### Required behavior

Resolve the automatic QR tile layout after selecting each candidate's codec
parameters. A CLI sweep must use the same fitting rules as direct encoding or
simulation for that candidate, including fitting more tiles when they are
smaller. Preserve a library caller's explicit layout constraints; distinguish
them from automatic layout rather than silently discarding them. Document
that distinction in the sweep API.

Compute throughput and rankings from the resolved layout. Keep grid layouts
at one tile per frame. Genuinely invalid candidates must still produce failed
rows without aborting otherwise valid candidates. Preserve the selected
profiles, repeat counts, margin threshold, and run limit.

### Acceptance criteria

Using the same small input, `clean` profile, and timing options, compare:

```sh
df2v simulate input.bin --codec qr --qr-version 35 --module-px 6 --profile clean
df2v simulate input.bin --codec qr --sweep --sweep-qr-version 35 --sweep-module-px 6 --profile clean
```

Both must reconstruct the payload and use the equivalent one-column layout.
Add coverage for smaller tiles increasing slot count, QR ECC/repeat products,
explicit library constraints, a mixed valid/invalid sweep, grid behavior, and
CLI JSON/human reports. Compare deterministic video throughput rather than
wall-clock timings or byte-identical encoded files.

## 5. F4: Establish and enforce the real minimum Rust version

### Observed failure

The workspace declares `rust-version = "1.85"`, but
`cargo +1.85.1 check --workspace --locked --offline` fails in the locked
`raptorq 2.0.2` dependency. Current-stable CI does not test that promise.

### Required behavior

Determine a compatible minimum using both project language/API requirements
and the locked dependency graph. Prefer declaring a verified compatible
minimum over downgrading functional dependencies solely to retain 1.85.
Do not select an exact replacement version without building and testing it.

Update the workspace declaration, inherited crate metadata, README, and
contributor instructions consistently. Keep current stable for ordinary
development, formatting, and Clippy. Add a CI job using the exact minimum
toolchain with `cargo build --workspace --locked` and
`cargo test --workspace --locked`. Install ffmpeg there to exercise integration
behavior, and keep the existing stable checks.

Verify the core's supported individual QR-reader feature configurations with
`--no-default-features --features rxing` and, separately, `rqrr`. The intentional
compile error with neither reader enabled remains valid.

### Acceptance criteria

Record the selected minimum and successful commands in the implementation
change. Default workspace builds/tests and supported reader configurations
must pass on that toolchain. CI must fail if a later change breaks the declared
minimum; lockfile compatibility must be included in the check.

## 6. V1: Verify cancellation during active operations

The review identified a coverage gap, not a fully reproduced cancellation
defect. Add deterministic checks that request cancellation after work starts:
encoding during manifest/data writes and finalization; decoding during frame
reads/detection; and an active transcode subprocess.

Assert `Error::Cancelled`, CLI exit 130 where applicable, removal of partial
artifacts, preservation of existing destinations, and reaping of child
processes. Use synchronized fixtures or controlled backends to establish that
I/O is active before cancellation. Include blocked-pipe/process-wait cases
with bounded test timeouts and test-owned child cleanup to prevent hung CI.

If a case exposes a defect, carry cancellation through that blocking operation
and check it before publication. A second Ctrl-C or a test timeout must not be
the normal mechanism for completing cooperative cancellation. Preserve the
existing token/event architecture and ffmpeg 4.4 compatibility.

## 7. D1: Reconcile documentation and completion evidence

- Expand README with project purpose, ffmpeg/ffprobe prerequisites, verified
  Rust minimum, build/use examples, and the existing SPEC §1.3 storage/platform
  caveats. Explain that simulation profiles await real-upload calibration.
- Link this specification and checklist from the original documentation when
  implementation starts. Update SPEC §13.4 with transactional video output,
  §6.5 with metadata ordering, §11 with candidate layout rules, and §15 with
  the compatibility/regression checks.
- Reconcile original M5 metadata and M7 sweep completion only after their
  regressions pass. Record follow-up evidence so historical checkmarks do not
  hide known defects.
- Verify and mark the existing M8 output-naming helper and missing-video/
  per-block-shortfall reports accurately. State that persisted `status`,
  multi-video encoding, and cross-run resume are still unfinished.
- Check touched command examples against CLI help, including the documented
  grid fallback flag `--grid-block-px 8`. Preserve existing evaluation results
  and distinguish them from new measurements.

## 8. Completion gate

All checklist requirements must have implementation and verification evidence.
Run formatting, Clippy, the regular suite, the integration job's
`--include-ignored` suite, and the selected minimum-toolchain checks. Record
passes, skips, and failures explicitly. An ffmpeg skip does not establish an
ffmpeg acceptance criterion; final verification must include an installed
ffmpeg/ffprobe environment and the ordinary-user metadata regression.

No wire-format or codec-default changes are required. Keep the core free of
terminal output and external processes outside the video module, preserve
typed errors and serde reports, and introduce no unsafe code.
