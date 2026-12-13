//! Test support for cancellation tests: a fake `ffmpeg`/`ffprobe` pair (shell
//! scripts) whose child process blocks, plus bounded-run helpers so a broken
//! implementation fails a test instead of hanging CI. Unix only.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::ffmpeg::FfmpegConfig;
use crate::progress::CancelToken;

/// What the fake ffmpeg does after announcing its pid.
#[derive(Clone, Copy)]
pub enum Behavior {
    /// Never reads stdin or writes stdout: pipe writes fill the buffer and
    /// block. Also serves as a transcode that never finishes.
    Hang,
    /// Writes one `frame_len`-byte frame to stdout, then hangs.
    OneFrameThenHang { frame_len: usize },
}

/// A fake ffmpeg + ffprobe in a temp dir. Dropping it kills the fixture
/// child (if still alive) so a failing test never leaves a process behind.
pub struct FakeFfmpeg {
    pub dir: tempfile::TempDir,
    pub ffmpeg: PathBuf,
    pidfile: PathBuf,
}

impl FakeFfmpeg {
    pub fn new(behavior: Behavior, width: u32, height: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("child.pid");
        let ffmpeg = dir.path().join("ffmpeg");
        let ffprobe = dir.path().join("ffprobe");
        let body = match behavior {
            Behavior::Hang => "exec sleep 600".to_string(),
            Behavior::OneFrameThenHang { frame_len } => {
                format!("head -c {frame_len} /dev/zero\nexec sleep 600")
            }
        };
        let ffmpeg_script = format!(
            "#!/bin/sh\ncase \"$2\" in -version) echo 'ffmpeg version 4.4.0 fake'; exit 0;; esac\n\
             echo $$ > '{}'\n{body}\n",
            pidfile.display()
        );
        let probe_script = format!(
            "#!/bin/sh\ncase \"$2\" in -version) echo 'ffprobe version 4.4.0 fake'; exit 0;; esac\n\
             echo '{{\"streams\":[{{\"width\":{width},\"height\":{height},\
             \"avg_frame_rate\":\"30/1\",\"nb_frames\":\"1000\"}}]}}'\n"
        );
        for (path, text) in [(&ffmpeg, ffmpeg_script), (&ffprobe, probe_script)] {
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fake = FakeFfmpeg {
            dir,
            ffmpeg,
            pidfile,
        };
        // Another test thread forking while we wrote can briefly hold the
        // script open for writing ("text file busy"); wait it out.
        let start = Instant::now();
        while let Err(e) = FfmpegConfig::from_ffmpeg_path(&fake.ffmpeg) {
            assert!(start.elapsed() < Duration::from_secs(10), "{e}");
            std::thread::sleep(Duration::from_millis(5));
        }
        fake
    }

    pub fn config(&self) -> FfmpegConfig {
        FfmpegConfig::from_ffmpeg_path(&self.ffmpeg).expect("fake ffmpeg is usable")
    }

    /// Pid of the fixture child once it has started.
    pub fn pid(&self) -> Option<u32> {
        std::fs::read_to_string(&self.pidfile)
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// Wait (bounded) until the fixture child has started; panics otherwise.
    pub fn wait_started(&self) -> u32 {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            if let Some(p) = self.pid() {
                return p;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("fake ffmpeg child never started");
    }

    /// Panics unless the fixture child is gone from the process table
    /// (killed *and* reaped: a zombie would still have a `/proc` entry).
    pub fn assert_reaped(&self) {
        let pid = self.pid().expect("child had started");
        let start = Instant::now();
        while Path::new(&format!("/proc/{pid}")).exists() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "child {pid} is still alive or an unreaped zombie"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for FakeFfmpeg {
    fn drop(&mut self) {
        if let Some(pid) = self.pid() {
            kill9(pid);
        }
    }
}

/// SIGKILL `pid` if it still exists (quietly).
fn kill9(pid: u32) {
    if Path::new(&format!("/proc/{pid}")).exists() {
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Run `work` on a scoped thread while `trigger` runs on the caller's thread
/// (typically: wait until work started, then cancel). If `work` has not
/// finished `limit` after `trigger` returned, kill the fixture child to
/// unblock it, then fail the test.
pub fn run_bounded<T: Send>(
    limit: Duration,
    fake: Option<&FakeFfmpeg>,
    trigger: impl FnOnce(),
    work: impl FnOnce() -> T + Send,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        let h = s.spawn(move || {
            let r = work();
            let _ = tx.send(());
            r
        });
        trigger();
        if rx.recv_timeout(limit).is_err() {
            if let Some(f) = fake
                && let Some(pid) = f.pid()
            {
                kill9(pid);
            }
            let _ = h.join();
            panic!("operation did not honor cancellation within {limit:?}");
        }
        h.join().expect("worker panicked")
    })
}

/// Cancel `token` shortly after the fixture child started (so the operation
/// is blocked on its pipe or wait by then).
pub fn cancel_when_started(fake: &FakeFfmpeg, token: &CancelToken) {
    fake.wait_started();
    std::thread::sleep(Duration::from_millis(150));
    token.cancel();
}
