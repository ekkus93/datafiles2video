//! Pipeline round trips through the in-memory video (no ffmpeg), plus one
//! ffmpeg round trip that skips when ffmpeg is unavailable.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use image::GrayImage;

use super::*;
use crate::params::QrEcc;
use crate::progress::{CancelToken, NoProgress};
use crate::video::VideoWriter;
use crate::video::memory::{MemoryReader, MemoryWriter};

type Frames = Arc<Mutex<Vec<GrayImage>>>;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// Small, fast settings: 640×640 frames (the manifest QR needs 630 px).
fn qr_opts() -> EncodeOptions {
    EncodeOptions {
        codec: CodecParams::Qr {
            version: 10,
            ecc: QrEcc::M,
            module_px: 3,
            quiet_zone: 4,
        },
        layout: LayoutParams {
            width: 640,
            height: 640,
            fps: 30,
            repeat: 1,
            tiles: (0, 0),
        },
        repair_permille: 300,
        lead_in_secs: 0.1,
        manifest_interval_secs: 1.0,
        lead_out_secs: 0.1,
        ..EncodeOptions::default()
    }
}

fn grid_opts() -> EncodeOptions {
    EncodeOptions {
        codec: CodecParams::default_grid(),
        ..qr_opts()
    }
}

fn write_input(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

/// Encode into memory; returns the report and each video's frames.
fn encode_mem(
    input: &Path,
    out: &Path,
    opts: &EncodeOptions,
) -> Result<(EncodeReport, Vec<Frames>)> {
    let mut captured = Vec::new();
    let mut factory = |path: &Path, _l: &LayoutParams| -> Result<Box<dyn VideoWriter>> {
        std::fs::write(path, b"placeholder").unwrap();
        let w = MemoryWriter::new();
        captured.push(w.frames());
        Ok(Box::new(w))
    };
    let report = encode_with(
        input,
        out,
        opts,
        &mut factory,
        &NoProgress,
        &CancelToken::new(),
    )?;
    Ok((report, captured))
}

/// A new, empty output folder inside `dir`.
fn fresh_out(dir: &Path) -> PathBuf {
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    out
}

fn decoder(out: &Path) -> Decoder {
    Decoder::new(DecodeOptions {
        out_dir: out.to_path_buf(),
        threads: Some(2),
        ..DecodeOptions::default()
    })
    .unwrap()
}

fn feed(dec: &mut Decoder, frames: Vec<GrayImage>) -> AddVideoReport {
    let reader = MemoryReader::from_frames(frames, 30.0).unwrap();
    dec.add_video_with(
        Box::new(reader),
        Path::new("mem.mp4"),
        &NoProgress,
        &CancelToken::new(),
    )
    .unwrap()
}

fn frames_of(f: &Frames) -> Vec<GrayImage> {
    f.lock().unwrap().clone()
}

fn round_trip(opts: &EncodeOptions, data: &[u8]) -> (EncodeReport, DecodeReport, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let input = write_input(dir.path(), "payload.bin", data);
    let (er, frames) = encode_mem(&input, dir.path(), opts).unwrap();
    let mut dec = decoder(&out);
    feed(&mut dec, frames_of(&frames[0]));
    let dr = dec.finish(&NoProgress).unwrap();
    let got = std::fs::read(&dr.path).unwrap();
    (er, dr, got)
}

#[test]
fn qr_round_trip_restores_name_and_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(1).bytes(5000);
    let input = write_input(dir.path(), "report.dat", &data);
    let mtime = UNIX_EPOCH_PLUS(1_600_000_000);
    std::fs::File::options()
        .write(true)
        .open(&input)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let (er, frames) = encode_mem(&input, dir.path(), &qr_opts()).unwrap();
    assert_eq!(er.videos.len(), 1);
    assert!(er.videos[0].path.ends_with("report.df2v.mp4"));
    assert_eq!(er.layout.tiles, (3, 3));

    let mut dec = decoder(&out);
    let ar = feed(&mut dec, frames_of(&frames[0]));
    assert!(ar.status.complete, "{:?}", ar.status);
    assert_eq!(ar.video_index, Some(0));
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(dr.path, out.join("report.dat"));
    assert_eq!(std::fs::read(&dr.path).unwrap(), data);
    assert!(dr.metadata_restored);
    let meta = std::fs::metadata(&dr.path).unwrap();
    assert_eq!(meta.modified().unwrap(), mtime);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    }
}

