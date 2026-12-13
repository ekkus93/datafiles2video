//! `df2v encode`.

use anyhow::{Context, Result};
use df2v_core::params::{CodecParams, QrEcc};
use df2v_core::pipeline::{EncodeOptions, EncodeReport, SplitPolicy, encode};

use super::Ctx;
use crate::cli::{CodecArg, EccArg, EncodeArgs, EncodeSettings, GlobalOpts};
use crate::error::usage;
use crate::units::{format_duration, format_size};

/// Map the command-line arguments to library options.
pub fn build_options(a: &EncodeSettings, g: &GlobalOpts) -> Result<EncodeOptions> {
    let mut o = EncodeOptions::default();

    let grid = a.codec != Some(CodecArg::Qr);
    let qr_given = a.qr_version.is_some() || a.qr_ecc.is_some() || a.module_px.is_some();
    let grid_given =
        a.grid_block_px.is_some() || a.grid_levels.is_some() || a.grid_parity.is_some();
    if grid && qr_given {
        return Err(usage(
            "--qr-version, --qr-ecc and --module-px need --codec qr",
        ));
    }
    if !grid && grid_given {
        return Err(usage(
            "--grid-block-px, --grid-levels and --grid-parity apply to --codec grid only",
        ));
    }

    o.codec = if grid {
        let CodecParams::Grid {
            mut block_px,
            mut levels,
            mut rs_parity,
        } = CodecParams::default_grid()
        else {
            unreachable!("default_grid is a grid codec")
        };
        block_px = a.grid_block_px.unwrap_or(block_px);
        levels = a.grid_levels.unwrap_or(levels);
        rs_parity = a.grid_parity.unwrap_or(rs_parity);
        CodecParams::Grid {
            block_px,
            levels,
            rs_parity,
        }
    } else {
        let CodecParams::Qr {
            mut version,
            mut ecc,
            mut module_px,
            quiet_zone,
        } = CodecParams::default_qr()
        else {
            unreachable!("default_qr is a QR codec")
        };
        version = a.qr_version.unwrap_or(version);
        module_px = a.module_px.unwrap_or(module_px);
        if let Some(e) = a.qr_ecc {
            ecc = match e {
                EccArg::L => QrEcc::L,
                EccArg::M => QrEcc::M,
                EccArg::Q => QrEcc::Q,
                EccArg::H => QrEcc::H,
            };
        }
        CodecParams::Qr {
            version,
            ecc,
            module_px,
            quiet_zone,
        }
    };

    let resized = a.resolution.is_some() || a.width.is_some() || a.height.is_some();
    if let Some(r) = a.resolution {
        (o.layout.width, o.layout.height) = r.size();
    }
    o.layout.width = a.width.unwrap_or(o.layout.width);
    o.layout.height = a.height.unwrap_or(o.layout.height);
    o.layout.fps = a.fps.unwrap_or(o.layout.fps);
    o.layout.repeat = a.repeat.unwrap_or(o.layout.repeat);
    // The default tile count is tuned for 1080p; for other sizes or QR sizes
    // let the library fit as many as it can.
    if !grid && (resized || a.qr_version.is_some() || a.module_px.is_some()) {
        o.layout.tiles = (0, 0);
    }

    if let Some(p) = a.repair {
        o.repair_permille = p;
    }
    o.lead_in_secs = a.lead_in.unwrap_or(o.lead_in_secs);
    o.lead_out_secs = a.lead_out.unwrap_or(o.lead_out_secs);
    o.manifest_interval_secs = a.manifest_interval.unwrap_or(o.manifest_interval_secs);
    // clap rejects --videos together with a limit (exit 2); with none of
    // them the library default (60 minutes) applies.
    if let Some(count) = a.videos {
        o.split = SplitPolicy::Videos { count };
    } else if a.max_duration.is_some() || a.max_size.is_some() {
        o.split = SplitPolicy::Limits {
            max_duration_secs: a.max_duration,
            max_size_bytes: a.max_size,
        };
    }
    o.survive_lost_videos = a.survive_lost_videos.unwrap_or(0);
    o.no_name = a.no_name;
    o.force = a.force;
    o.tools.ffmpeg = g.ffmpeg.clone();
    o.threads = g.threads.map(usize::from);
    if let Some(c) = a.crf {
        o.tools.x264.crf = c;
    }
    if let Some(p) = &a.preset {
        o.tools.x264.preset = p.clone();
    }
    Ok(o)
}

pub fn run(a: EncodeArgs, ctx: &Ctx) -> Result<()> {
    let opts = build_options(&a.settings, &ctx.global)?;
    std::fs::create_dir_all(&a.output)
        .with_context(|| format!("creating output folder {}", a.output.display()))?;
    let report = encode(&a.file, &a.output, &opts, &ctx.progress, &ctx.cancel)
        .with_context(|| format!("encoding {}", a.file.display()))?;
    ctx.out.report(&report)?;
    summarize(&report, ctx);
    Ok(())
}

