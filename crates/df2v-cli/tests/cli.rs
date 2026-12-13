//! Runs the built `df2v` binary. Tests that need ffmpeg skip when it is absent.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn df2v(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_df2v"))
        .args(args)
        .output()
        .expect("run df2v")
}

fn code(o: &Output) -> i32 {
    o.status.code().expect("exit code")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn have_ffmpeg() -> bool {
    let ok = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("SKIP: ffmpeg is not installed");
    }
    ok
}

/// A fresh empty folder under cargo's test temp dir.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn help_and_version() {
    let o = df2v(&["--help"]);
    assert_eq!(code(&o), 0);
    let out = text(&o.stdout);
    for word in ["encode", "decode", "inspect", "--json"] {
        assert!(out.contains(word), "help lacks {word}");
    }
    assert_eq!(code(&df2v(&["encode", "--help"])), 0);
    assert_eq!(code(&df2v(&["--version"])), 0);
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(code(&df2v(&[])), 2);
    assert_eq!(code(&df2v(&["encode"])), 2);
    assert_eq!(code(&df2v(&["encode", "f", "--grid-levels", "3"])), 2);
    // Parsed fine but contradictory.
    let o = df2v(&["encode", "f", "--qr-version", "5"]);
    assert_eq!(code(&o), 2);
    assert!(text(&o.stderr).starts_with("error:"));
}

#[test]
fn status_of_a_folder_without_progress_fails_and_decode_needs_input() {
    let dir = scratch("status-empty");
    let o = df2v(&["status", "--work-dir", s(&dir)]);
    assert_eq!(code(&o), 1);
    assert!(text(&o.stderr).contains("not a df2v work directory"));
    // No videos and no work directory: a usage error. --clean needs a work dir.
    assert_eq!(code(&df2v(&["decode"])), 2);
    assert_eq!(code(&df2v(&["decode", "v.mp4", "--clean"])), 2);
    // A work directory and nothing in it: nothing to finish.
    let o = df2v(&["decode", "--work-dir", s(&dir.join("wd"))]);
    assert_eq!(code(&o), 1, "{}", text(&o.stderr));
}

#[test]
fn missing_input_is_a_general_error() {
    let dir = scratch("missing");
    let o = df2v(&["encode", s(&dir.join("nope.bin")), "-o", s(&dir)]);
    assert_eq!(code(&o), 1);
    assert!(text(&o.stderr).starts_with("error:"));
}