#[allow(non_snake_case)]
fn UNIX_EPOCH_PLUS(secs: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
}

#[test]
fn grid_round_trip_multiple_blocks() {
    let opts = EncodeOptions {
        max_block_bytes: 4096,
        ..grid_opts()
    };
    let data = Rng(2).bytes(20_000);
    let (er, _dr, got) = round_trip(&opts, &data);
    assert!(
        er.source_blocks > 1,
        "expected several blocks, got {}",
        er.source_blocks
    );
    assert_eq!(er.layout.tiles, (1, 1));
    assert_eq!(got, data);
}

#[test]
fn empty_file_round_trips() {
    let (_er, dr, got) = round_trip(&qr_opts(), &[]);
    assert!(got.is_empty());
    assert_eq!(dr.file.size, 0);
}

#[test]
fn lost_frames_within_budget_still_decode() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(3).bytes(12_000);
    let input = write_input(dir.path(), "a.bin", &data);
    let (_er, frames) = encode_mem(&input, dir.path(), &grid_opts()).unwrap();
    let all = frames_of(&frames[0]);
    // Drop every 8th frame (12.5%) with 30% repair.
    let kept: Vec<_> = all
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i % 8 != 5)
        .map(|(_, f)| f)
        .collect();
    let mut dec = decoder(&fresh_out(dir.path()));
    assert!(feed(&mut dec, kept).status.complete);
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), data);
}

#[test]
fn heavy_loss_reports_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(4).bytes(12_000);
    let input = write_input(dir.path(), "a.bin", &data);
    let (_er, frames) = encode_mem(&input, dir.path(), &grid_opts()).unwrap();
    let all = frames_of(&frames[0]);
    let n = all.len();
    // Keep the lead-in and lead-out (manifest) but only a third of the rest.
    let kept: Vec<_> = all
        .into_iter()
        .enumerate()
        .filter(|(i, _)| *i < 4 || *i >= n - 4 || i % 3 == 0)
        .map(|(_, f)| f)
        .collect();
    let mut dec = decoder(&fresh_out(dir.path()));
    let st = feed(&mut dec, kept).status;
    assert!(st.manifest_found);
    assert!(!st.complete);
    match dec.finish(&NoProgress) {
        Err(Error::Incomplete(s)) => assert!(!s.complete),
        other => panic!("expected Incomplete, got {other:?}"),
    }
}

// Only with rxing: rqrr alone (the fallback reader) does not recover every
// frame from this much random pixel damage, so the guarantee is asserted for
// the main reader only.
#[cfg(feature = "rxing")]
#[test]
fn corrupted_frames_are_rejected_or_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(5).bytes(8_000);
    let input = write_input(dir.path(), "a.bin", &data);
    let (_er, frames) = encode_mem(&input, dir.path(), &qr_opts()).unwrap();
    let mut all = frames_of(&frames[0]);
    let mut rng = Rng(9);
    for f in all.iter_mut().skip(4).step_by(3) {
        // Scribble over a patch of the frame.
        for _ in 0..4000 {
            let x = (rng.next() % 640) as u32;
            let y = (rng.next() % 640) as u32;
            f.put_pixel(x, y, image::Luma([(rng.next() % 2 * 255) as u8]));
        }
    }
    let mut dec = decoder(&fresh_out(dir.path()));
    assert!(feed(&mut dec, all).status.complete);
    assert_eq!(
        std::fs::read(dec.finish(&NoProgress).unwrap().path).unwrap(),
        data
    );
}

#[test]
fn packets_before_manifest_are_held() {
    for opts in [qr_opts(), grid_opts()] {
        let dir = tempfile::tempdir().unwrap();
        let data = Rng(6).bytes(6_000);
        let input = write_input(dir.path(), "a.bin", &data);
        let (_er, frames) = encode_mem(&input, dir.path(), &opts).unwrap();
        let all = frames_of(&frames[0]);
        // Rotate so the decoder sees data before any manifest frame.
        let mut rotated: Vec<_> = all[6..].to_vec();
        rotated.extend_from_slice(&all[..6]);
        let mut dec = decoder(&fresh_out(dir.path()));
        assert!(feed(&mut dec, rotated).status.complete, "{:?}", opts.codec);
        assert_eq!(
            std::fs::read(dec.finish(&NoProgress).unwrap().path).unwrap(),
            data
        );
    }
}

