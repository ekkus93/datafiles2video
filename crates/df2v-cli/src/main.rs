//! `df2v`: command-line front end (SPEC §13).

mod cli;
mod commands;
mod error;
mod output;
mod progress;
mod units;

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use clap::Parser;
use df2v_core::CancelToken;

use cli::{Cli, Command};
use commands::Ctx;
use error::{EXIT_CANCELLED, NotImplemented, exit_code, is_cancelled, to_exit};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let cancel = CancelToken::new();
    install_ctrlc(cancel.clone());
    let ctx = Ctx::new(cli.global.clone(), cancel);
    match run(cli.command, &ctx) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if is_cancelled(&err) {
                eprintln!("cancelled");
            } else {
                eprintln!("error: {err:#}");
            }
            to_exit(exit_code(&err))
        }
    }
}

fn run(command: Command, ctx: &Ctx) -> Result<()> {
    match command {
        Command::Encode(a) => commands::encode::run(a, ctx),
        Command::Decode(a) => commands::decode::run(a, ctx),
        Command::Inspect(a) => commands::inspect::run(a, ctx),
        Command::Status(_) => Err(anyhow::Error::new(NotImplemented("status".into()))),
        Command::Simulate(a) => commands::simulate::run(a, ctx),
    }
}

/// First Ctrl-C asks the running operation to stop; the second exits at once.
fn install_ctrlc(cancel: CancelToken) {
    let seen = AtomicBool::new(false);
    let result = ctrlc::set_handler(move || {
        if seen.swap(true, Ordering::SeqCst) {
            std::process::exit(i32::from(EXIT_CANCELLED));
        }
        cancel.cancel();
    });
    if let Err(e) = result {
        eprintln!("warning: Ctrl-C handling is unavailable: {e}");
    }
}
