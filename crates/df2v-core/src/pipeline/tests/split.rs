//! M8a: one file spread over several videos (SPEC §9.4).

use super::*;
use crate::manifest::VideoPlan;

fn file_names(er: &EncodeReport) -> Vec<String> {
    er.videos
        .iter()
        .map(|v| v.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn plans_of(frames: &Frames) -> Vec<VideoPlan> {
    let reader = MemoryReader::from_frames(frames_of(frames), 30.0).unwrap();
    inspect_with(
        Box::new(reader),
        &InspectOptions::default(),
        &NoProgress,
        &CancelToken::new(),
    )
    .unwrap()
    .manifest
    .expect("every video carries the manifest")
    .videos
}

fn split_opts(count: u16) -> EncodeOptions {
    EncodeOptions {
        split: SplitPolicy::Videos { count },
        ..grid_opts()
    }
}

/// Encode `data` into `count` in-memory videos.
fn encode_split(
    dir: &Path,
    data: &[u8],
    opts: &EncodeOptions,
) -> Result<(EncodeReport, Vec<Frames>)> {
    let input = write_input(dir, "report.bin", data);
    let opts = EncodeOptions {
        force: true,
        ..opts.clone()
    };
    encode_mem(&input, dir, &opts)
}

#[test]
fn three_videos_have_even_contiguous_ranges_and_the_full_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(21).bytes(30_000);
    let (er, frames) = encode_split(dir.path(), &data, &split_opts(3)).unwrap();
    assert_eq!(frames.len(), 3);
    assert_eq!(
        file_names(&er),
        [
            "report.df2v.01of03.mp4",
            "report.df2v.02of03.mp4",
            "report.df2v.03of03.mp4"
        ]
    );
    let reference = plans_of(&frames[0]);
    assert_eq!(reference.len(), 3);
    for f in &frames {
        assert_eq!(plans_of(f), reference, "every video carries the same plan");
    }
    // Contiguous, covering every packet, sizes differ by at most one.
    let mut next = 0u64;
    let mut sizes = Vec::new();
    for (i, v) in reference.iter().enumerate() {
        assert_eq!(usize::from(v.index), i);
        assert_eq!(u64::from(v.first_seq), next);
        assert!(v.last_seq >= v.first_seq);
        sizes.push(u64::from(v.last_seq) - u64::from(v.first_seq) + 1);
        next = u64::from(v.last_seq) + 1;
    }
    assert_eq!(next, er.packets);
    assert!(sizes.iter().max().unwrap() - sizes.iter().min().unwrap() <= 1);
    // Each video's frame records say which video they belong to.
    let r = inspect_with(
        Box::new(MemoryReader::from_frames(frames_of(&frames[1]), 30.0).unwrap()),
        &InspectOptions::default(),
        &NoProgress,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(r.video_index, Some(1));
    assert_eq!(
        r.packet_range,
        Some((reference[1].first_seq, reference[1].last_seq))
    );
}

#[test]
fn videos_decode_in_any_order() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(22).bytes(30_000);
    let (_er, frames) = encode_split(dir.path(), &data, &split_opts(3)).unwrap();
    for (n, order) in [[2, 1, 0], [1, 2, 0], [2, 0, 1], [0, 1, 2]]
        .into_iter()
        .enumerate()
    {
        let out = dir.path().join(format!("out{n}"));
        std::fs::create_dir(&out).unwrap();
        let mut dec = decoder(&out);
        for (k, &i) in order.iter().enumerate() {
            let st = feed(&mut dec, frames_of(&frames[i])).status;
            assert!(st.manifest_found);
            assert_eq!(st.videos_expected, Some(3));
            assert_eq!(st.videos_missing.len(), 2 - k, "order {order:?}");
        }
        let dr = dec.finish(&NoProgress).unwrap();
        assert_eq!(std::fs::read(dr.path).unwrap(), data, "order {order:?}");
    }
}

#[test]
fn a_missing_video_is_reported_and_the_file_does_not_finish() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(23).bytes(30_000);
    let (_er, frames) = encode_split(dir.path(), &data, &split_opts(3)).unwrap();
    let mut dec = decoder(&fresh_out(dir.path()));
    feed(&mut dec, frames_of(&frames[0]));
    let st = feed(&mut dec, frames_of(&frames[2])).status;
    assert_eq!(st.videos_seen, [0, 2]);
    assert_eq!(st.videos_missing, [1]);
    assert!(!st.complete);
    match dec.finish(&NoProgress) {
        Err(Error::Incomplete(s)) => assert_eq!(s.videos_missing, [1]),
        other => panic!("expected Incomplete, got {other:?}"),
    }
}