#[test]
fn no_name_hides_the_name_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(7).bytes(3_000);
    let input = write_input(dir.path(), "secret-plans.txt", &data);
    let opts = EncodeOptions {
        no_name: true,
        ..qr_opts()
    };
    let (er, frames) = encode_mem(&input, dir.path(), &opts).unwrap();
    let vname = er.videos[0]
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(vname, format!("df2v-{}.df2v.mp4", er.set_id));
    assert!(er.file.name.is_none() && er.file.modified_unix.is_none());
    let mut dec = decoder(&fresh_out(dir.path()));
    feed(&mut dec, frames_of(&frames[0]));
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(
        dr.path.file_name().unwrap().to_string_lossy(),
        format!("df2v-{}.bin", er.set_id)
    );
    assert!(!dr.metadata_restored);
}

#[test]
fn refuses_to_overwrite_without_force() {
    let dir = tempfile::tempdir().unwrap();
    let input = write_input(dir.path(), "a.bin", &Rng(8).bytes(500));
    encode_mem(&input, dir.path(), &qr_opts()).unwrap();
    assert!(matches!(
        encode_mem(&input, dir.path(), &qr_opts()),
        Err(Error::InvalidInput(_))
    ));
    let forced = EncodeOptions {
        force: true,
        ..qr_opts()
    };
    encode_mem(&input, dir.path(), &forced).unwrap();

    // Decode refuses to replace an existing output file.
    let (_er, frames) = encode_mem(&input, dir.path(), &forced).unwrap();
    std::fs::write(dir.path().join("a.bin.out"), b"x").unwrap();
    let mut dec = Decoder::new(DecodeOptions {
        output: Some(dir.path().join("a.bin.out")),
        threads: Some(2),
        ..DecodeOptions::default()
    })
    .unwrap();
    feed(&mut dec, frames_of(&frames[0]));
    assert!(matches!(
        dec.finish(&NoProgress),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn set_id_is_deterministic_and_settings_dependent() {
    let dir = tempfile::tempdir().unwrap();
    let input = write_input(dir.path(), "a.bin", &Rng(10).bytes(700));
    let force = EncodeOptions {
        force: true,
        ..qr_opts()
    };
    let a = encode_mem(&input, dir.path(), &force).unwrap().0.set_id;
    let b = encode_mem(&input, dir.path(), &force).unwrap().0.set_id;
    let c = encode_mem(
        &input,
        dir.path(),
        &EncodeOptions {
            repair_permille: 200,
            ..force
        },
    )
    .unwrap()
    .0
    .set_id;
    assert_eq!(a, b);
    assert_ne!(a, c);
}

#[test]
fn inspect_reads_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let input = write_input(dir.path(), "a.bin", &Rng(11).bytes(4_000));
    let (er, frames) = encode_mem(&input, dir.path(), &grid_opts()).unwrap();
    let reader = MemoryReader::from_frames(frames_of(&frames[0]), 30.0).unwrap();
    let r = inspect_with(
        Box::new(reader),
        &InspectOptions::default(),
        &NoProgress,
        &CancelToken::new(),
    )
    .unwrap();
    let m = r.manifest.expect("manifest");
    assert_eq!(r.set_id.as_deref(), Some(er.set_id.as_str()));
    assert_eq!(m.file.name.as_deref(), Some("a.bin"));
    assert_eq!(r.video_index, Some(0));
    assert_eq!(r.packet_range, Some((0, (er.packets - 1) as u32)));
    assert!(r.frames_scanned < 10);
}

#[test]
fn video_names() {
    assert_eq!(video_file_name("r", 0, 1), "r.df2v.mp4");
    assert_eq!(video_file_name("r", 1, 3), "r.df2v.02of03.mp4");
    assert_eq!(video_file_name("r", 4, 120), "r.df2v.005of120.mp4");
}

#[test]
fn ffmpeg_round_trip() {
    let Some(_cfg) = crate::video::ffmpeg::ffmpeg_available() else {
        return;
    };
    for opts in [qr_opts(), grid_opts()] {
        let dir = tempfile::tempdir().unwrap();
        let data = Rng(12).bytes(10_000);
        let input = write_input(dir.path(), "clip.bin", &data);
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let er = encode(&input, dir.path(), &opts, &NoProgress, &CancelToken::new()).unwrap();
        assert!(er.videos[0].bytes.unwrap() > 0);
        let mut dec = decoder(&out);
        let ar = dec
            .add_video(&er.videos[0].path, &NoProgress, &CancelToken::new())
            .unwrap();
        assert!(ar.status.complete, "{:?}: {:?}", opts.codec, ar.status);
        let dr = dec.finish(&NoProgress).unwrap();
        assert_eq!(std::fs::read(dr.path).unwrap(), data);
    }
}

/// Real-size timing: 1 MB at 1080p defaults through ffmpeg, QR and grid.
/// Run: cargo test --release -p df2v-core bench_1080p -- --ignored --nocapture
#[test]
#[ignore = "slow; timing"]
fn bench_1080p_round_trip() {
    let Some(_cfg) = crate::video::ffmpeg::ffmpeg_available() else {
        return;
    };
    let grid = EncodeOptions {
        codec: CodecParams::default_grid(),
        ..EncodeOptions::default()
    };
    for (name, opts) in [("qr", EncodeOptions::default()), ("grid", grid)] {
        let dir = tempfile::tempdir().unwrap();
        let data = Rng(13).bytes(1 << 20);
        let input = write_input(dir.path(), "bench.bin", &data);
        let out = fresh_out(dir.path());
        let t = std::time::Instant::now();
        let er = encode(&input, dir.path(), &opts, &NoProgress, &CancelToken::new()).unwrap();
        let enc = t.elapsed();
        let t = std::time::Instant::now();
        let mut dec = Decoder::new(DecodeOptions {
            out_dir: out.clone(),
            ..DecodeOptions::default()
        })
        .unwrap();
        dec.add_video(&er.videos[0].path, &NoProgress, &CancelToken::new())
            .unwrap();
        let dr = dec.finish(&NoProgress).unwrap();
        let decd = t.elapsed();
        assert_eq!(std::fs::read(dr.path).unwrap(), data);
        let v = &er.videos[0];
        eprintln!(
            "BENCH {name}: video {:.1} s, {:.1} MB, payload {:.0} KB/s of video; \
             encode {:.1} s, decode {:.1} s",
            v.duration_secs,
            v.bytes.unwrap_or(0) as f64 / 1e6,
            er.payload_bytes_per_sec / 1e3,
            enc.as_secs_f64(),
            decd.as_secs_f64()
        );
    }
}

/// Regression: a grid frame a worker returned (no codec yet) must be read
/// even if the manifest arrived in the meantime.
#[test]
fn frame_returned_after_manifest_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(14).bytes(2_000);
    let input = write_input(dir.path(), "a.bin", &data);
    let (er, frames) = encode_mem(&input, dir.path(), &grid_opts()).unwrap();
    let all = frames_of(&frames[0]);
    let grid = make_codec(&er.codec, &er.layout).unwrap();
    let (data_frames, manifest_frames): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|f| !grid.detect(f).is_empty());
    assert!(!data_frames.is_empty() && !manifest_frames.is_empty());

    let mut dec = decoder(&fresh_out(dir.path()));
    feed(&mut dec, manifest_frames);
    assert!(dec.status().manifest_found);
    let opts = DecodeOptions::default();
    let mut vi = None;
    for f in data_frames {
        dec.st.returned_frame(f, &opts, &mut vi).unwrap();
    }
    assert!(dec.status().complete);
    assert_eq!(
        std::fs::read(dec.finish(&NoProgress).unwrap().path).unwrap(),
        data
    );
}

