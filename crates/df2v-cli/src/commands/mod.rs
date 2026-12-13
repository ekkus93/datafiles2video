//! Command implementations. Each takes its parsed arguments and a [`Ctx`].

use std::io::IsTerminal;

use df2v_core::CancelToken;

use crate::cli::GlobalOpts;
use crate::output::Out;
use crate::progress::CliProgress;

pub mod decode;
pub mod encode;
pub mod inspect;
pub mod simulate;
pub mod status;

/// Everything a command needs besides its own arguments.
pub struct Ctx {
    pub global: GlobalOpts,
    pub out: Out,
    pub progress: CliProgress,
    pub cancel: CancelToken,
}

impl Ctx {
    pub fn new(global: GlobalOpts, cancel: CancelToken) -> Self {
        let out = Out::new(&global);
        // Bars only for an interactive human run (not --json, -q, or a pipe).
        let bars = !global.json && !global.quiet && std::io::stderr().is_terminal();
        Ctx {
            progress: CliProgress::new(bars, global.quiet),
            out,
            global,
            cancel,
        }
    }
}
