//! M8b: decoding across several runs with a work directory (SPEC §12.2).

use super::*;
use crate::progress::ProgressSink;

struct Fixture {
    dir: tempfile::TempDir,
    data: Vec<u8>,
    frames: Vec<Frames>,
}

impl Fixture {
    fn new(seed: u64, survive: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = Rng(seed).bytes(30_000);
        let opts = EncodeOptions {
            split: SplitPolicy::Videos { count: 3 },
            survive_lost_videos: survive,
            ..grid_opts()
        };
        let input = write_input(dir.path(), "report.bin", &data);
        let (_, frames) = encode_mem(&input, dir.path(), &opts).unwrap();
        Fixture { dir, data, frames }
    }

    fn wd(&self) -> PathBuf {
        self.dir.path().join("wd")
    }

    fn out(&self) -> PathBuf {
        let out = self.dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        out
    }

    fn open(&self) -> Decoder {
        self.open_with(false)
    }

    fn open_with(&self, clean: bool) -> Decoder {
        Decoder::open_work_dir(
            &self.wd(),
            DecodeOptions {
                out_dir: self.out(),
                threads: Some(2),
                clean_work_dir: clean,
                ..DecodeOptions::default()
            },
        )
        .unwrap()
    }

    /// One run: open the work directory, add the videos, drop the decoder.
    fn run(&self, videos: &[usize]) -> DecodeStatus {
        let mut dec = self.open();
        for &i in videos {
            feed(&mut dec, frames_of(&self.frames[i]));
        }
        dec.status()
    }
}

#[test]
fn three_runs_in_shuffled_order_rebuild_the_file() {
    let fx = Fixture::new(31, 0);
    let st = fx.run(&[2]);
    assert_eq!(st.videos_missing, [0, 1]);
    assert!(!st.complete);
    // A read-only look between runs.
    let st = Decoder::work_dir_status(&fx.wd()).unwrap();
    assert_eq!(st.videos_seen, [2]);
    assert_eq!(st.videos_missing, [0, 1]);

    let st = fx.run(&[0]);
    assert_eq!(st.videos_missing, [1]);
    assert_eq!(st.videos_seen, [0, 2]);
    assert_eq!(
        Decoder::work_dir_status(&fx.wd()).unwrap().videos_missing,
        [1]
    );

    let mut dec = fx.open();
    assert_eq!(dec.status().videos_missing, [1], "reloaded from disk");
    feed(&mut dec, frames_of(&fx.frames[1]));
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), fx.data);
    assert!(!dr.work_dir_removed);
    assert!(fx.wd().join("index.json").exists(), "kept by default");
}

#[test]
fn finishing_from_the_work_directory_needs_no_video() {
    let fx = Fixture::new(32, 0);
    fx.run(&[1, 0, 2]);
    assert!(Decoder::work_dir_status(&fx.wd()).unwrap().complete);
    let dr = fx.open().finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), fx.data);
}

#[test]
fn one_missing_video_with_survive_finishes_in_one_run() {
    let fx = Fixture::new(33, 1);
    let st = fx.run(&[2, 0]);
    assert_eq!(st.videos_missing, [1]);
    assert!(st.complete);
    let dr = fx.open().finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), fx.data);
}

#[test]
fn one_missing_video_without_repair_is_incomplete_until_it_arrives() {
    let fx = Fixture::new(34, 0);
    fx.run(&[0, 2]);
    let e = fx.open().finish(&NoProgress).unwrap_err();
    let Error::Incomplete(st) = e else {
        panic!("expected Incomplete, got {e:?}");
    };
    assert_eq!(st.videos_missing, [1]);
    assert!(fx.wd().join("packets.log").exists());
    assert_eq!(std::fs::read_dir(fx.out()).unwrap().count(), 0);

    let mut dec = fx.open();
    feed(&mut dec, frames_of(&fx.frames[1]));
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), fx.data);
}

