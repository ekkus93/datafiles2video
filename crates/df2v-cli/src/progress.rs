//! Progress bars for `ProgressSink` events.

use std::collections::HashMap;
use std::sync::Mutex;

use df2v_core::{Event, ProgressSink, Stage};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

/// Plain-word name of a stage.
pub fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Hashing => "Hashing file",
        Stage::Fec => "Adding repair data",
        Stage::Rendering => "Drawing frames",
        Stage::Writing => "Writing video",
        Stage::Reading => "Reading frames",
        Stage::Detecting => "Finding codes",
        Stage::Rebuilding => "Rebuilding file",
        Stage::Verifying => "Checking SHA-256",
    }
}

/// Shows a bar per stage and a line per video on stderr. Bars are drawn only
/// when `bars` is true; warnings are printed unless `quiet`.
pub struct CliProgress {
    multi: MultiProgress,
    bars: bool,
    quiet: bool,
    state: Mutex<HashMap<Stage, ProgressBar>>,
}

impl CliProgress {
    pub fn new(bars: bool, quiet: bool) -> Self {
        CliProgress {
            multi: MultiProgress::new(),
            bars,
            quiet,
            state: Mutex::new(HashMap::new()),
        }
    }

    fn println(&self, line: String) {
        if self.bars {
            let _ = self.multi.println(line);
        } else {
            eprintln!("{line}");
        }
    }

    fn make_bar(&self, stage: Stage, total: Option<u64>) -> ProgressBar {
        let bar = match total {
            Some(t) => {
                let b = ProgressBar::new(t);
                b.set_style(
                    ProgressStyle::with_template(
                        "{prefix:<20} [{bar:30}] {percent:>3}%  {elapsed_precise} (eta {eta})",
                    )
                    .unwrap_or_else(|_| ProgressStyle::default_bar())
                    .progress_chars("=> "),
                );
                b
            }
            None => {
                let b = ProgressBar::new_spinner();
                b.set_style(
                    ProgressStyle::with_template("{prefix:<20} {spinner} {pos} {elapsed_precise}")
                        .unwrap_or_else(|_| ProgressStyle::default_spinner()),
                );
                b.enable_steady_tick(std::time::Duration::from_millis(120));
                b
            }
        };
        bar.set_prefix(stage_name(stage));
        self.multi.add(bar)
    }
}

impl ProgressSink for CliProgress {
    fn event(&self, e: Event) {
        match e {
            Event::Warning { message } => {
                if !self.quiet {
                    self.println(format!("warning: {message}"));
                }
            }
            _ if self.quiet => {}
            Event::VideoStarted { path, .. } => {
                self.println(format!("Video: {}", path.display()));
            }
            _ if !self.bars => {}
            Event::StageStarted { stage, total } => {
                let bar = self.make_bar(stage, total);
                if let Ok(mut st) = self.state.lock() {
                    st.insert(stage, bar);
                }
            }
            Event::Progress { stage, done, total } => {
                if let Ok(mut st) = self.state.lock() {
                    let bar = st
                        .entry(stage)
                        .or_insert_with(|| self.make_bar(stage, total));
                    if let Some(t) = total {
                        bar.set_length(t);
                    }
                    bar.set_position(done);
                }
            }
            Event::StageFinished { stage } => {
                if let Ok(mut st) = self.state.lock()
                    && let Some(bar) = st.remove(&stage)
                {
                    bar.finish();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_is_send_sync_and_handles_events() {
        fn assert_sync<T: Send + Sync>() {}
        assert_sync::<CliProgress>();
        let p = CliProgress::new(false, true);
        p.event(Event::StageStarted {
            stage: Stage::Hashing,
            total: Some(10),
        });
        p.event(Event::Progress {
            stage: Stage::Hashing,
            done: 5,
            total: Some(10),
        });
        p.event(Event::StageFinished {
            stage: Stage::Hashing,
        });
    }

    #[test]
    fn stage_names_are_plain_words() {
        assert_eq!(stage_name(Stage::Fec), "Adding repair data");
    }
}
