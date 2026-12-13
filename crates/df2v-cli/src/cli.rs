//! Command-line definitions (SPEC §13).

use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::units;

#[derive(Debug, Parser)]
#[command(
    name = "df2v",
    version,
    about = "Store files as video (QR / block-grid frames) and get them back",
    propagate_version = true
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOpts,

    #[command(subcommand)]
    pub command: Command,
}

/// Options shared by every command (SPEC §13.2).
#[derive(Debug, Clone, Args)]
pub struct GlobalOpts {
    /// Print the report as JSON on stdout; messages go to stderr, no progress bars
    #[arg(long, global = true)]
    pub json: bool,

    /// Print less
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Print more (repeatable)
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Path to the ffmpeg binary (default: $DF2V_FFMPEG, then PATH)
    #[arg(long, global = true, value_name = "PATH")]
    pub ffmpeg: Option<PathBuf>,

    /// Worker threads for encoding and decoding (default: all cores)
    #[arg(
        long,
        global = true,
        value_name = "N",
        value_parser = clap::value_parser!(u16).range(1..)
    )]
    pub threads: Option<u16>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Encode a file into a video
    Encode(EncodeArgs),
    /// Rebuild a file from one or more videos
    Decode(DecodeArgs),
    /// Show the manifest stored at the start of a video
    Inspect(InspectArgs),
    /// Show the progress of a work directory (not implemented yet)
    Status(StatusArgs),
    /// Round-trip a file through YouTube-like recompression and report how
    /// well it survives
    Simulate(SimulateArgs),
}

#[derive(Debug, Clone, Args)]
pub struct SimulateArgs {
    /// File to encode and round-trip
    #[arg(required_unless_present = "list_profiles")]
    pub file: Option<PathBuf>,

    /// Recompression profile to test; repeatable (default: all but slow ones)
    #[arg(long = "profile", value_name = "NAME")]
    pub profiles: Vec<String>,

    /// List the available profiles and exit
    #[arg(long)]
    pub list_profiles: bool,

    /// Try every combination of the --sweep-* values and rank them
    #[arg(long)]
    pub sweep: bool,

