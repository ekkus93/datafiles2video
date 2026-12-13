//! ffmpeg/ffprobe-based video writer and reader (SPEC §10.1–10.3).
//!
//! All arguments are compatible with ffmpeg 4.4 (`-vsync`, not `-fps_mode`).
//! Child processes get their stderr drained on a background thread into a
//! bounded tail buffer, and are killed and reaped if dropped unfinished.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use image::GrayImage;

use super::{VideoInfo, VideoReader, VideoWriter};
use crate::progress::CancelToken;
use crate::{Error, Result};

/// How much of ffmpeg's stderr is kept for error messages.
const STDERR_TAIL_BYTES: usize = 4096;
/// Oldest ffmpeg major version accepted.
const MIN_MAJOR_VERSION: u32 = 4;
/// Arguments common to every ffmpeg run.
const COMMON_ARGS: [&str; 3] = ["-hide_banner", "-loglevel", "error"];

// ---------------------------------------------------------------------------
// Discovery (SPEC §10.1)
// ---------------------------------------------------------------------------

/// Parsed `ffmpeg -version` banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegVersion {
    /// First line of the banner, e.g. `ffmpeg version 4.4.2-0ubuntu0...`.
    pub text: String,
    /// Major version, if the banner has a numeric version (git builds don't).
    pub major: Option<u32>,
    /// Minor version, if present.
    pub minor: Option<u32>,
}

impl FfmpegVersion {
    /// Parse the first line of an `ffmpeg -version` / `ffprobe -version`
    /// output.
    pub fn parse(output: &str) -> Self {
        let text = output.lines().next().unwrap_or("").trim().to_string();
        let mut words = text.split_whitespace();
        let token = words
            .by_ref()
            .skip_while(|w| *w != "version")
            .nth(1)
            .unwrap_or("");
        let token = token.trim_start_matches(['n', 'N', 'v']);
        let mut nums = token.split(|c: char| !c.is_ascii_digit()).map(str::parse);
        let major = nums.next().and_then(|r| r.ok());
        let minor = if major.is_some() {
            nums.next().and_then(|r| r.ok())
        } else {
            None
        };
        FfmpegVersion { text, major, minor }
    }
}

/// Locations and version of the ffmpeg and ffprobe executables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegConfig {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    /// Version of `ffmpeg`.
    pub version: FfmpegVersion,
}

impl FfmpegConfig {
    /// Find ffmpeg and ffprobe: `override_path` (path to ffmpeg, or to a
    /// directory holding both), else env `DF2V_FFMPEG` (same meaning), else
    /// `PATH`. ffprobe is expected next to an explicit ffmpeg path.
    pub fn discover(override_path: Option<&Path>) -> Result<Self> {
        if let Some(p) = override_path {
            return Self::from_ffmpeg_path(p);
        }
        match std::env::var_os("DF2V_FFMPEG") {
            Some(v) if !v.is_empty() => Self::from_ffmpeg_path(Path::new(&v)),
            _ => Self::probe("ffmpeg".into(), "ffprobe".into()),
        }
    }

    /// Use `ffmpeg` (a file path, a bare command name, or a directory
    /// containing both tools) with ffprobe next to it.
    pub fn from_ffmpeg_path(ffmpeg: &Path) -> Result<Self> {
        if ffmpeg.is_dir() {
            return Self::probe(
                ffmpeg.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX)),
                ffmpeg.join(format!("ffprobe{}", std::env::consts::EXE_SUFFIX)),
            );
        }
        let probe_name = format!("ffprobe{}", std::env::consts::EXE_SUFFIX);
        let ffprobe = match ffmpeg.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.join(probe_name),
            _ => PathBuf::from(probe_name),
        };
        Self::probe(ffmpeg.to_path_buf(), ffprobe)
    }

    fn probe(ffmpeg: PathBuf, ffprobe: PathBuf) -> Result<Self> {
        let version = run_version(&ffmpeg)?;
        run_version(&ffprobe)?;
        if let Some(major) = version.major
            && major < MIN_MAJOR_VERSION
        {
            return Err(Error::FfmpegNotFound(format!(
                "{} is too old ({}); ffmpeg {MIN_MAJOR_VERSION} or newer is required",
                ffmpeg.display(),
                version.text
            )));
        }
        Ok(FfmpegConfig {
            ffmpeg,
            ffprobe,
            version,
        })
    }
}

