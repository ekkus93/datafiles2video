//! V1: cancellation requested after work has really started.
//!
//! Encode phases use a writer that signals the test when it reaches a given
//! point and then blocks until the test cancels; the pipeline must then stop
//! with `Error::Cancelled`, remove its staging file and keep any existing
//! destination. Every wait is bounded so a regression fails instead of
//! hanging.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use super::*;
use crate::progress::{Event, ProgressSink, Stage};

const LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    LeadIn,
    Data,
    LeadOut,
    Finish,
}

/// Counters shared between the writer and the test.
#[derive(Default)]
struct Shared {
    writes: AtomicUsize,
    finished: AtomicBool,
}

struct SyncWriter {
    shared: Arc<Shared>,
    /// 1-based `write_frame` call at which to signal and block.
    trigger: Option<usize>,
    block_in_finish: bool,
    started: Sender<()>,
    cancel: CancelToken,
}

impl SyncWriter {
    /// Signal the test, then wait (bounded) for it to cancel.
    fn rendezvous(&self) -> Result<()> {
        let _ = self.started.send(());
        let t = Instant::now();
        while !self.cancel.is_cancelled() {
            if t.elapsed() > LIMIT {
                return Err(Error::InvalidInput("test never cancelled".into()));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

impl VideoWriter for SyncWriter {
    fn write_frame(&mut self, _f: &GrayImage) -> Result<()> {
        let n = self.shared.writes.fetch_add(1, Ordering::SeqCst) + 1;
        if self.trigger == Some(n) {
            self.rendezvous()?;
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<()> {
        self.shared.finished.store(true, Ordering::SeqCst);
        if self.block_in_finish {
            self.rendezvous()?;
        }
        Ok(())
    }
}

/// Records the write count when the data phase starts.
struct LeadInProbe {
    shared: Arc<Shared>,
    lead_in: AtomicUsize,
}

impl ProgressSink for LeadInProbe {
    fn event(&self, e: Event) {
        if let Event::StageStarted {
            stage: Stage::Writing,
            ..
        } = e
        {
            self.lead_in
                .store(self.shared.writes.load(Ordering::SeqCst), Ordering::SeqCst);
        }
    }
}

fn opts(force: bool) -> EncodeOptions {
    EncodeOptions {
        force,
        ..grid_opts()
    }
}

/// (lead-in frames, total frames) of an uncancelled run.
fn dry_run(input: &Path, out: &Path) -> (usize, usize) {
    let shared = Arc::new(Shared::default());
    let probe = LeadInProbe {
        shared: Arc::clone(&shared),
        lead_in: AtomicUsize::new(0),
    };
    let (tx, _rx) = channel();
    let (s2, c) = (Arc::clone(&shared), CancelToken::new());
    let mut factory = move |p: &Path, _l: &LayoutParams| -> Result<Box<dyn VideoWriter>> {
        std::fs::write(p, b"dry").unwrap();
        Ok(Box::new(SyncWriter {
            shared: Arc::clone(&s2),
            trigger: None,
            block_in_finish: false,
            started: tx.clone(),
            cancel: c.clone(),
        }))
    };
    encode_with(
        input,
        out,
        &opts(true),
        &mut factory,
        &probe,
        &CancelToken::new(),
    )
    .unwrap();
    std::fs::remove_file(out.join("clip.df2v.mp4")).unwrap();
    (
        probe.lead_in.load(Ordering::SeqCst),
        shared.writes.load(Ordering::SeqCst),
    )
}

fn cancel_encode_in(phase: Phase, force: bool, existing: Option<&[u8]>) {
    let dir = tempfile::tempdir().unwrap();
    let input = write_input(dir.path(), "clip.bin", &Rng(9).bytes(3000));
    let out = fresh_out(dir.path());
    let dest = out.join("clip.df2v.mp4");
    let (lead, total) = dry_run(&input, &out);
    assert!(lead > 0 && total > 2 * lead, "lead {lead} total {total}");
    if let Some(b) = existing {
        std::fs::write(&dest, b).unwrap();
    }

    let trigger = match phase {
        Phase::LeadIn => Some(1),
        Phase::Data => Some(lead + 1),
        Phase::LeadOut => Some(total - lead + 1),
        Phase::Finish => None,
    };
    let shared = Arc::new(Shared::default());
    let (tx, rx) = channel();
    let cancel = CancelToken::new();
    let (s2, c2) = (Arc::clone(&shared), cancel.clone());
    let mut factory = move |p: &Path, _l: &LayoutParams| -> Result<Box<dyn VideoWriter>> {
        std::fs::write(p, b"partial").unwrap();
        Ok(Box::new(SyncWriter {
            shared: Arc::clone(&s2),
            trigger,
            block_in_finish: phase == Phase::Finish,
            started: tx.clone(),
            cancel: c2.clone(),
        }))
    };
    let r = crate::video::testkit::run_bounded(
        LIMIT,
        None,
        || {
            rx.recv_timeout(LIMIT).expect("writer never reached phase");
            cancel.cancel();
        },
        || {
            encode_with(
                &input,
                &out,
                &opts(force),
                &mut factory,
                &NoProgress,
                &cancel,
            )
        },
    );
    assert!(matches!(r, Err(Error::Cancelled)), "{phase:?}: {r:?}");
    let writes = shared.writes.load(Ordering::SeqCst);
    match phase {
        Phase::Finish => assert!(shared.finished.load(Ordering::SeqCst)),
        _ => {
            assert!(!shared.finished.load(Ordering::SeqCst), "{phase:?}");
            assert!(writes < total, "{phase:?}: wrote {writes} of {total}");
        }
    }
    match existing {
        Some(b) => {
            assert_eq!(std::fs::read(&dest).unwrap(), b, "{phase:?}");
            assert_eq!(names(&out), ["clip.df2v.mp4"]);
        }
        None => assert!(names(&out).is_empty(), "{phase:?}: {:?}", names(&out)),
    }
    no_stage_files(dir.path());
}

#[test]
fn encode_cancelled_during_each_phase_cleans_up() {
    for phase in [Phase::LeadIn, Phase::Data, Phase::LeadOut, Phase::Finish] {
        cancel_encode_in(phase, false, None);
    }
}

#[test]
fn encode_cancelled_during_each_phase_preserves_existing_destination() {
    for phase in [Phase::LeadIn, Phase::Data, Phase::LeadOut, Phase::Finish] {
        cancel_encode_in(phase, true, Some(b"old video bytes"));
    }
}

/// Cancels the token on the first event matching `pred`.
struct CancelOn<F: Fn(&Event) -> bool + Send + Sync> {
    token: CancelToken,
    pred: F,
    seen: AtomicBool,
}

impl<F: Fn(&Event) -> bool + Send + Sync> ProgressSink for CancelOn<F> {
    fn event(&self, e: Event) {
        if !self.seen.load(Ordering::SeqCst) && (self.pred)(&e) {
            self.seen.store(true, Ordering::SeqCst);
            self.token.cancel();
        }
    }
}

fn blank_frames(n: usize) -> Vec<GrayImage> {
    (0..n)
        .map(|_| GrayImage::from_pixel(64, 64, image::Luma([255])))
        .collect()
}

#[test]
fn decoder_cancelled_during_active_reads() {
    let dir = tempfile::tempdir().unwrap();
    let mut dec = decoder(&fresh_out(dir.path()));
    let cancel = CancelToken::new();
    // Frames are flowing (30 read) when the progress event cancels.
    let sink = CancelOn {
        token: cancel.clone(),
        pred: |e: &Event| matches!(e, Event::Progress { stage: Stage::Reading, done, .. } if *done >= 30),
        seen: AtomicBool::new(false),
    };
    let reader = MemoryReader::from_frames(blank_frames(3000), 30.0).unwrap();
    let r = crate::video::testkit::run_bounded(
        LIMIT,
        None,
        || {},
        || dec.add_video_with(Box::new(reader), Path::new("mem.mp4"), &sink, &cancel),
    );
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert!(sink.seen.load(Ordering::SeqCst), "cancelled by the event");
    assert_eq!(dec.status().videos_seen.len(), 0);
}

#[test]
fn inspect_cancelled_after_reading_started() {
    let cancel = CancelToken::new();
    let sink = CancelOn {
        token: cancel.clone(),
        pred: |e: &Event| {
            matches!(
                e,
                Event::Progress {
                    stage: Stage::Reading,
                    ..
                }
            )
        },
        seen: AtomicBool::new(false),
    };
    let reader = MemoryReader::from_frames(blank_frames(500), 30.0).unwrap();
    let opts = InspectOptions {
        max_frames: None,
        ffmpeg: None,
    };
    let r = inspect_with(Box::new(reader), &opts, &sink, &cancel);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert!(sink.seen.load(Ordering::SeqCst));
}

#[cfg(unix)]
mod process {
    use super::*;
    use crate::pipeline::VideoToolOptions;
    use crate::video::testkit::{Behavior, FakeFfmpeg, cancel_when_started, run_bounded};

    #[test]
    fn encode_with_blocked_ffmpeg_is_cancelled_and_cleaned_up() {
        let fake = FakeFfmpeg::new(Behavior::Hang, 640, 640);
        let dir = tempfile::tempdir().unwrap();
        let input = write_input(dir.path(), "clip.bin", &Rng(3).bytes(3000));
        let out = fresh_out(dir.path());
        let dest = out.join("clip.df2v.mp4");
        std::fs::write(&dest, b"old video bytes").unwrap();
        let mut o = opts(true);
        o.tools = VideoToolOptions {
            ffmpeg: Some(fake.ffmpeg.clone()),
            ..VideoToolOptions::default()
        };
        let cancel = CancelToken::new();
        let r = run_bounded(
            LIMIT,
            Some(&fake),
            || cancel_when_started(&fake, &cancel),
            || encode(&input, &out, &o, &NoProgress, &cancel),
        );
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        fake.assert_reaped();
        assert_eq!(std::fs::read(&dest).unwrap(), b"old video bytes");
        assert_eq!(names(&out), ["clip.df2v.mp4"]);
    }

    #[test]
    fn decode_with_blocked_ffmpeg_is_cancelled_and_reaped() {
        let frame_len = 640 * 640;
        let fake = FakeFfmpeg::new(Behavior::OneFrameThenHang { frame_len }, 640, 640);
        let dir = tempfile::tempdir().unwrap();
        let video = write_input(dir.path(), "in.mp4", b"x");
        let mut dec = Decoder::new(DecodeOptions {
            out_dir: fresh_out(dir.path()),
            threads: Some(2),
            tools: VideoToolOptions {
                ffmpeg: Some(fake.ffmpeg.clone()),
                ..VideoToolOptions::default()
            },
            ..DecodeOptions::default()
        })
        .unwrap();
        let cancel = CancelToken::new();
        let r = run_bounded(
            LIMIT,
            Some(&fake),
            || cancel_when_started(&fake, &cancel),
            || dec.add_video(&video, &NoProgress, &cancel),
        );
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        fake.assert_reaped();
    }

    #[test]
    fn inspect_with_blocked_ffmpeg_is_cancelled_and_reaped() {
        let frame_len = 640 * 640;
        let fake = FakeFfmpeg::new(Behavior::OneFrameThenHang { frame_len }, 640, 640);
        let dir = tempfile::tempdir().unwrap();
        let video = write_input(dir.path(), "in.mp4", b"x");
        let o = InspectOptions {
            max_frames: None,
            ffmpeg: Some(fake.ffmpeg.clone()),
        };
        let cancel = CancelToken::new();
        let r = run_bounded(
            LIMIT,
            Some(&fake),
            || cancel_when_started(&fake, &cancel),
            || inspect(&video, &o, &NoProgress, &cancel),
        );
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        fake.assert_reaped();
    }
}