#[test]
fn round_trip_json_overwrite_and_truncated() {
    if !have_ffmpeg() {
        return;
    }
    let dir = scratch("flow");
    let input = dir.join("sample.bin");
    let data: Vec<u8> = (0..5000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(&input, &data).unwrap();
    let videos = dir.join("videos");

    // Encode with --json: stdout is one JSON document.
    let o = df2v(&[
        "--json",
        "encode",
        s(&input),
        "-o",
        s(&videos),
        "--codec",
        "grid",
        "--width",
        "640",
        "--height",
        "640",
        "--fps",
        "10",
    ]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).expect("JSON on stdout");
    let video = PathBuf::from(report["videos"][0]["path"].as_str().unwrap());
    assert!(video.exists());
    assert_eq!(report["file"]["size"], 5000);
    assert!(
        text(&o.stderr).contains("Set id:"),
        "human text goes to stderr"
    );

    // Existing video is protected without --force.
    let again = [
        "encode",
        s(&input),
        "-o",
        s(&videos),
        "--codec",
        "grid",
        "--width",
        "640",
        "--height",
        "640",
        "--fps",
        "10",
    ];
    assert_eq!(code(&df2v(&again)), 1);

    // Decode into a folder; compare bytes.
    let out_dir = dir.join("out");
    let o = df2v(&["decode", s(&video), "--out-dir", s(&out_dir)]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let human = text(&o.stdout);
    assert!(human.contains("SHA-256 verified"), "{human}");
    assert_eq!(std::fs::read(out_dir.join("sample.bin")).unwrap(), data);

    // Output exists: refuse without --force, allow with it.
    let o = df2v(&["decode", s(&video), "--out-dir", s(&out_dir)]);
    assert_eq!(code(&o), 1);
    assert!(text(&o.stderr).contains("error:"));
    let o = df2v(&[
        "--json",
        "decode",
        s(&video),
        "--out-dir",
        s(&out_dir),
        "--force",
        "--stats",
    ]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let rep: serde_json::Value = serde_json::from_slice(&o.stdout).expect("JSON on stdout");
    assert_eq!(rep["file"]["size"], 5000);
    assert_eq!(rep["metadata_restored"], true);

    // Explicit -o.
    let named = dir.join("sub").join("copy.bin");
    let o = df2v(&["decode", s(&video), "-o", s(&named), "-q"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert_eq!(std::fs::read(&named).unwrap(), data);

    // Inspect.
    let o = df2v(&["inspect", s(&video)]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let human = text(&o.stdout);
    assert!(
        human.contains("sample.bin") && human.contains("block grid"),
        "{human}"
    );
    let o = df2v(&["--json", "inspect", s(&video), "--frames", "all"]);
    assert_eq!(code(&o), 0);
    let rep: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rep["set_id"], report["set_id"]);

    // Truncated video (first frames only): incomplete, exit 3.
    let cut = dir.join("cut.mp4");
    let ff = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-i",
            s(&video),
            "-frames:v",
            "3",
            "-c",
            "copy",
            s(&cut),
        ])
        .output()
        .unwrap();
    assert!(ff.status.success(), "{}", text(&ff.stderr));
    let o = df2v(&["decode", s(&cut), "--out-dir", s(&dir.join("cut-out"))]);
    assert_eq!(code(&o), 3, "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("cannot be rebuilt"));
    assert!(!dir.join("cut-out").join("sample.bin").exists());
}

#[test]
fn decode_of_a_non_video_fails() {
    if !have_ffmpeg() {
        return;
    }
    let dir = scratch("notvideo");
    let f = dir.join("x.mp4");
    std::fs::write(&f, b"not a video").unwrap();
    let o = df2v(&["decode", s(&f), "--out-dir", s(&dir)]);
    assert_eq!(code(&o), 1);
}

/// F2 regression: a read-only (0444) input with a known mtime must decode
/// successfully for an ordinary user. Root bypasses permission checks and
/// would mask the original bug, so the test refuses to run as root.
#[cfg(unix)]
#[test]
fn read_only_input_round_trip_restores_metadata() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, UNIX_EPOCH};
    if !have_ffmpeg() {
        return;
    }
    let uid = String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout).unwrap();
    if uid.trim() == "0" {
        eprintln!("skipping: running as root would mask the permission bug");
        return;
    }
    let dir = scratch("readonly");
    let input = dir.join("ro.bin");
    let data: Vec<u8> = (0..3000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
        .collect();
    std::fs::write(&input, &data).unwrap();
    let mtime = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    std::fs::File::options()
        .write(true)
        .open(&input)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    std::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o444)).unwrap();
    let videos = dir.join("videos");
    let o = df2v(&[
        "--json",
        "encode",
        s(&input),
        "-o",
        s(&videos),
        "--codec",
        "grid",
        "--width",
        "640",
        "--height",
        "640",
        "--fps",
        "10",
    ]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let video = PathBuf::from(report["videos"][0]["path"].as_str().unwrap());

    let out_dir = dir.join("out");
    let o = df2v(&["--json", "decode", s(&video), "--out-dir", s(&out_dir)]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let rep: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rep["metadata_restored"], true);
    let out = out_dir.join("ro.bin");
    assert_eq!(std::fs::read(&out).unwrap(), data);
    let md = std::fs::metadata(&out).unwrap();
    assert_eq!(md.permissions().mode() & 0o777, 0o444);
    assert_eq!(md.modified().unwrap(), mtime);

    // Opt-out: fallback mode, report false.
    let out2 = dir.join("out2");
    let o = df2v(&[
        "--json",
        "decode",
        s(&video),
        "--out-dir",
        s(&out2),
        "--no-restore-metadata",
    ]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let rep: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rep["metadata_restored"], false);
    let md = std::fs::metadata(out2.join("ro.bin")).unwrap();
    assert_eq!(md.permissions().mode() & 0o777, 0o644);

    // --no-name: no stored metadata, fallback mode, report false.
    let videos3 = dir.join("videos3");
    let o = df2v(&[
        "--json",
        "encode",
        s(&input),
        "-o",
        s(&videos3),
        "--no-name",
        "--codec",
        "grid",
        "--width",
        "640",
        "--height",
        "640",
        "--fps",
        "10",
    ]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let report: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let video3 = PathBuf::from(report["videos"][0]["path"].as_str().unwrap());
    let out3 = dir.join("out3");
    let o = df2v(&["--json", "decode", s(&video3), "--out-dir", s(&out3)]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let rep: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rep["metadata_restored"], false);
    let p = rep["path"].as_str().unwrap();
    assert_eq!(std::fs::read(p).unwrap(), data);
    assert_eq!(
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
        0o644
    );
}

#[test]
fn failed_forced_encode_keeps_the_existing_video() {
    let dir = scratch("force-invalid");
    let input = dir.join("sample.bin");
    std::fs::write(&input, vec![7u8; 3000]).unwrap();
    let videos = dir.join("videos");
    std::fs::create_dir_all(&videos).unwrap();
    let existing = videos.join("sample.df2v.mp4");
    std::fs::write(&existing, b"precious original video").unwrap();

    let o = df2v(&[
        "encode",
        s(&input),
        "-o",
        s(&videos),
        "--force",
        "--width",
        "641",
        "--height",
        "640",
    ]);
    assert_ne!(code(&o), 0, "odd width must fail");
    assert_eq!(
        std::fs::read(&existing).unwrap(),
        b"precious original video"
    );
    let left: Vec<_> = std::fs::read_dir(&videos).unwrap().collect();
    assert_eq!(left.len(), 1, "no staging leftovers: {left:?}");
}

/// F3: a QR sweep fits tiles per candidate like a direct simulation does.
/// Version 35 at 6 px makes 990 px tiles, which need one column at 1080p.
#[test]
fn qr_sweep_selects_candidate_the_old_layout_rejected() {
    if !have_ffmpeg() {
        return;
    }
    let dir = scratch("sweep-layout");
    let input = dir.join("in.bin");
    let data: Vec<u8> = (0..3000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
        .collect();
    std::fs::write(&input, &data).unwrap();
    let common = [
        "--fps",
        "10",
        "--lead-in",
        "0.2",
        "--lead-out",
        "0.2",
        "--manifest-interval",
        "1",
        "--profile",
        "clean",
        "--codec",
        "qr",
    ];

    let mut direct = vec!["--json", "simulate", s(&input)];
    direct.extend(["--qr-version", "35", "--module-px", "6"]);
    direct.extend(common);
    let o = df2v(&direct);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let d: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(d["encode"]["layout"]["tiles"], serde_json::json!([1, 1]));

    // Sweep two candidates: 35/6 px (1 column) and 20/6 px (smaller tiles).
    let mut sweep = vec!["--json", "simulate", s(&input), "--sweep"];
    sweep.extend(["--sweep-qr-version", "35,20", "--sweep-module-px", "6"]);
    sweep.extend(common);
    let o = df2v(&sweep);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let r: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["success"], true, "{row}");
    }
    let tiles_of = |v: u64| {
        rows.iter()
            .find(|row| row["settings"]["codec"]["Qr"]["version"] == v)
            .map(|row| row["tiles"].clone())
            .unwrap()
    };
    assert_eq!(tiles_of(35), d["encode"]["layout"]["tiles"]);
    assert_eq!(tiles_of(35), serde_json::json!([1, 1]));
    // 630 px tiles: smaller than v35's, so three columns fit.
    assert_eq!(tiles_of(20), serde_json::json!([3, 1]));
    let ranked = r["ranked"].as_array().unwrap();
    assert_eq!(ranked.len(), 2);
    assert!(
        ranked
            .iter()
            .any(|x| x["settings"]["codec"]["Qr"]["version"] == 35)
    );
    assert_eq!(
        ranked
            .iter()
            .find(|x| x["settings"]["codec"]["Qr"]["version"] == 35)
            .unwrap()["payload_bytes_per_sec"],
        d["encode"]["payload_bytes_per_sec"]
    );

    // Human output names the resolved layout and the selected candidate.
    let mut human = vec!["simulate", s(&input), "--sweep", "-v"];
    human.extend(["--sweep-qr-version", "35", "--sweep-module-px", "6"]);
    human.extend(common);
    let o = df2v(&human);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let err = text(&o.stdout) + &text(&o.stderr);
    assert!(
        err.contains("Settings that survived every profile"),
        "{err}"
    );
    assert!(
        err.contains("qr v35 M m6 x2") && err.contains("1x1"),
        "{err}"
    );
}

// ---- V1: cancellation exits 130 while a child process is blocked ----

#[cfg(unix)]
mod cancellation {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Stdio};
    use std::time::{Duration, Instant};

    const LIMIT: Duration = Duration::from_secs(30);

    /// Fake ffmpeg/ffprobe whose child announces its pid and then hangs
    /// (never reading stdin, after emitting `frame_len` bytes of video).
    struct Fake {
        dir: PathBuf,
        pidfile: PathBuf,
    }

    impl Fake {
        fn new(name: &str, frame_len: usize) -> Fake {
            let dir = scratch(name);
            let pidfile = dir.join("child.pid");
            let ffmpeg = format!(
                "#!/bin/sh\ncase \"$2\" in -version) echo 'ffmpeg version 4.4.0 fake'; exit 0;; esac\n\
                 echo $$ > '{}'\nhead -c {frame_len} /dev/zero\nexec sleep 600\n",
                pidfile.display()
            );
            let probe = "#!/bin/sh\ncase \"$2\" in -version) echo 'ffprobe version 4.4.0 fake'; exit 0;; esac\n\
                 echo '{\"streams\":[{\"width\":640,\"height\":640,\"avg_frame_rate\":\"30/1\",\"nb_frames\":\"1000\"}]}'\n";
            for (n, t) in [("ffmpeg", ffmpeg.as_str()), ("ffprobe", probe)] {
                let p = dir.join(n);
                std::fs::write(&p, t).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            // A concurrent fork may briefly hold a script open for writing
            // ("text file busy"); wait until both tools can run.
            for n in ["ffmpeg", "ffprobe"] {
                let t = Instant::now();
                while Command::new(dir.join(n))
                    .args(["-hide_banner", "-version"])
                    .output()
                    .is_err()
                {
                    assert!(t.elapsed() < LIMIT, "{n} fixture cannot run");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Fake { dir, pidfile }
        }

        fn ffmpeg(&self) -> PathBuf {
            self.dir.join("ffmpeg")
        }

        fn pid(&self) -> Option<u32> {
            std::fs::read_to_string(&self.pidfile)
                .ok()?
                .trim()
                .parse()
                .ok()
        }

        fn wait_started(&self) -> u32 {
            let t = Instant::now();
            while t.elapsed() < LIMIT {
                if let Some(p) = self.pid() {
                    return p;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("fake ffmpeg child never started");
        }

        fn alive(pid: u32) -> bool {
            Path::new(&format!("/proc/{pid}")).exists()
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            if let Some(pid) = self.pid()
                && Fake::alive(pid)
            {
                let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
            }
        }
    }

    /// Send one SIGINT (the equivalent of a single Ctrl-C) once the fake
    /// child runs; return the exit code and stderr. Kills `df2v` if it does
    /// not exit in time.
    fn interrupt_once(fake: &Fake, mut child: Child) -> (i32, String) {
        let pid = fake.wait_started();
        std::thread::sleep(Duration::from_millis(200));
        let st = Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(st.success());
        let t = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if t.elapsed() > LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                panic!("df2v did not exit after one SIGINT");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut err = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
        let t = Instant::now();
        while Fake::alive(pid) {
            assert!(t.elapsed() < LIMIT, "fixture child {pid} not reaped");
            std::thread::sleep(Duration::from_millis(5));
        }
        (status.code().expect("exit code"), err)
    }

    fn spawn(args: &[&str]) -> Child {
        Command::new(env!("CARGO_BIN_EXE_df2v"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn df2v")
    }

    #[test]
    fn encode_interrupted_exits_130_and_keeps_existing_video() {
        let fake = Fake::new("cancel-encode", 0);
        let input = fake.dir.join("sample.bin");
        std::fs::write(&input, vec![7u8; 3000]).unwrap();
        let out = fake.dir.join("videos");
        std::fs::create_dir_all(&out).unwrap();
        let dest = out.join("sample.df2v.mp4");
        std::fs::write(&dest, b"old video bytes").unwrap();
        let child = spawn(&[
            "--ffmpeg",
            s(&fake.ffmpeg()),
            "encode",
            s(&input),
            "-o",
            s(&out),
            "--force",
            "--codec",
            "grid",
            "--width",
            "640",
            "--height",
            "640",
        ]);
        let (code, err) = interrupt_once(&fake, child);
        assert_eq!(code, 130, "{err}");
        assert!(err.contains("cancelled"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"old video bytes");
        let left: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["sample.df2v.mp4"], "partial files left behind");
    }

    #[test]
    fn decode_interrupted_exits_130_and_writes_nothing() {
        let fake = Fake::new("cancel-decode", 640 * 640);
        let video = fake.dir.join("in.mp4");
        std::fs::write(&video, b"x").unwrap();
        let out = fake.dir.join("decoded");
        std::fs::create_dir_all(&out).unwrap();
        let child = spawn(&[
            "--ffmpeg",
            s(&fake.ffmpeg()),
            "decode",
            s(&video),
            "-o",
            s(&out.join("restored.bin")),
        ]);
        let (code, err) = interrupt_once(&fake, child);
        assert_eq!(code, 130, "{err}");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    }
}

fn encode_split_json(dir: &Path, input: &Path, extra: &[&str]) -> (Output, serde_json::Value) {
    let mut args = vec![
        "--json",
        "encode",
        s(input),
        "-o",
        s(dir),
        "--codec",
        "grid",
        "--width",
        "640",
        "--height",
        "640",
        "--fps",
        "10",
    ];
    args.extend_from_slice(extra);
    let o = df2v(&args);
    let report = serde_json::from_slice(&o.stdout).unwrap_or(serde_json::Value::Null);
    (o, report)
}

#[test]
fn videos_conflicting_with_limits_is_a_usage_error() {
    for extra in [["--max-size", "1G"], ["--max-duration", "10m"]] {
        let o = df2v(&["encode", "f", "--videos", "2", extra[0], extra[1]]);
        assert_eq!(code(&o), 2, "{extra:?}");
    }
}

#[test]
fn split_encode_decodes_in_reverse_and_reports_a_missing_video() {
    if !have_ffmpeg() {
        return;
    }
    let dir = scratch("split");
    let input = dir.join("big.bin");
    let data: Vec<u8> = (0..20_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
        .collect();
    std::fs::write(&input, &data).unwrap();

    // Three videos with --survive-lost-videos 1.
    let videos = dir.join("videos");
    let (o, report) = encode_split_json(
        &videos,
        &input,
        &["--videos", "3", "--survive-lost-videos", "1"],
    );
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let paths: Vec<PathBuf> = report["videos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| PathBuf::from(v["path"].as_str().unwrap()))
        .collect();
    assert_eq!(paths.len(), 3);
    let names: Vec<_> = paths
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "big.df2v.01of03.mp4",
            "big.df2v.02of03.mp4",
            "big.df2v.03of03.mp4"
        ]
    );

    // All three, reversed.
    let out = dir.join("out");
    let o = df2v(&[
        "decode",
        s(&paths[2]),
        s(&paths[1]),
        s(&paths[0]),
        "--out-dir",
        s(&out),
    ]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert_eq!(std::fs::read(out.join("big.bin")).unwrap(), data);

    // Middle video missing: K = 1 still rebuilds.
    let out2 = dir.join("out2");
    let o = df2v(&["decode", s(&paths[2]), s(&paths[0]), "--out-dir", s(&out2)]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert_eq!(std::fs::read(out2.join("big.bin")).unwrap(), data);

    // Without --survive-lost-videos a missing video means exit 3.
    let plain = dir.join("plain");
    let (o, report) = encode_split_json(&plain, &input, &["--videos", "3"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let p: Vec<String> = report["videos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["path"].as_str().unwrap().to_string())
        .collect();
    let out3 = dir.join("out3");
    let o = df2v(&["decode", &p[0], &p[2], "--out-dir", s(&out3)]);
    assert_eq!(code(&o), 3, "{}", text(&o.stderr));
    assert!(
        text(&o.stderr).contains("Missing videos"),
        "{}",
        text(&o.stderr)
    );
    assert!(!out3.join("big.bin").exists());
}

#[test]
fn work_dir_decodes_over_several_runs_and_status_reports() {
    if !have_ffmpeg() {
        return;
    }
    let dir = scratch("workdir");
    let input = dir.join("big.bin");
    let data: Vec<u8> = (0..20_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
        .collect();
    std::fs::write(&input, &data).unwrap();
    let (o, report) = encode_split_json(&dir.join("videos"), &input, &["--videos", "3"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let p: Vec<String> = report["videos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["path"].as_str().unwrap().to_string())
        .collect();
    let wd = dir.join("wd");
    let out = dir.join("out");

    // Run 1: the last video only. Incomplete: exit 3, work directory written.
    let o = df2v(&["decode", &p[2], "--work-dir", s(&wd), "--out-dir", s(&out)]);
    assert_eq!(code(&o), 3, "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("Missing videos (by number): 1, 2"));
    assert!(!out.join("big.bin").exists());

    // Status (JSON) needs no ffmpeg and reads DecodeStatus-shaped fields.
    let o = df2v(&["--json", "status", "--work-dir", s(&wd)]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let st: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(st["manifest_found"], true);
    assert_eq!(st["videos_expected"], 3);
    assert_eq!(st["videos_seen"], serde_json::json!([2]));
    assert_eq!(st["videos_missing"], serde_json::json!([0, 1]));
    assert_eq!(st["complete"], false);
    assert!(st["set_id"].as_str().unwrap().len() == 16);
    assert!(st["fec"]["blocks"][0]["needed"].as_u64().unwrap() > 0);
    assert!(st["stats"]["packets_unique"].as_u64().unwrap() > 0);
    let o = df2v(&["status", "--work-dir", s(&wd)]);
    assert_eq!(code(&o), 0);
    let human = text(&o.stdout);
    assert!(human.contains("Videos: 1 of 3 seen"), "{human}");
    assert!(
        human.contains("Missing videos (by number): 1, 2"),
        "{human}"
    );
    assert!(human.contains("cannot be rebuilt yet"), "{human}");

    // Run 2: the first video. Still incomplete. A repeat is harmless.
    let o = df2v(&[
        "decode",
        &p[0],
        &p[0],
        "--work-dir",
        s(&wd),
        "--out-dir",
        s(&out),
    ]);
    assert_eq!(code(&o), 3, "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("Missing videos (by number): 2"));

    // Run 3: the middle video completes the set; the work directory stays.
    let o = df2v(&["decode", &p[1], "--work-dir", s(&wd), "--out-dir", s(&out)]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert_eq!(std::fs::read(out.join("big.bin")).unwrap(), data);
    assert!(wd.join("index.json").exists());
    assert!(!wd.join(".lock").exists());

    // Finish again from the work directory alone, no video, with --clean.
    let out2 = dir.join("out2");
    let o = df2v(&[
        "decode",
        "--work-dir",
        s(&wd),
        "--out-dir",
        s(&out2),
        "--clean",
    ]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert_eq!(std::fs::read(out2.join("big.bin")).unwrap(), data);
    assert!(!wd.exists(), "--clean removes the work directory");

    // A work directory from one set refuses videos of another.
    let other = dir.join("other.bin");
    std::fs::write(&other, &data[..9_000]).unwrap();
    let (o, r2) = encode_split_json(&dir.join("videos2"), &other, &["--videos", "2"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let q = r2["videos"][0]["path"].as_str().unwrap().to_string();
    let wd2 = dir.join("wd2");
    let o = df2v(&[
        "decode",
        &p[0],
        "--work-dir",
        s(&wd2),
        "--out-dir",
        s(&dir.join("o3")),
    ]);
    assert_eq!(code(&o), 3);
    let o = df2v(&[
        "decode",
        &q,
        "--work-dir",
        s(&wd2),
        "--out-dir",
        s(&dir.join("o3")),
    ]);
    assert_eq!(code(&o), 1);
    assert!(
        text(&o.stderr).contains("different set"),
        "{}",
        text(&o.stderr)
    );
}