fn not_found_hint(tool: &Path, why: &str) -> Error {
    Error::FfmpegNotFound(format!(
        "could not run '{}' ({why}); install ffmpeg and ffprobe, or point to ffmpeg with --ffmpeg or the DF2V_FFMPEG environment variable",
        tool.display()
    ))
}

fn run_version(tool: &Path) -> Result<FfmpegVersion> {
    let out = Command::new(tool)
        .args(["-hide_banner", "-version"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| not_found_hint(tool, &e.to_string()))?;
    if !out.status.success() {
        return Err(not_found_hint(tool, &format!("exit status {}", out.status)));
    }
    Ok(FfmpegVersion::parse(&String::from_utf8_lossy(&out.stdout)))
}

/// Test support: discover ffmpeg, or print a clear skip message to stderr and
/// return `None`. ffmpeg-dependent tests start with
/// `let Some(cfg) = ffmpeg_available() else { return };`.
pub fn ffmpeg_available() -> Option<FfmpegConfig> {
    match FfmpegConfig::discover(None) {
        Ok(cfg) => Some(cfg),
        Err(e) => {
            eprintln!("SKIPPED: ffmpeg not available ({e})");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Child process plumbing
// ---------------------------------------------------------------------------

/// Background reader that keeps the last `STDERR_TAIL_BYTES` of a stream.
struct StderrTail {
    buf: Arc<Mutex<Vec<u8>>>,
    handle: Option<JoinHandle<()>>,
}

impl StderrTail {
    fn spawn(mut stream: impl Read + Send + 'static) -> Self {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&buf);
        let handle = thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut b = shared.lock().unwrap_or_else(|e| e.into_inner());
                        b.extend_from_slice(&chunk[..n]);
                        if b.len() > STDERR_TAIL_BYTES {
                            let excess = b.len() - STDERR_TAIL_BYTES;
                            b.drain(..excess);
                        }
                    }
                }
            }
        });
        StderrTail {
            buf,
            handle: Some(handle),
        }
    }

    /// Wait for the stream to end (the process must have exited) and return
    /// the tail as text.
    fn collect(&mut self) -> String {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let b = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&b).trim().to_string()
    }
}

/// Owns a child process; kills and reaps it on drop unless it was waited for.
///
/// The child sits behind a mutex that is only ever held for a single
/// non-blocking call, so a cancellation watchdog can kill it while another
/// thread is blocked reading or writing one of its pipes (the pipe then
/// breaks and the blocked call returns).
struct ChildGuard {
    child: Arc<Mutex<Child>>,
    stderr: StderrTail,
    reaped: bool,
    watchdog: Option<Watchdog>,
}

/// Kills a child as soon as a cancel token fires. Stops when dropped.
struct Watchdog {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(|e| e.into_inner())
}

