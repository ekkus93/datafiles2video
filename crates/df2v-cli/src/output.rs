//! Where human and machine output goes (SPEC §13.2).

use anyhow::Context;

use crate::cli::GlobalOpts;

/// Output policy: `--json` sends reports to stdout and messages to stderr;
/// `-q` silences summaries; `-v` adds detail.
#[derive(Debug, Clone, Copy)]
pub struct Out {
    pub json: bool,
    pub quiet: bool,
    pub verbose: u8,
}

impl Out {
    pub fn new(g: &GlobalOpts) -> Self {
        Out {
            json: g.json,
            quiet: g.quiet,
            verbose: g.verbose,
        }
    }

    /// A normal line: stdout, or stderr with `--json`; hidden by `-q`.
    pub fn info(&self, msg: impl AsRef<str>) {
        if self.quiet {
            return;
        }
        if self.json {
            eprintln!("{}", msg.as_ref());
        } else {
            println!("{}", msg.as_ref());
        }
    }

    /// Extra detail shown with `-v` (level 1) or `-vv` (level 2).
    pub fn detail(&self, level: u8, msg: impl AsRef<str>) {
        if self.verbose >= level {
            self.info(msg);
        }
    }

    /// A line that is shown even with `-q` (always on stderr).
    pub fn warn(&self, msg: impl AsRef<str>) {
        eprintln!("{}", msg.as_ref());
    }

    /// Print `report` as JSON on stdout when `--json` is set.
    pub fn report<T: serde::Serialize>(&self, report: &T) -> anyhow::Result<()> {
        if self.json {
            let s = serde_json::to_string_pretty(report).context("serializing the report")?;
            println!("{s}");
        }
        Ok(())
    }
}