#[test]
fn torn_log_tail_is_dropped_and_the_rest_counts() {
    let fx = Fixture::new(35, 0);
    let before = fx.run(&[0, 1]).stats.packets_unique;
    assert!(before > 2);
    let log = fx.wd().join("packets.log");
    let len = std::fs::metadata(&log).unwrap().len();
    let f = std::fs::OpenOptions::new().write(true).open(&log).unwrap();
    f.set_len(len - 7).unwrap();
    drop(f);

    // Read-only status tolerates the tail without touching the file.
    let st = Decoder::work_dir_status(&fx.wd()).unwrap();
    assert_eq!(st.stats.packets_unique, before - 1);
    assert_eq!(std::fs::metadata(&log).unwrap().len(), len - 7);

    // Reopening repairs the log and warns.
    struct Warns(Mutex<Vec<String>>);
    impl ProgressSink for Warns {
        fn event(&self, e: crate::progress::Event) {
            if let crate::progress::Event::Warning { message } = e {
                self.0.lock().unwrap().push(message);
            }
        }
    }
    let warns = Warns(Mutex::new(Vec::new()));
    let mut dec = fx.open();
    assert_eq!(dec.status().stats.packets_unique, before - 1);
    let reader = MemoryReader::from_frames(frames_of(&fx.frames[0]), 30.0).unwrap();
    dec.add_video_with(
        Box::new(reader),
        Path::new("v"),
        &warns,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(warns.0.lock().unwrap().len(), 1);
    assert!(std::fs::metadata(&log).unwrap().len() < len - 7 + 1);
    drop(dec);

    // Everything is still recoverable, and nothing is stored twice.
    let mut dec = fx.open();
    for i in [0, 1, 2] {
        feed(&mut dec, frames_of(&fx.frames[i]));
    }
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), fx.data);
}

#[test]
fn corrupt_record_in_the_log_ends_the_replay_there() {
    let fx = Fixture::new(36, 0);
    let before = fx.run(&[0]).stats.packets_unique;
    let log = fx.wd().join("packets.log");
    let mut bytes = std::fs::read(&log).unwrap();
    let rec_len = bytes.len() / before as usize;
    bytes[rec_len + 40] ^= 0xff; // damage the second record
    std::fs::write(&log, &bytes).unwrap();
    let st = Decoder::work_dir_status(&fx.wd()).unwrap();
    assert_eq!(st.stats.packets_unique, 1);
}

#[test]
fn a_work_directory_from_another_set_is_refused() {
    let a = Fixture::new(37, 0);
    let b = Fixture::new(38, 0);
    a.run(&[0]);
    let log_len = std::fs::metadata(a.wd().join("packets.log")).unwrap().len();
    let mut dec = a.open();
    let reader = MemoryReader::from_frames(frames_of(&b.frames[0]), 30.0).unwrap();
    let e = dec
        .add_video_with(
            Box::new(reader),
            Path::new("other.mp4"),
            &NoProgress,
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(
        matches!(&e, Error::InvalidInput(m) if m.contains("different set")),
        "{e:?}"
    );
    drop(dec);
    assert_eq!(
        std::fs::metadata(a.wd().join("packets.log")).unwrap().len(),
        log_len
    );
}

#[test]
fn a_locked_work_directory_is_refused_and_released_on_drop() {
    let fx = Fixture::new(39, 0);
    let first = fx.open();
    let e = Decoder::open_work_dir(&fx.wd(), DecodeOptions::default())
        .err()
        .expect("second opener must fail");
    assert!(
        matches!(&e, Error::InvalidInput(m) if m.contains("in use")),
        "{e:?}"
    );
    // The read-only status still works while the directory is in use.
    first.status();
    drop(first);
    assert!(!fx.wd().join(".lock").exists());
    drop(fx.open());
}

#[test]
fn the_lock_is_released_after_an_error() {
    let fx = Fixture::new(40, 0);
    let dec = fx.open();
    assert!(matches!(
        dec.finish(&NoProgress).unwrap_err(),
        Error::ManifestMissing
    ));
    assert!(!fx.wd().join(".lock").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_lock_left_by_a_dead_process_is_taken_over() {
    let fx = Fixture::new(41, 0);
    std::fs::create_dir_all(fx.wd()).unwrap();
    std::fs::write(fx.wd().join(".lock"), "4000000000\n").unwrap();
    drop(fx.open());
}

#[test]
fn clean_removes_the_work_directory_only_after_a_verified_write() {
    let fx = Fixture::new(42, 0);
    fx.run(&[0, 1]);
    // Incomplete: nothing is removed.
    let e = fx.open_with(true).finish(&NoProgress).unwrap_err();
    assert!(matches!(e, Error::Incomplete(_)));
    assert!(fx.wd().join("index.json").exists());

    let mut dec = fx.open_with(true);
    feed(&mut dec, frames_of(&fx.frames[2]));
    let dr = dec.finish(&NoProgress).unwrap();
    assert!(dr.work_dir_removed);
    assert!(!fx.wd().exists());
    assert_eq!(std::fs::read(dr.path).unwrap(), fx.data);
}

#[test]
fn status_of_a_folder_without_progress_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let e = Decoder::work_dir_status(dir.path()).unwrap_err();
    assert!(matches!(e, Error::InvalidInput(_)), "{e:?}");
}
