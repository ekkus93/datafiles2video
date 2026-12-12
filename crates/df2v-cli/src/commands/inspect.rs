//! `df2v inspect`.

use anyhow::{Context, Result};
use df2v_core::Error as CoreError;
use df2v_core::manifest::Manifest;
use df2v_core::params::{CodecParams, QrEcc};
use df2v_core::pipeline::{InspectOptions, InspectReport, inspect};

use super::Ctx;
use crate::cli::{FramesArg, InspectArgs};
use crate::units::{format_size, format_unix_utc, hex};

pub fn build_options(a: &InspectArgs, ctx: &Ctx) -> InspectOptions {
    let mut o = InspectOptions {
        ffmpeg: ctx.global.ffmpeg.clone(),
        ..InspectOptions::default()
    };
    match a.frames {
        Some(FramesArg::All) => o.max_frames = None,
        Some(FramesArg::Count(n)) => o.max_frames = Some(n),
        None => {}
    }
    o
}

pub fn run(a: InspectArgs, ctx: &Ctx) -> Result<()> {
    let opts = build_options(&a, ctx);
    let report = inspect(&a.video, &opts, &ctx.progress, &ctx.cancel)
        .with_context(|| format!("inspecting {}", a.video.display()))?;
    ctx.out.report(&report)?;
    match &report.manifest {
        Some(_) => {
            ctx.out.info(describe(&report));
            Ok(())
        }
        None => {
            ctx.out.info(format!(
                "{}x{}, {:.2} fps; scanned {} frames",
                report.video.width, report.video.height, report.video.fps, report.frames_scanned
            ));
            Err(CoreError::ManifestMissing)
                .with_context(|| format!("no df2v manifest in {}", a.video.display()))
        }
    }
}

fn codec_line(c: &CodecParams) -> String {
    match c {
        CodecParams::Qr {
            version,
            ecc,
            module_px,
            quiet_zone,
        } => {
            let ecc = match ecc {
                QrEcc::L => 'L',
                QrEcc::M => 'M',
                QrEcc::Q => 'Q',
                QrEcc::H => 'H',
            };
            format!(
                "QR (version {version}, ECC {ecc}, {module_px} px modules, {quiet_zone}-module quiet zone)"
            )
        }
        CodecParams::Grid {
            block_px,
            levels,
            rs_parity,
        } => format!(
            "block grid ({block_px} px blocks, {levels} levels, {rs_parity} Reed-Solomon parity bytes)"
        ),
    }
}

/// Readable manifest summary.
pub fn describe(r: &InspectReport) -> String {
    let Some(m) = &r.manifest else {
        return String::new();
    };
    let mut s = String::new();
    push_file(&mut s, m);
    let l = &m.layout;
    s += &format!(
        "Codec:        {}\nLayout:       {}x{} at {} fps, each picture shown {}x, {}x{} tile(s)\n",
        codec_line(&m.codec),
        l.width,
        l.height,
        l.fps,
        l.repeat,
        l.tiles.0,
        l.tiles.1
    );
    let f = &m.fec;
    s += &format!(
        "Repair:       {:.1}% ({} source + {} repair symbols of {} B, {} block(s))\n",
        f64::from(f.repair_ratio_permille) / 10.0,
        f.source_symbols,
        f.repair_symbols,
        f.symbol_size,
        f.source_blocks
    );
    s += &format!(
        "Set:          {} ({} video{}), made by df2v {}\n",
        hex(&m.set_id),
        m.videos.len(),
        if m.videos.len() == 1 { "" } else { "s" },
        m.tool_version
    );
    for v in &m.videos {
        s += &format!(
            "  video {}: packets {}..={}\n",
            u32::from(v.index) + 1,
            v.first_seq,
            v.last_seq
        );
    }
    match (r.video_index, r.packet_range) {
        (Some(i), Some((a, b))) => {
            s += &format!(
                "This video:   number {} of {}, packets {a}..={b}\n",
                i + 1,
                m.videos.len()
            );
        }
        (Some(i), None) => s += &format!("This video:   number {} of {}\n", i + 1, m.videos.len()),
        _ => {}
    }
    s += &format!(
        "Video:        {}x{}, {:.2} fps{}; scanned {} frames",
        r.video.width,
        r.video.height,
        r.video.fps,
        r.video
            .frame_count
            .map(|n| format!(", {n} frames"))
            .unwrap_or_default(),
        r.frames_scanned
    );
    s
}

fn push_file(s: &mut String, m: &Manifest) {
    let f = &m.file;
    *s += &format!(
        "File name:    {}\nFile size:    {} ({} bytes)\nSHA-256:      {}\n",
        f.name.as_deref().unwrap_or("(withheld)"),
        format_size(f.size),
        f.size,
        hex(&f.sha256)
    );
    *s += &format!(
        "Modified:     {}\n",
        f.modified_unix
            .map(format_unix_utc)
            .unwrap_or_else(|| "(not stored)".into())
    );
    if let Some(mode) = f.unix_mode {
        *s += &format!("Permissions:  {mode:03o}\n");
    }
}