    /// Grid block sizes to sweep, e.g. 3,4,5
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "sweep")]
    pub sweep_block_px: Vec<u32>,

    /// Grid levels to sweep, e.g. 2,4
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "sweep")]
    pub sweep_levels: Vec<u8>,

    /// Grid Reed-Solomon parity values to sweep, e.g. 32,64
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "sweep")]
    pub sweep_parity: Vec<u8>,

    /// QR versions to sweep, e.g. 30,40
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "sweep")]
    pub sweep_qr_version: Vec<u8>,

    /// QR error-correction levels to sweep, e.g. M,Q
    #[arg(
        long,
        value_name = "LIST",
        value_delimiter = ',',
        value_enum,
        ignore_case = true,
        requires = "sweep"
    )]
    pub sweep_qr_ecc: Vec<EccArg>,

    /// QR module sizes to sweep, e.g. 4,5,6
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "sweep")]
    pub sweep_module_px: Vec<u32>,

    /// Repeat counts to sweep, e.g. 1,2
    #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "sweep")]
    pub sweep_repeat: Vec<u32>,

    /// Folder for temporary files (default: the system temp folder)
    #[arg(long, value_name = "DIR")]
    pub temp_dir: Option<PathBuf>,

    #[command(flatten)]
    pub settings: EncodeSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CodecArg {
    Qr,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ResolutionArg {
    #[value(name = "1080p")]
    P1080,
    #[value(name = "2160p")]
    P2160,
}

impl ResolutionArg {
    pub fn size(self) -> (u32, u32) {
        match self {
            ResolutionArg::P1080 => (1920, 1080),
            ResolutionArg::P2160 => (3840, 2160),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EccArg {
    L,
    M,
    Q,
    H,
}

#[derive(Debug, Clone, Args)]
pub struct EncodeArgs {
    /// File to encode
    pub file: PathBuf,

    /// Folder for the output video(s); created if missing
    #[arg(short, long, value_name = "DIR", default_value = ".")]
    pub output: PathBuf,

    #[command(flatten)]
    pub settings: EncodeSettings,
}

/// Encoding settings shared by `encode` and `simulate`.
#[derive(Debug, Clone, Args)]
pub struct EncodeSettings {
    /// Frame codec (default: grid)
    #[arg(long, value_enum)]
    pub codec: Option<CodecArg>,

    /// Video size
    #[arg(long, value_enum, conflicts_with_all = ["width", "height"])]
    pub resolution: Option<ResolutionArg>,

    /// Frame width in pixels (instead of --resolution)
    #[arg(long, value_parser = clap::value_parser!(u32).range(16..=16384))]
    pub width: Option<u32>,

    /// Frame height in pixels (instead of --resolution)
    #[arg(long, value_parser = clap::value_parser!(u32).range(16..=16384))]
    pub height: Option<u32>,

    /// Frames per second
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=240))]
    pub fps: Option<u32>,

    /// Show each picture for this many video frames
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=60))]
    pub repeat: Option<u32>,

    /// Repair data added, as a percentage of the file (may be fractional)
    #[arg(long, value_name = "PCT", value_parser = units::parse_percent_permille)]
    pub repair: Option<u16>,

    /// QR version (1-40)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=40))]
    pub qr_version: Option<u8>,

    /// QR error-correction level
    #[arg(long, value_enum, ignore_case = true, value_name = "L|M|Q|H")]
    pub qr_ecc: Option<EccArg>,

    /// Pixels per QR module
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=32))]
    pub module_px: Option<u32>,

    /// Pixels per grid block (grid codec)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=64))]
    pub grid_block_px: Option<u32>,

    /// Brightness levels per grid block: 2 or 4 (grid codec)
    #[arg(
        long,
        value_name = "2|4",
        value_parser = PossibleValuesParser::new(["2", "4"]).map(|s| s.parse::<u8>().unwrap_or(2))
    )]
    pub grid_levels: Option<u8>,

    /// Reed-Solomon parity bytes per 255-byte codeword (grid codec)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(2..=128))]
    pub grid_parity: Option<u8>,

    /// H.264 quality (0-51, lower is better)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=51))]
    pub crf: Option<u8>,

    /// x264 preset
    #[arg(long, value_name = "NAME", value_parser = PossibleValuesParser::new(X264_PRESETS))]
    pub preset: Option<String>,

    /// Leave the file name and metadata out of the video
    #[arg(long)]
    pub no_name: bool,

    /// Overwrite existing output videos
    #[arg(long)]
    pub force: bool,

    /// Seconds of lead-in before the data starts
    #[arg(long, value_name = "SECS", hide = true, value_parser = parse_secs)]
    pub lead_in: Option<f64>,

    /// Seconds of lead-out after the data
    #[arg(long, value_name = "SECS", hide = true, value_parser = parse_secs)]
    pub lead_out: Option<f64>,

    /// Seconds between repeated manifest frames
    #[arg(long, value_name = "SECS", hide = true, value_parser = parse_secs)]
    pub manifest_interval: Option<f64>,

    /// Make the file rebuildable even if this many whole videos are lost
    #[arg(long, value_name = "K")]
    pub survive_lost_videos: Option<u16>,

    /// Longest video, e.g. 90s, 45m, 1h30m (default 60m)
    #[arg(long, value_name = "DUR", value_parser = units::parse_duration, conflicts_with = "videos")]
    pub max_duration: Option<f64>,

    /// Largest video, e.g. 500M, 2G (approximate: judged from an estimated bitrate)
    #[arg(long, value_name = "SIZE", value_parser = units::parse_size, conflicts_with = "videos")]
    pub max_size: Option<u64>,

    /// Split into exactly N videos
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..))]
    pub videos: Option<u16>,
}

fn parse_secs(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(v),
        _ => Err(format!("`{s}` is not a number of seconds >= 0")),
    }
}

pub const X264_PRESETS: [&str; 10] = [
    "ultrafast",
    "superfast",
    "veryfast",
    "faster",
    "fast",
    "medium",
    "slow",
    "slower",
    "veryslow",
    "placebo",
];

#[derive(Debug, Clone, Args)]
pub struct DecodeArgs {
    /// Video files, in any order (optional with --work-dir: finish from what it holds)
    #[arg(required_unless_present = "work_dir", value_name = "VIDEO")]
    pub videos: Vec<PathBuf>,

    /// Output file (default: the original name in --out-dir)
    #[arg(short, long, value_name = "FILE", conflicts_with = "out_dir")]
    pub output: Option<PathBuf>,

    /// Folder for the output file
    #[arg(long, value_name = "DIR", default_value = ".")]
    pub out_dir: PathBuf,

    /// Overwrite an existing output file
    #[arg(long)]
    pub force: bool,

    /// Do not restore the modified time and permissions
    #[arg(long)]
    pub no_restore_metadata: bool,

    /// Print decoding counters
    #[arg(long)]
    pub stats: bool,

