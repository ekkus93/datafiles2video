//! `df2v simulate` (SPEC §11).

use anyhow::{Context, Result};
use df2v_core::params::QrEcc;
use df2v_core::simulate::{
    GridSweep, ProfileResult, QrSweep, SimulateOptions, SimulateReport, SweepLayout, SweepOptions,
    SweepReport, default_profile_names, describe_settings, parse_profile, profile_list, simulate,
    sweep,
};

use super::Ctx;
use super::encode::build_options;
use crate::cli::{EccArg, SimulateArgs};
use crate::error::{SimulationFailed, usage};
use crate::units::{format_duration, format_size};

/// Map the command-line arguments to library options.
pub fn build_options_sim(a: &SimulateArgs, ctx: &Ctx) -> Result<SimulateOptions> {
    let mut encode = build_options(&a.settings, &ctx.global)?;
    // Everything is written to a temporary folder; overwriting is moot.
    encode.force = true;
    let profiles = if a.profiles.is_empty() {
        default_profile_names()
    } else {
        for p in &a.profiles {
            parse_profile(p).map_err(|_| {
                usage(format!(
                    "unknown profile `{p}` (see `df2v simulate --list-profiles`)"
                ))
            })?;
        }
        a.profiles.clone()
    };
    Ok(SimulateOptions {
        encode,
        profiles,
        decode_threads: ctx.global.threads.map(usize::from),
        temp_dir: a.temp_dir.clone(),
        ..SimulateOptions::default()
    })
}

fn ecc(e: EccArg) -> QrEcc {
    match e {
        EccArg::L => QrEcc::L,
        EccArg::M => QrEcc::M,
        EccArg::Q => QrEcc::Q,
        EccArg::H => QrEcc::H,
    }
}

/// Sweep options for the CLI. The CLI has no tile-count flag, so the QR tile
/// grid is always automatic (`SweepLayout::Auto`): each candidate is fitted
/// exactly as `df2v simulate`/`encode` fits it with the same settings.
pub fn build_sweep(a: &SimulateArgs, base: SimulateOptions) -> SweepOptions {
    SweepOptions {
        base,
        qr: QrSweep {
            version: a.sweep_qr_version.clone(),
            ecc: a.sweep_qr_ecc.iter().copied().map(ecc).collect(),
            module_px: a.sweep_module_px.clone(),
        },
        grid: GridSweep {
            block_px: a.sweep_block_px.clone(),
            levels: a.sweep_levels.clone(),
            rs_parity: a.sweep_parity.clone(),
        },
        repeat: a.sweep_repeat.clone(),
        layout: SweepLayout::Auto,
        ..SweepOptions::default()
    }
}

pub fn run(a: SimulateArgs, ctx: &Ctx) -> Result<()> {
    if a.list_profiles {
        let list = profile_list();
        ctx.out.report(&list)?;
        let defaults = default_profile_names();
        for (name, desc) in list {
            let mark = if defaults.contains(&name) {
                ""
            } else {
                " (not run by default)"
            };
            ctx.out.info(format!("{name:<14} {desc}{mark}"));
        }
        return Ok(());
    }
    let file = a.file.clone().expect("clap requires FILE");
    let opts = build_options_sim(&a, ctx)?;
    if a.sweep {
        let sopts = build_sweep(&a, opts);
        let report = sweep(&file, &sopts, &ctx.progress, &ctx.cancel)
            .with_context(|| format!("sweeping {}", file.display()))?;
        ctx.out.report(&report)?;
        summarize_sweep(&report, ctx);
        if report.ranked.is_empty() {
            return Err(anyhow::Error::new(SimulationFailed(
                "no setting survived every profile".into(),
            )));
        }
        return Ok(());
    }
    let report = simulate(&file, &opts, &ctx.progress, &ctx.cancel)
        .with_context(|| format!("simulating {}", file.display()))?;
    ctx.out.report(&report)?;
    summarize(&report, ctx);
    let failed: Vec<&str> = report
        .profiles
        .iter()
        .filter(|p| !p.success)
        .map(|p| p.profile.as_str())
        .collect();
    if failed.is_empty() {
        Ok(())
    } else {
        Err(anyhow::Error::new(SimulationFailed(format!(
            "the file did not survive: {}",
            failed.join(", ")
        ))))
    }
}

fn margin(p: &ProfileResult) -> String {
    match p.recovery_margin {
        Some(m) if p.margin_is_estimate => format!("~{:+.0}%", m * 100.0),
        Some(m) => format!("{:+.0}%", m * 100.0),
        None => "-".into(),
    }
}

fn bitrate(p: &ProfileResult) -> String {
    match (p.actual_kbps, p.target_kbps) {
        (Some(a), Some(t)) => {
            let mark = if a > f64::from(t) * 1.5 { "!" } else { "" };
            format!("{a:.0}{mark} ({t})")
        }
        _ => "-".into(),
    }
}

fn summarize(r: &SimulateReport, ctx: &Ctx) {
    let secs: f64 = r.encode.videos.iter().map(|v| v.duration_secs).sum();
    ctx.out.info(format!(
        "Encoded {} into {} of video ({}), payload {}/s",
        format_size(r.input_bytes),
        format_duration(secs),
        format_size(r.encoded_bytes),
        format_size(r.encode.payload_bytes_per_sec as u64),
    ));
    ctx.out.info(format!(
        "{:<14} {:<6} {:>8} {:>8} {:>10} {:>14} {:>9}",
        "profile", "result", "lost", "margin", "size", "kbit/s (asked)", "decode"
    ));
    for p in &r.profiles {
        ctx.out.info(format!(
            "{:<14} {:<6} {:>7.1}% {:>8} {:>10} {:>14} {:>8.1}s",
            p.profile,
            if p.success { "ok" } else { "FAIL" },
            p.packet_loss_rate * 100.0,
            margin(p),
            format_size(p.transcoded_bytes),
            bitrate(p),
            p.decode_secs,
        ));
        if let Some(f) = &p.failure {
            ctx.out.detail(1, format!("  {}: {f}", p.profile));
        }
    }
    ctx.out.info(
        "lost = packets never received; margin = spare packets over the minimum \
         (~ = estimate once every block is rebuilt); ! = encoder overshot its target",
    );
}

/// `2x1 tiles`; empty when the layout was not resolved.
fn tiles_label(t: (u32, u32)) -> String {
    if t == (0, 0) {
        String::new()
    } else {
        format!("{}x{}", t.0, t.1)
    }
}

fn summarize_sweep(r: &SweepReport, ctx: &Ctx) {
    ctx.out.info(format!("Profiles: {}", r.profiles.join(", ")));
    for row in &r.rows {
        ctx.out.detail(
            1,
            format!(
                "{:<40} {:<8} {:<14} {:<4} lost {:>5.1}% {}/s",
                describe_settings(&row.settings),
                tiles_label(row.tiles),
                row.profile,
                if row.success { "ok" } else { "FAIL" },
                row.packet_loss_rate * 100.0,
                format_size(row.payload_bytes_per_sec as u64),
            ),
        );
    }
    if r.ranked.is_empty() {
        ctx.out
            .info("No setting survived every profile with enough margin.");
        return;
    }
    ctx.out
        .info("Settings that survived every profile, fastest first:");
    for s in &r.ranked {
        ctx.out.info(format!(
            "{:>3}. {:<40} {:<8} {:>9}/s  worst margin {:+.0}%",
            s.rank,
            describe_settings(&s.settings),
            tiles_label(s.tiles),
            format_size(s.payload_bytes_per_sec as u64),
            s.worst_margin * 100.0,
        ));
    }
}