#[test]
fn survive_lost_videos_rebuilds_without_any_one_video() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(24).bytes(30_000);
    let opts = EncodeOptions {
        survive_lost_videos: 1,
        ..split_opts(3)
    };
    let (er, frames) = encode_split(dir.path(), &data, &opts).unwrap();
    let plain = encode_split(dir.path(), &data, &split_opts(3)).unwrap().0;
    assert!(
        er.repair_symbols > plain.repair_symbols,
        "repair must grow: {} vs {}",
        er.repair_symbols,
        plain.repair_symbols
    );
    for lost in 0..3 {
        let out = dir.path().join(format!("lost{lost}"));
        std::fs::create_dir(&out).unwrap();
        let mut dec = decoder(&out);
        for i in (0..3).filter(|&i| i != lost) {
            feed(&mut dec, frames_of(&frames[i]));
        }
        assert_eq!(dec.status().videos_missing, [lost as u16]);
        let dr = dec.finish(&NoProgress).unwrap();
        assert_eq!(std::fs::read(dr.path).unwrap(), data, "lost {lost}");
    }
}

#[test]
fn survive_lost_videos_needs_more_videos_than_lost() {
    let dir = tempfile::tempdir().unwrap();
    let opts = EncodeOptions {
        survive_lost_videos: 1,
        ..split_opts(1)
    };
    let e = encode_split(dir.path(), &Rng(25).bytes(3_000), &opts).unwrap_err();
    assert!(matches!(e, Error::InvalidInput(_)), "{e:?}");
}

#[test]
fn more_videos_than_packets_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let e = encode_split(dir.path(), &Rng(26).bytes(100), &split_opts(500)).unwrap_err();
    assert!(matches!(e, Error::InvalidInput(_)), "{e:?}");
    assert!(names(dir.path()).iter().all(|n| !n.ends_with(".mp4")));
}

#[test]
fn duration_and_size_limits_pick_the_video_count() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(27).bytes(60_000);
    let (one, _) = encode_split(dir.path(), &data, &grid_opts()).unwrap();
    assert_eq!(one.videos.len(), 1, "default 60 minutes holds a small file");
    let fps = f64::from(grid_opts().layout.fps);

    let by_duration = EncodeOptions {
        split: SplitPolicy::Limits {
            max_duration_secs: Some(1.0),
            max_size_bytes: None,
        },
        ..grid_opts()
    };
    let by_size = EncodeOptions {
        split: SplitPolicy::Limits {
            max_duration_secs: None,
            max_size_bytes: Some(estimated_bytes_per_sec(&grid_opts().layout) as u64),
        },
        ..grid_opts()
    };
    let (a, frames_a) = encode_split(dir.path(), &data, &by_duration).unwrap();
    let (b, _) = encode_split(dir.path(), &data, &by_size).unwrap();
    for er in [&a, &b] {
        assert!(er.videos.len() >= 2, "{} videos", er.videos.len());
        for v in &er.videos {
            assert!(v.duration_secs <= 1.0 + 1e-9, "{}", v.duration_secs);
            assert_eq!(v.frames as f64 / fps, v.duration_secs);
        }
    }
    // Smallest count: one fewer would not fit (the data alone is longer).
    let n = a.videos.len() as u64;
    let shorter: u64 = a.videos.iter().map(|v| v.pictures).sum();
    assert!(shorter > (n - 1) * 30 / 2, "limit not tight: {n} videos");
    // And the split set still decodes.
    let mut dec = decoder(&fresh_out(dir.path()));
    for f in frames_a.iter().rev() {
        feed(&mut dec, frames_of(f));
    }
    assert_eq!(
        std::fs::read(dec.finish(&NoProgress).unwrap().path).unwrap(),
        data
    );
}

