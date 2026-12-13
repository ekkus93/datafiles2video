//! `df2v status`.

use anyhow::{Context, Result};
use df2v_core::pipeline::Decoder;

use super::Ctx;
use crate::cli::StatusArgs;
use crate::units::{format_size, hex};

pub fn run(a: StatusArgs, ctx: &Ctx) -> Result<()> {
    let st = Decoder::work_dir_status(&a.work_dir)
        .with_context(|| format!("reading work directory {}", a.work_dir.display()))?;
    ctx.out.report(&st)?;
    if ctx.global.json {
        return Ok(());
    }
    let o = &ctx.out;
    if let Some(id) = &st.set_id {
        o.info(format!("Set: {id}"));
    }
    if let Some(f) = &st.file {
        o.info(format!(
            "File: {} ({}, SHA-256 {})",
            f.name.as_deref().unwrap_or("(name withheld)"),
            format_size(f.size),
            hex(&f.sha256)
        ));
    }
    if let Some(n) = st.videos_expected {
        o.info(format!("Videos: {} of {n} seen", st.videos_seen.len()));
    }
    if !st.videos_missing.is_empty() {
        let list: Vec<String> = st
            .videos_missing
            .iter()
            .map(|i| (i + 1).to_string())
            .collect();
        o.info(format!("Missing videos (by number): {}", list.join(", ")));
    }
    if let Some(fec) = &st.fec {
        o.info(format!(
            "Blocks rebuilt: {} of {}",
            fec.complete_blocks,
            fec.blocks.len()
        ));
        for b in fec.blocks.iter().filter(|b| !b.complete) {
            o.info(format!(
                "  Block {}: {} of {} packets needed ({} short)",
                b.block,
                b.received_unique,
                b.needed,
                b.needed.saturating_sub(b.received_unique)
            ));
        }
    }
    o.info(if st.complete {
        "The file can be rebuilt now: run decode with --work-dir to write it."
    } else {
        "The file cannot be rebuilt yet."
    });
    Ok(())
}