impl ChildGuard {
    fn spawn(
        cmd: &mut Command,
        tool: &Path,
    ) -> Result<(Self, Option<ChildStdin>, Option<ChildStdout>)> {
        cmd.stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                not_found_hint(tool, &e.to_string())
            } else {
                Error::Io(e)
            }
        })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = StderrTail::spawn(child.stderr.take().expect("stderr was piped"));
        Ok((
            ChildGuard {
                child: Arc::new(Mutex::new(child)),
                stderr,
                reaped: false,
                watchdog: None,
            },
            stdin,
            stdout,
        ))
    }

    /// Kill the child as soon as `cancel` fires, even while another thread
    /// is blocked on one of its pipes. Replaces any earlier watchdog.
    fn watch(&mut self, cancel: &CancelToken) {
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, child, cancel) = (Arc::clone(&stop), Arc::clone(&self.child), cancel.clone());
        let handle = thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                if cancel.is_cancelled() {
                    let _ = lock(&child).kill();
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        self.watchdog = Some(Watchdog {
            stop,
            handle: Some(handle),
        });
    }

    fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        let status = lock(&self.child).try_wait()?;
        if status.is_some() {
            self.reaped = true;
        }
        Ok(status)
    }

    /// Wait for exit, polling up to `limit`, then kill.
    fn wait_or_kill(&mut self, limit: Duration) -> Result<ExitStatus> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            if start.elapsed() >= limit {
                let _ = lock(&self.child).kill();
                return self.wait();
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait for exit (no timeout). Polls, so a watchdog can kill the child
    /// meanwhile.
    fn wait(&mut self) -> Result<ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Build an `FfmpegFailed` error after the process has failed or is about
    /// to be abandoned: give it a moment to exit, kill it, collect stderr.
    fn failure(&mut self, message: impl Into<String>) -> Error {
        let message = message.into();
        let message = match self.wait_or_kill(Duration::from_secs(2)) {
            Ok(status) => format!("{message} ({status})"),
            Err(_) => message,
        };
        Error::FfmpegFailed {
            message,
            stderr_tail: self.stderr.collect(),
        }
    }

    /// Check a finished process's exit status.
    fn check(&mut self, status: ExitStatus, what: &str) -> Result<()> {
        let tail = self.stderr.collect();
        if status.success() {
            Ok(())
        } else {
            Err(Error::FfmpegFailed {
                message: format!("{what} exited with {status}"),
                stderr_tail: tail,
            })
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let mut child = lock(&self.child);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// Generic runs (also used by the simulation milestone)
// ---------------------------------------------------------------------------

/// Run ffmpeg with `args` (after `-hide_banner -loglevel error -nostdin -y`)
/// until it exits. Fails with `FfmpegFailed` (carrying the stderr tail) on a
/// nonzero exit, or `Cancelled` if `cancel` fires (the process is killed).
pub fn run_ffmpeg<I, S>(cfg: &FfmpegConfig, args: I, cancel: &CancelToken) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new(&cfg.ffmpeg);
    cmd.args(COMMON_ARGS)
        .args(["-nostdin", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    let (mut guard, _, _) = ChildGuard::spawn(&mut cmd, &cfg.ffmpeg)?;
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled); // guard kills and reaps
        }
        if let Some(status) = guard.try_wait()? {
            return guard.check(status, "ffmpeg");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Transcode `input` to `output`: `ffmpeg ... -i input <output_args> output`.
/// The simulation profiles (SPEC §11.2) pass codec, bitrate and filter
/// options as `output_args`.
pub fn transcode<S: AsRef<OsStr>>(
    cfg: &FfmpegConfig,
    input: &Path,
    output: &Path,
    output_args: &[S],
    cancel: &CancelToken,
) -> Result<()> {
    let mut args: Vec<OsString> = vec!["-i".into(), input.into()];
    args.extend(output_args.iter().map(|a| a.as_ref().to_os_string()));
    args.push(output.into());
    run_ffmpeg(cfg, args, cancel)
}

// ---------------------------------------------------------------------------
// Writer (SPEC §10.2)
// ---------------------------------------------------------------------------

/// H.264 encoder settings (SPEC §10.2).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct X264Settings {
    /// Constant rate factor, 0..=51. Default 16.
    pub crf: u8,
    /// x264 preset name. Default `medium`.
    pub preset: String,
    /// Keyframe interval in frames; `None` means half the frame rate.
    pub keyint: Option<u32>,
}

impl Default for X264Settings {
    fn default() -> Self {
        X264Settings {
            crf: 16,
            preset: "medium".into(),
            keyint: None,
        }
    }
}

/// Encodes grayscale frames into an H.264 MP4 through an ffmpeg child
/// process. Call `finish`; dropping kills ffmpeg and leaves a partial file.
///
/// An existing output file is overwritten (`-y`); the caller decides about
/// overwrite policy (SPEC §13.4).
pub struct FfmpegWriter {
    // Field order matters: stdin closes before the guard kills the child.
    stdin: Option<ChildStdin>,
    guard: ChildGuard,
    width: u32,
    height: u32,
    cancel: Option<CancelToken>,
}

impl FfmpegWriter {
    /// Start ffmpeg writing `width × height` frames at `fps` to `out`.
    /// Width and height must be even (`yuv420p`).
    ///
    /// Command line:
    /// Check the settings `create` would reject, without launching ffmpeg.
    pub fn validate_settings(
        width: u32,
        height: u32,
        fps: u32,
        settings: &X264Settings,
    ) -> Result<()> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(Error::InvalidInput(format!(
                "video size {width}x{height} must be even and non-zero"
            )));
        }
        if fps == 0 {
            return Err(Error::InvalidInput("fps must be non-zero".into()));
        }
        if settings.crf > 51 {
            return Err(Error::InvalidInput("crf must be 0..=51".into()));
        }
        if settings.preset.is_empty() {
            return Err(Error::InvalidInput("x264 preset is empty".into()));
        }
        Ok(())
    }

    /// `ffmpeg -hide_banner -loglevel error -y -f rawvideo -pix_fmt gray
    /// -s WxH -r FPS -i - -c:v libx264 -preset P -crf C -pix_fmt yuv420p
    /// -g G -bf 2 -movflags +faststart out`
    pub fn create(
        cfg: &FfmpegConfig,
        out: &Path,
        width: u32,
        height: u32,
        fps: u32,
        settings: &X264Settings,
    ) -> Result<Self> {
        Self::validate_settings(width, height, fps, settings)?;
        let keyint = settings.keyint.unwrap_or((fps / 2).max(1));
        let mut cmd = Command::new(&cfg.ffmpeg);
        cmd.args(COMMON_ARGS)
            .arg("-y")
            .args(["-f", "rawvideo", "-pix_fmt", "gray"])
            .args(["-s", &format!("{width}x{height}")])
            .args(["-r", &fps.to_string()])
            .args(["-i", "-"])
            .args(["-c:v", "libx264"])
            .args(["-preset", &settings.preset])
            .args(["-crf", &settings.crf.to_string()])
            .args(["-pix_fmt", "yuv420p"])
            .args(["-g", &keyint.to_string()])
            .args(["-bf", "2"])
            .args(["-movflags", "+faststart"])
            .arg(out)
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        let (guard, stdin, _) = ChildGuard::spawn(&mut cmd, &cfg.ffmpeg)?;
        Ok(FfmpegWriter {
            stdin,
            guard,
            width,
            height,
            cancel: None,
        })
    }

    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(CancelToken::is_cancelled)
    }
}