#[test]
fn report_counts_the_frames_actually_written() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(28).bytes(30_000);
    let (er, frames) = encode_split(dir.path(), &data, &split_opts(3)).unwrap();
    for (v, f) in er.videos.iter().zip(&frames) {
        assert_eq!(v.frames, v.pictures * u64::from(er.layout.repeat));
        assert_eq!(frames_of(f).len() as u64, v.frames);
    }
}

#[test]
fn video_names_for_twelve_and_no_name() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(29).bytes(60_000);
    let (er, _) = encode_split(dir.path(), &data, &split_opts(12)).unwrap();
    let n = file_names(&er);
    assert_eq!(n.len(), 12);
    assert_eq!(n[0], "report.df2v.01of12.mp4");
    assert_eq!(n[11], "report.df2v.12of12.mp4");

    let dir = tempfile::tempdir().unwrap();
    let opts = EncodeOptions {
        no_name: true,
        ..split_opts(3)
    };
    let (er, _) = encode_split(dir.path(), &data, &opts).unwrap();
    let n = file_names(&er);
    for (i, name) in n.iter().enumerate() {
        assert_eq!(
            *name,
            format!("df2v-{}.df2v.{:02}of03.mp4", er.set_id, i + 1)
        );
        assert!(!name.contains("report"));
    }
}

#[test]
fn a_failed_split_encode_leaves_no_videos_behind() {
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(30).bytes(30_000);
    let input = write_input(dir.path(), "report.bin", &data);
    let out = fresh_out(dir.path());
    let mut made = 0;
    let mut factory = |path: &Path, _l: &LayoutParams| -> Result<Box<dyn VideoWriter>> {
        made += 1;
        if made == 3 {
            return Err(Error::InvalidInput("no third writer".into()));
        }
        std::fs::write(path, b"x").unwrap();
        Ok(Box::new(MemoryWriter::new()))
    };
    let r = encode_with(
        &input,
        &out,
        &split_opts(3),
        &mut factory,
        &NoProgress,
        &CancelToken::new(),
    );
    assert!(r.is_err());
    assert!(names(&out).is_empty(), "{:?}", names(&out));
}

#[test]
fn ffmpeg_split_round_trip_in_reverse_order() {
    if crate::video::ffmpeg::ffmpeg_available().is_none() {
        eprintln!("skipping ffmpeg_split_round_trip_in_reverse_order: ffmpeg not found");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = Rng(31).bytes(30_000);
    let input = write_input(dir.path(), "clip.bin", &data);
    let videos = dir.path().join("videos");
    std::fs::create_dir(&videos).unwrap();
    let opts = EncodeOptions {
        survive_lost_videos: 1,
        ..split_opts(3)
    };
    let er = encode(&input, &videos, &opts, &NoProgress, &CancelToken::new()).unwrap();
    assert_eq!(er.videos.len(), 3);
    assert_eq!(file_names(&er)[2], "clip.df2v.03of03.mp4");
    assert!(er.videos.iter().all(|v| v.bytes.unwrap() > 0));

    // All three, reversed.
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let mut dec = decoder(&out);
    for v in er.videos.iter().rev() {
        dec.add_video(&v.path, &NoProgress, &CancelToken::new())
            .unwrap();
    }
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), data);

    // One video missing: reported, and with K = 1 the file still rebuilds.
    let out = dir.path().join("out2");
    std::fs::create_dir(&out).unwrap();
    let mut dec = decoder(&out);
    for v in [&er.videos[2], &er.videos[0]] {
        dec.add_video(&v.path, &NoProgress, &CancelToken::new())
            .unwrap();
    }
    assert_eq!(dec.status().videos_missing, [1]);
    let dr = dec.finish(&NoProgress).unwrap();
    assert_eq!(std::fs::read(dr.path).unwrap(), data);
}