// ---- F1: output lifecycle (staging, publication, cleanup) ----

/// Names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn no_stage_files(dir: &Path) {
    let n = names(dir);
    assert!(
        n.iter().all(|f| !f.contains("df2v-stage")),
        "staging files left behind: {n:?}"
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Fail {
    None,
    Factory,
    Write,
    Finish,
    /// Cancel after the writer finished, before publication.
    CancelAtFinish,
    /// Another process creates the destination during encoding.
    DestAppears,
}

struct FlakyWriter {
    inner: MemoryWriter,
    fail: Fail,
    cancel: CancelToken,
    writes: u32,
}

impl VideoWriter for FlakyWriter {
    fn write_frame(&mut self, f: &GrayImage) -> Result<()> {
        self.writes += 1;
        if self.fail == Fail::Write && self.writes == 3 {
            return Err(Error::InvalidInput("injected write failure".into()));
        }
        self.inner.write_frame(f)
    }
    fn finish(self: Box<Self>) -> Result<()> {
        match self.fail {
            Fail::Finish => Err(Error::InvalidInput("injected finish failure".into())),
            Fail::CancelAtFinish => {
                self.cancel.cancel();
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Encode a small file with an injected failure. `existing` is the bytes of
/// a pre-existing destination video. Returns the result, the output folder
/// and the destination path.
fn encode_flaky(
    fail: Fail,
    force: bool,
    existing: Option<&[u8]>,
) -> (Result<EncodeReport>, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let input = write_input(dir.path(), "clip.bin", &Rng(5).bytes(3000));
    let out = fresh_out(dir.path());
    let dest = out.join("clip.df2v.mp4");
    if let Some(b) = existing {
        std::fs::write(&dest, b).unwrap();
    }
    let opts = EncodeOptions {
        force,
        ..grid_opts()
    };
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let dest2 = dest.clone();
    let mut factory = move |path: &Path, _l: &LayoutParams| -> Result<Box<dyn VideoWriter>> {
        if fail == Fail::Factory {
            return Err(Error::InvalidInput("injected factory failure".into()));
        }
        assert!(path.exists(), "staging file is pre-created");
        assert_ne!(path, dest2, "writer must get a staging path");
        assert_eq!(path.extension().unwrap(), "mp4");
        assert_eq!(path.parent(), dest2.parent());
        std::fs::write(path, b"new video").unwrap();
        if fail == Fail::DestAppears {
            std::fs::write(&dest2, b"raced").unwrap();
        }
        Ok(Box::new(FlakyWriter {
            inner: MemoryWriter::new(),
            fail,
            cancel: token.clone(),
            writes: 0,
        }))
    };
    let r = encode_with(&input, &out, &opts, &mut factory, &NoProgress, &cancel);
    (r, dir, dest)
}

#[test]
fn new_output_is_published_without_leftovers() {
    let (r, dir, dest) = encode_flaky(Fail::None, false, None);
    let report = r.unwrap();
    assert_eq!(report.videos[0].path, dest);
    assert_eq!(std::fs::read(&dest).unwrap(), b"new video");
    assert_eq!(report.videos[0].bytes, Some(9));
    assert_eq!(names(dest.parent().unwrap()), ["clip.df2v.mp4"]);
    no_stage_files(dir.path());
}

#[test]
fn forced_replacement_swaps_in_the_new_video() {
    let (r, _dir, dest) = encode_flaky(Fail::None, true, Some(b"old video bytes"));
    r.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"new video");
    assert_eq!(names(dest.parent().unwrap()), ["clip.df2v.mp4"]);
}

#[test]
fn existing_output_is_refused_without_force_and_untouched() {
    let (r, _dir, dest) = encode_flaky(Fail::None, false, Some(b"old video bytes"));
    assert!(matches!(r, Err(Error::InvalidInput(m)) if m.contains("already exists")));
    assert_eq!(std::fs::read(&dest).unwrap(), b"old video bytes");
    assert_eq!(names(dest.parent().unwrap()), ["clip.df2v.mp4"]);
}

#[test]
fn failures_preserve_the_existing_destination() {
    for fail in [
        Fail::Factory,
        Fail::Write,
        Fail::Finish,
        Fail::CancelAtFinish,
    ] {
        let (r, _dir, dest) = encode_flaky(fail, true, Some(b"old video bytes"));
        let e = r.expect_err("encode must fail");
        assert_eq!(
            matches!(e, Error::Cancelled),
            fail == Fail::CancelAtFinish,
            "{e}"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"old video bytes");
        assert_eq!(names(dest.parent().unwrap()), ["clip.df2v.mp4"]);
    }
}

#[test]
fn failures_leave_no_partial_output_when_none_existed() {
    for fail in [
        Fail::Factory,
        Fail::Write,
        Fail::Finish,
        Fail::CancelAtFinish,
    ] {
        let (r, _dir, dest) = encode_flaky(fail, false, None);
        assert!(r.is_err());
        assert!(names(dest.parent().unwrap()).is_empty(), "left files");
    }
}

#[test]
fn destination_created_during_encoding_is_not_clobbered() {
    let (r, _dir, dest) = encode_flaky(Fail::DestAppears, false, None);
    assert!(matches!(r, Err(Error::InvalidInput(m)) if m.contains("already exists")));
    assert_eq!(std::fs::read(&dest).unwrap(), b"raced");
    assert_eq!(names(dest.parent().unwrap()), ["clip.df2v.mp4"]);
}

#[test]
fn failed_publication_keeps_destination_and_cleans_staging() {
    // A directory at the destination cannot be replaced by a file.
    let dir = tempfile::tempdir().unwrap();
    let input = write_input(dir.path(), "clip.bin", &Rng(6).bytes(3000));
    let out = fresh_out(dir.path());
    let dest = out.join("clip.df2v.mp4");
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("keep"), b"x").unwrap();
    let opts = EncodeOptions {
        force: true,
        ..grid_opts()
    };
    let mut factory = |_p: &Path, _l: &LayoutParams| -> Result<Box<dyn VideoWriter>> {
        Ok(Box::new(MemoryWriter::new()))
    };
    let r = encode_with(
        &input,
        &out,
        &opts,
        &mut factory,
        &NoProgress,
        &CancelToken::new(),
    );
    assert!(r.is_err());
    assert_eq!(std::fs::read(dest.join("keep")).unwrap(), b"x");
    assert_eq!(names(&out), ["clip.df2v.mp4"]);
}

#[test]
fn invalid_ffmpeg_settings_fail_before_touching_output() {
    let dir = tempfile::tempdir().unwrap();
    let input = write_input(dir.path(), "clip.bin", &Rng(7).bytes(3000));
    let out = fresh_out(dir.path());
    let dest = out.join("clip.df2v.mp4");
    std::fs::write(&dest, b"old video bytes").unwrap();
    let mut opts = grid_opts();
    opts.force = true;
    opts.layout.width = 641;
    let r = encode(&input, &out, &opts, &NoProgress, &CancelToken::new());
    assert!(matches!(r, Err(Error::InvalidInput(m)) if m.contains("even")));
    assert_eq!(std::fs::read(&dest).unwrap(), b"old video bytes");
    assert_eq!(names(&out), ["clip.df2v.mp4"]);
}

#[test]
fn ffmpeg_round_trip_through_staging_leaves_no_temp_files() {
    if crate::video::ffmpeg::ffmpeg_available().is_none() {
        eprintln!("SKIP: ffmpeg is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(21).bytes(4000);
    let input = write_input(dir.path(), "clip.bin", &data);
    let out = fresh_out(dir.path());
    let dest = out.join("clip.df2v.mp4");
    std::fs::write(&dest, b"old").unwrap();
    let opts = EncodeOptions {
        force: true,
        ..grid_opts()
    };
    let er = encode(&input, &out, &opts, &NoProgress, &CancelToken::new()).unwrap();
    assert_eq!(er.videos[0].path, dest);
    assert_eq!(
        er.videos[0].bytes,
        Some(std::fs::metadata(&dest).unwrap().len())
    );
    assert_eq!(names(&out), ["clip.df2v.mp4"]);
    let dec_out = dir.path().join("dec");
    std::fs::create_dir(&dec_out).unwrap();
    let mut dec = decoder(&dec_out);
    let ar = dec
        .add_video(&dest, &NoProgress, &CancelToken::new())
        .unwrap();
    assert!(ar.status.complete);
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), data);
    no_stage_files(dir.path());
}

mod cancel;
mod split;
mod work_dir;