impl VideoWriter for FfmpegWriter {
    fn set_cancel(&mut self, cancel: &CancelToken) {
        self.guard.watch(cancel);
        self.cancel = Some(cancel.clone());
    }

    fn write_frame(&mut self, frame: &GrayImage) -> Result<()> {
        if self.cancelled() {
            return Err(Error::Cancelled);
        }
        if frame.dimensions() != (self.width, self.height) {
            return Err(Error::InvalidInput(format!(
                "frame is {}x{}, expected {}x{}",
                frame.width(),
                frame.height(),
                self.width,
                self.height
            )));
        }
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(Error::InvalidInput("writer already closed".into()));
        };
        match stdin.write_all(frame.as_raw()) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.stdin = None;
                if self.cancelled() {
                    return Err(Error::Cancelled);
                }
                Err(self.guard.failure("ffmpeg stopped accepting frames"))
            }
        }
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        if let Some(mut stdin) = self.stdin.take() {
            let flushed = stdin.flush();
            drop(stdin);
            if flushed.is_err() {
                if self.cancelled() {
                    return Err(Error::Cancelled);
                }
                return Err(self.guard.failure("ffmpeg stopped accepting frames"));
            }
        }
        let status = self.guard.wait()?;
        if self.cancelled() {
            return Err(Error::Cancelled);
        }
        self.guard.check(status, "ffmpeg")
    }
}

// ---------------------------------------------------------------------------
// Reader (SPEC §10.3)
// ---------------------------------------------------------------------------