fn summarize(r: &EncodeReport, ctx: &Ctx) {
    let o = &ctx.out;
    let name = r.file.name.as_deref().unwrap_or("(name withheld)");
    o.info(format!(
        "Encoded {name} ({}) into {} video{}:",
        format_size(r.file.size),
        r.videos.len(),
        if r.videos.len() == 1 { "" } else { "s" }
    ));
    for v in &r.videos {
        let size = v.bytes.map(format_size).unwrap_or_else(|| "?".into());
        o.info(format!(
            "  {}  ({}, {size})",
            v.path.display(),
            format_duration(v.duration_secs)
        ));
    }
    o.info(format!(
        "Payload rate: {}/s of video",
        format_size(r.payload_bytes_per_sec as u64)
    ));
    o.info(format!("Set id: {}", r.set_id));
    o.detail(
        1,
        format!(
            "Codec: {:?}\nLayout: {}x{} at {} fps, repeat {}, tiles {}x{}\n\
             Packets: {} ({} source + {} repair), {} source block(s), symbol {} B, \
             {} manifest part(s)",
            r.codec,
            r.layout.width,
            r.layout.height,
            r.layout.fps,
            r.layout.repeat,
            r.layout.tiles.0,
            r.layout.tiles.1,
            r.packets,
            r.source_symbols,
            r.repair_symbols,
            r.source_blocks,
            r.symbol_size,
            r.manifest_parts
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command};
    use clap::Parser;

    fn args(extra: &[&str]) -> (EncodeArgs, GlobalOpts) {
        let cli = Cli::try_parse_from(["df2v", "encode", "f.bin"].iter().chain(extra)).unwrap();
        let Command::Encode(e) = cli.command else {
            panic!()
        };
        (e, cli.global)
    }

    fn build(extra: &[&str]) -> Result<EncodeOptions> {
        let (a, g) = args(extra);
        build_options(&a.settings, &g)
    }

    #[test]
    fn defaults_match_library() {
        assert_eq!(build(&[]).unwrap(), EncodeOptions::default());
    }

    #[test]
    fn maps_options() {
        let o = build(&[
            "--codec",
            "grid",
            "--width",
            "640",
            "--height",
            "480",
            "--fps",
            "10",
            "--repeat",
            "3",
            "--repair",
            "20",
            "--grid-block-px",
            "8",
            "--grid-levels",
            "4",
            "--grid-parity",
            "16",
            "--crf",
            "20",
            "--preset",
            "fast",
            "--no-name",
            "--force",
        ])
        .unwrap();
        assert_eq!(
            o.codec,
            CodecParams::Grid {
                block_px: 8,
                levels: 4,
                rs_parity: 16
            }
        );
        assert_eq!((o.layout.width, o.layout.height), (640, 480));
        assert_eq!((o.layout.fps, o.layout.repeat), (10, 3));
        assert_eq!(o.repair_permille, 200);
        assert_eq!(o.tools.x264.crf, 20);
        assert_eq!(o.tools.x264.preset, "fast");
        assert!(o.no_name && o.force);
    }

    #[test]
    fn qr_options_and_tiles() {
        let o = build(&[
            "--codec",
            "qr",
            "--qr-version",
            "10",
            "--qr-ecc",
            "h",
            "--module-px",
            "4",
        ])
        .unwrap();
        assert_eq!(
            o.codec,
            CodecParams::Qr {
                version: 10,
                ecc: QrEcc::H,
                module_px: 4,
                quiet_zone: 4
            }
        );
        assert_eq!(o.layout.tiles, (0, 0));
        let o = build(&["--codec", "qr", "--resolution", "2160p"]).unwrap();
        assert_eq!((o.layout.width, o.layout.height), (3840, 2160));
        assert_eq!(o.layout.tiles, (0, 0));
    }

    #[test]
    fn rejects_mixed_codec_options() {
        let e = build(&["--codec", "grid", "--qr-version", "5"]).unwrap_err();
        assert_eq!(crate::error::exit_code(&e), 2);
        let e = build(&["--qr-version", "5"]).unwrap_err();
        assert_eq!(crate::error::exit_code(&e), 2);
        let e = build(&["--codec", "qr", "--grid-levels", "4"]).unwrap_err();
        assert_eq!(crate::error::exit_code(&e), 2);
    }

    #[test]
    fn split_options_map_to_the_policy() {
        assert_eq!(build(&[]).unwrap().split, SplitPolicy::default());
        assert_eq!(
            build(&["--videos", "3"]).unwrap().split,
            SplitPolicy::Videos { count: 3 }
        );
        let limits = |d, b| SplitPolicy::Limits {
            max_duration_secs: d,
            max_size_bytes: b,
        };
        assert_eq!(
            build(&["--max-duration", "10m"]).unwrap().split,
            limits(Some(600.0), None)
        );
        assert_eq!(
            build(&["--max-size", "1G"]).unwrap().split,
            limits(None, Some(1 << 30))
        );
        assert_eq!(
            build(&["--max-size", "1G", "--max-duration", "5m"])
                .unwrap()
                .split,
            limits(Some(300.0), Some(1 << 30))
        );
        assert_eq!(build(&[]).unwrap().survive_lost_videos, 0);
        // Accepted without a split option; the library checks it against the
        // video count it ends up with.
        assert_eq!(
            build(&["--survive-lost-videos", "1"])
                .unwrap()
                .survive_lost_videos,
            1
        );
        assert_eq!(
            build(&["--videos", "4", "--survive-lost-videos", "2"])
                .unwrap()
                .survive_lost_videos,
            2
        );
    }

    #[test]
    fn videos_conflicts_with_limits() {
        for extra in [
            &["--videos", "2", "--max-size", "1G"][..],
            &["--videos", "2", "--max-duration", "10m"],
        ] {
            let r = Cli::try_parse_from(["df2v", "encode", "f.bin"].iter().chain(extra));
            assert_eq!(r.unwrap_err().exit_code(), 2, "{extra:?}");
        }
    }
}