    /// Keep progress between runs in this folder; videos can be added over several runs
    #[arg(long, value_name = "DIR")]
    pub work_dir: Option<PathBuf>,

    /// Delete the work directory after the file is written and verified
    #[arg(long, requires = "work_dir")]
    pub clean: bool,
}

/// `--frames` value: a count or `all`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramesArg {
    All,
    Count(u64),
}

fn parse_frames(s: &str) -> Result<FramesArg, String> {
    if s.eq_ignore_ascii_case("all") {
        return Ok(FramesArg::All);
    }
    match s.parse::<u64>() {
        Ok(n) if n > 0 => Ok(FramesArg::Count(n)),
        _ => Err(format!("`{s}` is not a positive number or `all`")),
    }
}

#[derive(Debug, Clone, Args)]
pub struct InspectArgs {
    /// Video file
    pub video: PathBuf,

    /// Frames to scan: a number or `all` (default: the start of the video)
    #[arg(long, value_name = "N|all", value_parser = parse_frames)]
    pub frames: Option<FramesArg>,
}

#[derive(Debug, Clone, Args)]
pub struct StatusArgs {
    /// Work directory to report on
    #[arg(long, value_name = "DIR", required = true)]
    pub work_dir: PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("df2v").chain(args.iter().copied()))
    }

    #[test]
    fn definitions_are_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn encode_options_parse() {
        let cli = parse(&[
            "encode",
            "f.bin",
            "-o",
            "out",
            "--codec",
            "grid",
            "--resolution",
            "2160p",
            "--repair",
            "12.5",
            "--grid-levels",
            "4",
            "--qr-ecc",
            "Q",
            "--no-name",
            "--json",
            "-vv",
        ])
        .unwrap();
        assert!(cli.global.json);
        assert_eq!(cli.global.verbose, 2);
        let Command::Encode(e) = cli.command else {
            panic!("not encode")
        };
        assert_eq!(e.settings.codec, Some(CodecArg::Grid));
        assert_eq!(e.settings.resolution, Some(ResolutionArg::P2160));
        assert_eq!(e.settings.repair, Some(125));
        assert_eq!(e.settings.grid_levels, Some(4));
        assert_eq!(e.settings.qr_ecc, Some(EccArg::Q));
        assert!(e.settings.no_name);
    }

    #[test]
    fn splitting_options_parse() {
        let cli = parse(&["encode", "f", "--max-duration", "1h30m", "--max-size", "2G"]).unwrap();
        let Command::Encode(e) = cli.command else {
            panic!()
        };
        assert_eq!(e.settings.max_duration, Some(5400.0));
        assert_eq!(e.settings.max_size, Some(2 << 30));
    }

    #[test]
    fn decode_and_inspect_parse() {
        let cli = parse(&["decode", "a.mp4", "b.mp4", "--stats", "--force"]).unwrap();
        let Command::Decode(d) = cli.command else {
            panic!()
        };
        assert_eq!(d.videos.len(), 2);
        assert!(d.stats && d.force);
        let cli = parse(&["inspect", "a.mp4", "--frames", "all"]).unwrap();
        let Command::Inspect(i) = cli.command else {
            panic!()
        };
        assert_eq!(i.frames, Some(FramesArg::All));
    }

    #[test]
    fn rejections() {
        for bad in [
            &["encode"][..],
            &["decode"],
            &["status"],
            &["simulate"],
            &["simulate", "f", "--sweep-levels", "2,4"],
            &["simulate", "f", "--sweep", "--sweep-qr-ecc", "Z"],
            &["encode", "f", "--codec", "png"],
            &["encode", "f", "--resolution", "720p"],
            &["encode", "f", "--resolution", "1080p", "--width", "640"],
            &["encode", "f", "--grid-levels", "3"],
            &["encode", "f", "--qr-version", "41"],
            &["encode", "f", "--crf", "52"],
            &["encode", "f", "--preset", "warp"],
            &["encode", "f", "--repair", "lots"],
            &["encode", "f", "--max-duration", "soon"],
            &["encode", "f", "--max-size", "big"],
            &["encode", "f", "--videos", "2", "--max-size", "1G"],
            &["encode", "f", "-q", "-v"],
            &["inspect", "v", "--frames", "0"],
            &["decode", "v", "-o", "x", "--out-dir", "y"],
            &["decode", "v", "--threads", "0"],
        ] {
            let err = parse(bad).expect_err(&format!("{bad:?} should fail"));
            assert_eq!(err.exit_code(), 2, "{bad:?}");
        }
    }
}