/// Parse an ffprobe rate such as `30000/1001` or `25`. `None` for `0/0`,
/// zero denominators, or non-positive values.
fn parse_rational(s: &str) -> Option<f64> {
    let v = match s.split_once('/') {
        Some((n, d)) => {
            let (n, d) = (n.trim().parse::<f64>().ok()?, d.trim().parse::<f64>().ok()?);
            if d == 0.0 {
                return None;
            }
            n / d
        }
        None => s.trim().parse::<f64>().ok()?,
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

/// Parse `ffprobe -of json -show_entries stream=...` output.
fn parse_probe_json(json: &str) -> Result<VideoInfo> {
    let bad = |m: &str| Error::Format(format!("unexpected ffprobe output: {m}"));
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| bad(&e.to_string()))?;
    let s = v
        .get("streams")
        .and_then(|s| s.get(0))
        .ok_or_else(|| Error::Format("no video stream found".into()))?;
    let dim = |k: &str| {
        s.get(k)
            .and_then(|x| x.as_u64())
            .and_then(|x| u32::try_from(x).ok())
            .filter(|x| *x > 0)
            .ok_or_else(|| bad(&format!("missing {k}")))
    };
    let rate = |k: &str| s.get(k).and_then(|x| x.as_str()).and_then(parse_rational);
    let fps = rate("avg_frame_rate")
        .or_else(|| rate("r_frame_rate"))
        .ok_or_else(|| bad("missing frame rate"))?;
    let frame_count = s
        .get("nb_frames")
        .and_then(|x| x.as_str())
        .and_then(|x| x.parse::<u64>().ok());
    Ok(VideoInfo {
        width: dim("width")?,
        height: dim("height")?,
        fps,
        frame_count,
    })
}

/// Probe the first video stream of `path` with ffprobe.
///
/// Command line: `ffprobe -v error -select_streams v:0 -show_entries
/// stream=width,height,avg_frame_rate,r_frame_rate,nb_frames -of json path`
pub fn probe_video(cfg: &FfmpegConfig, path: &Path) -> Result<VideoInfo> {
    std::fs::metadata(path).map_err(|source| Error::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    let mut cmd = Command::new(&cfg.ffprobe);
    cmd.args(["-v", "error", "-select_streams", "v:0"])
        .args([
            "-show_entries",
            "stream=width,height,avg_frame_rate,r_frame_rate,nb_frames",
        ])
        .args(["-of", "json"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let (mut guard, _, stdout) = ChildGuard::spawn(&mut cmd, &cfg.ffprobe)?;
    let mut out = String::new();
    let read = stdout.expect("stdout was piped").read_to_string(&mut out);
    let status = guard.wait()?;
    guard.check(status, "ffprobe")?;
    read?;
    parse_probe_json(&out)
}

/// Decodes a video into grayscale frames through an ffmpeg child process.
pub struct FfmpegReader {
    info: VideoInfo,
    // Field order matters: stdout closes before the guard kills the child.
    stdout: ChildStdout,
    guard: ChildGuard,
    frame_len: usize,
    done: bool,
    cancel: Option<CancelToken>,
}

impl FfmpegReader {
    /// Open `path`. Runs ffprobe, then spawns
    /// `ffmpeg -hide_banner -loglevel error -nostdin -i path -map 0:v:0 -an
    /// -sn -f rawvideo -pix_fmt gray -vsync 0 -`.
    pub fn open(cfg: &FfmpegConfig, path: &Path) -> Result<Self> {
        let info = probe_video(cfg, path)?;
        let frame_len = (info.width as usize)
            .checked_mul(info.height as usize)
            .ok_or_else(|| Error::Format("video frame size overflows".into()))?;
        let mut cmd = Command::new(&cfg.ffmpeg);
        cmd.args(COMMON_ARGS)
            .arg("-nostdin")
            .arg("-i")
            .arg(path)
            .args(["-map", "0:v:0", "-an", "-sn"])
            .args(["-f", "rawvideo", "-pix_fmt", "gray", "-vsync", "0", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let (guard, _, stdout) = ChildGuard::spawn(&mut cmd, &cfg.ffmpeg)?;
        Ok(FfmpegReader {
            info,
            stdout: stdout.expect("stdout was piped"),
            guard,
            frame_len,
            done: false,
            cancel: None,
        })
    }

    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(CancelToken::is_cancelled)
    }

    fn read_frame(&mut self) -> Result<Option<GrayImage>> {
        if self.cancelled() {
            return Err(Error::Cancelled);
        }
        let mut buf = vec![0u8; self.frame_len];
        let mut got = 0;
        while got < buf.len() {
            match self.stdout.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    if self.cancelled() {
                        return Err(Error::Cancelled);
                    }
                    return Err(e.into());
                }
            }
        }
        // A watchdog kill shows up as end of data; report it as cancellation.
        if self.cancelled() {
            return Err(Error::Cancelled);
        }
        if got == 0 {
            let status = self.guard.wait()?;
            self.guard.check(status, "ffmpeg")?;
            return Ok(None);
        }
        if got < buf.len() {
            return Err(self.guard.failure(format!(
                "truncated final frame: got {got} of {} bytes",
                buf.len()
            )));
        }
        GrayImage::from_raw(self.info.width, self.info.height, buf)
            .map(Some)
            .ok_or_else(|| Error::Format("frame buffer size mismatch".into()))
    }
}

impl Iterator for FfmpegReader {
    type Item = Result<GrayImage>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.read_frame() {
            Ok(Some(f)) => Some(Ok(f)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

impl VideoReader for FfmpegReader {
    fn set_cancel(&mut self, cancel: &CancelToken) {
        self.guard.watch(cancel);
        self.cancel = Some(cancel.clone());
    }

    fn info(&self) -> &VideoInfo {
        &self.info
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    const W: u32 = 320;
    const H: u32 = 240;

    /// Large 80x80 black/white blocks, a different pseudo-random pattern per
    /// frame index.
    fn pattern(i: u32) -> GrayImage {
        let bits = (i + 1).wrapping_mul(2_654_435_761);
        GrayImage::from_fn(W, H, |x, y| {
            let cell = (x / 80) + (y / 80) * 4;
            Luma([if (bits >> cell) & 1 == 1 { 235 } else { 16 }])
        })
    }

    fn mad(a: &GrayImage, b: &GrayImage) -> f64 {
        let sum: u64 = a
            .as_raw()
            .iter()
            .zip(b.as_raw())
            .map(|(p, q)| u64::from(p.abs_diff(*q)))
            .sum();
        sum as f64 / a.as_raw().len() as f64
    }

    fn write_video(cfg: &FfmpegConfig, path: &Path, n: u32, fps: u32) {
        let mut w: Box<dyn VideoWriter> =
            Box::new(FfmpegWriter::create(cfg, path, W, H, fps, &X264Settings::default()).unwrap());
        for i in 0..n {
            w.write_frame(&pattern(i)).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn version_parsing() {
        let v = FfmpegVersion::parse("ffmpeg version 4.4.2-0ubuntu0.22.04.1 Copyright (c) 2000");
        assert_eq!((v.major, v.minor), (Some(4), Some(4)));
        let v = FfmpegVersion::parse("ffmpeg version n6.1.1 Copyright");
        assert_eq!((v.major, v.minor), (Some(6), Some(1)));
        let v = FfmpegVersion::parse("ffmpeg version N-109000-gabcdef Copyright");
        assert_eq!(v.major, None);
        let v = FfmpegVersion::parse("");
        assert_eq!(v.major, None);
    }

    #[test]
    fn rational_parsing() {
        let r = parse_rational("30000/1001").unwrap();
        assert!((r - 29.97003).abs() < 1e-4);
        assert_eq!(parse_rational("25/1"), Some(25.0));
        assert_eq!(parse_rational("30"), Some(30.0));
        assert_eq!(parse_rational("0/0"), None);
        assert_eq!(parse_rational("5/0"), None);
        assert_eq!(parse_rational("abc"), None);
    }

    #[test]
    fn probe_json_parsing() {
        let j = r#"{"streams":[{"width":1920,"height":1080,"r_frame_rate":"30000/1001","avg_frame_rate":"0/0","nb_frames":"N/A"}]}"#;
        let i = parse_probe_json(j).unwrap();
        assert_eq!((i.width, i.height, i.frame_count), (1920, 1080, None));
        assert!((i.fps - 29.97).abs() < 0.01);
        let j = r#"{"streams":[{"width":2,"height":2,"avg_frame_rate":"25/1","nb_frames":"12"}]}"#;
        assert_eq!(parse_probe_json(j).unwrap().frame_count, Some(12));
        assert!(parse_probe_json(r#"{"streams":[]}"#).is_err());
        assert!(parse_probe_json("garbage").is_err());
    }

    #[test]
    fn discover_bad_override_is_not_found() {
        let e = FfmpegConfig::discover(Some(Path::new("/nonexistent/dir/ffmpeg"))).unwrap_err();
        assert!(matches!(e, Error::FfmpegNotFound(m) if m.contains("DF2V_FFMPEG")));
    }

    #[test]
    fn discover_finds_system_ffmpeg() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        assert!(cfg.version.text.contains("version"));
        assert!(cfg.version.major.is_some());
    }

    #[test]
    fn writer_rejects_bad_settings_and_frames() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("x.mp4");
        let s = X264Settings::default();
        assert!(FfmpegWriter::create(&cfg, &out, 321, 240, 30, &s).is_err());
        let bad = X264Settings {
            crf: 60,
            ..s.clone()
        };
        assert!(FfmpegWriter::create(&cfg, &out, 320, 240, 30, &bad).is_err());
        let mut w = FfmpegWriter::create(&cfg, &out, 320, 240, 30, &s).unwrap();
        let wrong = GrayImage::new(100, 100);
        assert!(matches!(w.write_frame(&wrong), Err(Error::InvalidInput(_))));
    }

    #[test]
    fn roundtrip_30_frames() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rt.mp4");
        write_video(&cfg, &path, 30, 30);

        let reader = FfmpegReader::open(&cfg, &path).unwrap();
        let info = reader.info().clone();
        assert_eq!((info.width, info.height), (W, H));
        assert!((info.fps - 30.0).abs() < 1e-6);
        assert_eq!(info.frame_count, Some(30));

        let frames: Vec<GrayImage> = reader.map(|f| f.unwrap()).collect();
        assert_eq!(frames.len(), 30);
        for (i, f) in frames.iter().enumerate() {
            assert_eq!(f.dimensions(), (W, H));
            let own = mad(f, &pattern(i as u32));
            assert!(own < 10.0, "frame {i}: mean abs diff {own}");
            let other = mad(f, &pattern((i as u32 + 1) % 30));
            assert!(other > own, "frame {i} closer to a neighbour");
        }
    }

    #[test]
    fn transcode_changes_fps_ntsc() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.mp4");
        let dst = dir.path().join("dst.mp4");
        write_video(&cfg, &src, 10, 30);
        transcode(
            &cfg,
            &src,
            &dst,
            &["-r", "30000/1001", "-c:v", "libx264", "-pix_fmt", "yuv420p"],
            &CancelToken::new(),
        )
        .unwrap();
        let info = probe_video(&cfg, &dst).unwrap();
        assert!((info.fps - 30000.0 / 1001.0).abs() < 0.01, "{}", info.fps);
        assert_eq!((info.width, info.height), (W, H));
    }

    #[test]
    fn bad_inputs_report_errors() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.mp4");
        assert!(matches!(
            FfmpegReader::open(&cfg, &missing),
            Err(Error::IoPath { .. })
        ));

        let junk = dir.path().join("junk.mp4");
        std::fs::write(&junk, b"this is not a video file").unwrap();
        match FfmpegReader::open(&cfg, &junk) {
            Err(Error::FfmpegFailed { stderr_tail, .. }) => assert!(!stderr_tail.is_empty()),
            Err(e) => panic!("unexpected error {e:?}"),
            Ok(_) => panic!("junk opened"),
        }

        let e = transcode(
            &cfg,
            &junk,
            &dir.path().join("o.mp4"),
            &[] as &[&str],
            &CancelToken::new(),
        )
        .unwrap_err();
        assert!(
            matches!(e, Error::FfmpegFailed { ref stderr_tail, .. } if !stderr_tail.is_empty())
        );
    }

    #[test]
    fn unwritable_output_fails_with_stderr_tail() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("no_such_dir").join("o.mp4");
        let mut w = FfmpegWriter::create(&cfg, &out, W, H, 30, &X264Settings::default()).unwrap();
        let mut result = Ok(());
        for i in 0..30 {
            result = w.write_frame(&pattern(i));
            if result.is_err() {
                break;
            }
        }
        let result = result.and_then(|()| Box::new(w).finish());
        assert!(matches!(result, Err(Error::FfmpegFailed { .. })));
    }

    #[test]
    fn cancelled_transcode_returns_cancelled() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = run_ffmpeg(&cfg, ["-version"], &cancel);
        assert!(matches!(r, Err(Error::Cancelled)));
    }

    #[test]
    fn dropping_writer_midstream_does_not_hang() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("partial.mp4");
        let mut w = FfmpegWriter::create(&cfg, &out, W, H, 30, &X264Settings::default()).unwrap();
        for i in 0..3 {
            w.write_frame(&pattern(i)).unwrap();
        }
        let start = Instant::now();
        drop(w);
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn dropping_reader_midstream_does_not_hang() {
        let Some(cfg) = ffmpeg_available() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.mp4");
        write_video(&cfg, &path, 30, 30);
        let mut r = FfmpegReader::open(&cfg, &path).unwrap();
        assert!(r.next().unwrap().is_ok());
        let start = Instant::now();
        drop(r);
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}

/// Cancellation while a real child process is blocked (fake ffmpeg scripts).
#[cfg(all(test, unix))]
mod cancel_tests {
    use super::*;
    use crate::video::testkit::{Behavior, FakeFfmpeg, cancel_when_started, run_bounded};

    const LIMIT: Duration = Duration::from_secs(20);
    const W: u32 = 64;
    const H: u32 = 64;

    #[test]
    fn transcode_cancel_kills_and_reaps_the_child() {
        let fake = FakeFfmpeg::new(Behavior::Hang, W, H);
        let cfg = fake.config();
        let cancel = CancelToken::new();
        let r = run_bounded(
            LIMIT,
            Some(&fake),
            || cancel_when_started(&fake, &cancel),
            || {
                transcode(
                    &cfg,
                    Path::new("in.mp4"),
                    Path::new("out.mp4"),
                    &[] as &[&str],
                    &cancel,
                )
            },
        );
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        fake.assert_reaped();
    }

    #[test]
    fn writer_blocked_in_pipe_write_is_cancelled() {
        let fake = FakeFfmpeg::new(Behavior::Hang, W, H);
        let cfg = fake.config();
        let cancel = CancelToken::new();
        let r = run_bounded(
            LIMIT,
            Some(&fake),
            || cancel_when_started(&fake, &cancel),
            || -> Result<()> {
                let mut w = FfmpegWriter::create(
                    &cfg,
                    Path::new("unused.mp4"),
                    W,
                    H,
                    30,
                    &X264Settings::default(),
                )?;
                w.set_cancel(&cancel);
                let frame = GrayImage::new(W, H);
                // The fake never reads, so the pipe buffer (>= 64 KiB, here
                // 4 KiB frames) fills up and a write blocks.
                for _ in 0..1_000_000 {
                    w.write_frame(&frame)?;
                }
                Ok(())
            },
        );
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        fake.assert_reaped();
    }

    #[test]
    fn writer_blocked_in_finish_wait_is_cancelled() {
        let fake = FakeFfmpeg::new(Behavior::Hang, W, H);
        let cfg = fake.config();
        let cancel = CancelToken::new();
        let r = run_bounded(
            LIMIT,
            Some(&fake),
            || cancel_when_started(&fake, &cancel),
            || -> Result<()> {
                let mut w = FfmpegWriter::create(
                    &cfg,
                    Path::new("unused.mp4"),
                    W,
                    H,
                    30,
                    &X264Settings::default(),
                )?;
                w.set_cancel(&cancel);
                // stdin closes, then the wait for the (never exiting) child.
                Box::new(w).finish()
            },
        );
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        fake.assert_reaped();
    }

    #[test]
    fn reader_blocked_in_pipe_read_is_cancelled() {
        let frame_len = (W * H) as usize;
        let fake = FakeFfmpeg::new(Behavior::OneFrameThenHang { frame_len }, W, H);
        let cfg = fake.config();
        let video = fake.dir.path().join("in.mp4");
        std::fs::write(&video, b"x").unwrap();
        let cancel = CancelToken::new();
        let r = run_bounded(
            LIMIT,
            Some(&fake),
            || cancel_when_started(&fake, &cancel),
            || -> Result<usize> {
                let mut rd = FfmpegReader::open(&cfg, &video)?;
                rd.set_cancel(&cancel);
                let mut n = 0;
                for f in rd {
                    f?;
                    n += 1;
                }
                Ok(n)
            },
        );
        assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        fake.assert_reaped();
    }
}
