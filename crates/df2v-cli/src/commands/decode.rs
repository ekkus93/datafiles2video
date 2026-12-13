//! `df2v decode`.

use anyhow::{Context, Result};
use df2v_core::Error as CoreError;
use df2v_core::pipeline::{DecodeOptions, DecodeStats, DecodeStatus, Decoder};

use super::Ctx;
use crate::cli::DecodeArgs;
use crate::output::Out;
use crate::units::{format_size, hex};

pub fn build_options(a: &DecodeArgs, ctx: &Ctx) -> Result<DecodeOptions> {
    let mut o = DecodeOptions {
        output: a.output.clone(),
        out_dir: a.out_dir.clone(),
        force: a.force,
        restore_metadata: !a.no_restore_metadata,
        clean_work_dir: a.clean,
        threads: ctx.global.threads.map(usize::from),
        ..DecodeOptions::default()
    };
    o.tools.ffmpeg = ctx.global.ffmpeg.clone();
    Ok(o)
}

pub fn run(a: DecodeArgs, ctx: &Ctx) -> Result<()> {
    let opts = build_options(&a, ctx)?;
    let dir = match &a.output {
        Some(f) => f.parent().map(|p| p.to_path_buf()),
        None => Some(a.out_dir.clone()),
    };
    if let Some(dir) = dir.filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating output folder {}", dir.display()))?;
    }
    let mut dec = match &a.work_dir {
        Some(dir) => Decoder::open_work_dir(dir, opts)
            .with_context(|| format!("opening work directory {}", dir.display()))?,
        None => Decoder::new(opts)?,
    };
    let mut last_status = None;
    for path in &a.videos {
        let r = dec
            .add_video(path, &ctx.progress, &ctx.cancel)
            .with_context(|| format!("reading {}", path.display()))?;
        ctx.out.detail(
            1,
            format!(
                "{}: {} frames, {} new packets",
                path.display(),
                r.frames_read,
                r.new_packets
            ),
        );
        last_status = Some(r.status);
    }
    let status = last_status.unwrap_or_else(|| dec.status());
    match dec.finish(&ctx.progress) {
        Ok(report) => {
            ctx.out.report(&report)?;
            let o = &ctx.out;
            o.info(format!(
                "Wrote {} ({})",
                report.path.display(),
                format_size(report.file.size)
            ));
            o.info(format!("SHA-256 verified: {}", hex(&report.file.sha256)));
            if report.work_dir_removed {
                o.info("Work directory removed");
            }
            o.info(if report.metadata_restored {
                "Modified time and permissions restored"
            } else {
                "Modified time and permissions not restored"
            });
            if a.stats {
                print_stats(&report.status.stats, o);
            }
            Ok(())
        }
        Err(e) => {
            match &e {
                CoreError::Incomplete(st) => {
                    ctx.out.report(&**st)?;
                    report_incomplete(st, &ctx.out);
                }
                CoreError::IntegrityMismatch { .. } => {
                    ctx.out.report(&status)?;
                }
                _ => {}
            }
            if a.stats {
                print_stats(&status.stats, &ctx.out);
            }
            Err(e).context("decoding failed")
        }
    }
}

/// Explain what is missing (stderr; shown even with `-q`).
pub fn report_incomplete(st: &DecodeStatus, out: &Out) {
    out.warn("The file cannot be rebuilt yet.");
    if !st.manifest_found {
        out.warn(
            "  No manifest was found; the videos may not belong to df2v, or the start is damaged.",
        );
        return;
    }
    if let Some(n) = st.videos_expected {
        out.warn(format!("  Videos: {} of {n} seen", st.videos_seen.len()));
    }
    if !st.videos_missing.is_empty() {
        let list: Vec<String> = st
            .videos_missing
            .iter()
            .map(|i| (i + 1).to_string())
            .collect();
        out.warn(format!("  Missing videos (by number): {}", list.join(", ")));
    }
    if let Some(fec) = &st.fec {
        out.warn(format!(
            "  Blocks rebuilt: {} of {}",
            fec.complete_blocks,
            fec.blocks.len()
        ));
        let short: Vec<_> = fec.blocks.iter().filter(|b| !b.complete).collect();
        for b in short.iter().take(10) {
            out.warn(format!(
                "  Block {}: {} of {} packets needed ({} short)",
                b.block,
                b.received_unique,
                b.needed,
                b.needed.saturating_sub(b.received_unique)
            ));
        }
        if short.len() > 10 {
            out.warn(format!("  ... and {} more blocks", short.len() - 10));
        }
        let total_short: u64 = short
            .iter()
            .map(|b| u64::from(b.needed.saturating_sub(b.received_unique)))
            .sum();
        if total_short > 0 {
            out.warn(format!("  Packets still missing at least: {total_short}"));
        }
    }
}

fn print_stats(s: &DecodeStats, out: &Out) {
    out.info(format!(
        "Frames read: {}\nTiles decoded: {}\nRecords rejected: {}\nRecords from another set: {}\n\
         Duplicate records: {}\nManifest records: {}\nUnique packets: {}\nPackets dropped early: {}",
        s.frames_read,
        s.tiles_decoded,
        s.records_rejected,
        s.records_incompatible,
        s.records_duplicate,
        s.manifest_records,
        s.packets_unique,
        s.packets_dropped_early
    ));
}
