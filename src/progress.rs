//! Terminal rendering and ETA tracking for cache pruning.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use bytesize::ByteSize;
use indicatif::style::TemplateError;
use indicatif::{HumanDuration, ProgressBar, ProgressState, ProgressStyle};

use crate::cli::Options;

#[cfg(test)]
mod tests;

const SCAN_TEMPLATE: &str = "{spinner} [{elapsed_precise}] {msg}";
const PROCESS_TEMPLATE: &str = concat!(
    "{spinner} [{elapsed_precise}] [{wide_bar}] {pos}/{len} {items}",
    " | ETA {remaining} | {msg}\n  {prefix}",
);
const PROGRESS_TICK: Duration = Duration::from_millis(100);
const DRY_RUN_ITEM_WORK: u64 = 1;

/// Status shown while checking sessions.
const CHECKING: &str = "Checking";

/// Estimated processing work and logical bytes to remove for one item.
#[derive(Clone, Copy, Default)]
pub struct Estimate {
    pub(crate) work: u64,
    pub(crate) bytes: u64,
}

/// The terminal display, weighted ETA tracker, and totals for a prune operation.
pub struct Progress {
    display: ProgressBar,
    work: ProgressBar,
    style: ProgressStyle,
    preview_label: Option<&'static str>,
    remaining: Estimate,
    count: usize,
    bytes: u64,
}

impl Progress {
    /// Creates the display and the hidden ETA tracker.
    pub fn new(options: &Options) -> Result<Self, TemplateError> {
        let scan_installs = matches!(options.failed_install_dir, Some(None));
        let (scan_message, items) = if scan_installs {
            (
                "Scanning for temporary Cargo install directories",
                "directories",
            )
        } else if options.failed_install_dir.is_some() {
            ("Scanning temporary Cargo install directory", "directory")
        } else if options.artifacts {
            ("Scanning incremental caches and build artifacts", "items")
        } else {
            ("Scanning incremental caches", "sessions")
        };
        let preview_label = if scan_installs {
            Some("found")
        } else {
            options.dry_run.then_some("eligible")
        };
        let display = ProgressBar::new_spinner()
            .with_style(ProgressStyle::with_template(SCAN_TEMPLATE)?)
            .with_message(scan_message);
        let work = ProgressBar::hidden();
        let eta = work.clone();
        let style = ProgressStyle::with_template(PROCESS_TEMPLATE)?
            .with_key(
                "items",
                move |_: &ProgressState, writer: &mut dyn fmt::Write| {
                    let _ = writer.write_str(items);
                },
            )
            .with_key(
                "remaining",
                move |state: &ProgressState, writer: &mut dyn fmt::Write| {
                    let duration = eta.eta();
                    let _ = if duration.is_zero() && state.len() != Some(state.pos()) {
                        writer.write_str("--")
                    } else {
                        write!(writer, "{:#}", HumanDuration(duration))
                    };
                },
            );
        Ok(Self {
            display,
            work,
            style,
            preview_label,
            remaining: Estimate::default(),
            count: 0,
            bytes: 0,
        })
    }

    /// Starts the spinner and indicates whether to size potential removals during the scan.
    pub fn start_scan(&self) -> bool {
        if self.display.is_hidden() {
            return false;
        }
        self.display.tick();
        self.display.enable_steady_tick(PROGRESS_TICK);
        self.preview_label.is_none()
    }

    /// Switches to a determinate bar for all discovered items.
    pub fn start_processing<I>(&mut self, items: usize, estimates: I)
    where
        I: IntoIterator<Item = Estimate>,
    {
        if self.display.is_hidden() || items == 0 {
            return;
        }
        if self.preview_label.is_some() {
            self.remaining.work = (items as u64).saturating_mul(DRY_RUN_ITEM_WORK);
        } else {
            for estimate in estimates {
                self.remaining.work = self.remaining.work.saturating_add(estimate.work);
                self.remaining.bytes = self.remaining.bytes.saturating_add(estimate.bytes);
            }
        }
        self.work.set_length(self.remaining.work);
        self.work.reset_eta();
        self.display.set_length(items as u64);
        self.checking();
        self.display.set_message(self.message());
        self.display.set_style(self.style.clone());
        self.display.force_draw();
    }

    /// Advances the item count and reconciles its estimate with the work and bytes observed.
    pub fn record(&mut self, estimate: Estimate, work: u64, removed_bytes: Option<u64>) {
        if self.display.is_hidden() {
            return;
        }
        let (estimated_work, completed) = if self.preview_label.is_some() {
            (DRY_RUN_ITEM_WORK, DRY_RUN_ITEM_WORK)
        } else {
            (estimate.work, work)
        };
        self.remaining.work = self.remaining.work.saturating_sub(estimated_work);
        self.remaining.bytes = self.remaining.bytes.saturating_sub(estimate.bytes);
        self.work.update(|state| {
            let position = state.pos().saturating_add(completed);
            state.set_len(position.saturating_add(self.remaining.work));
            state.set_pos(position);
        });
        if let Some(bytes) = removed_bytes {
            self.count += 1;
            self.bytes = self.bytes.saturating_add(bytes);
        }
        self.display.inc(1);
        if removed_bytes.is_some() || estimate.bytes > 0 {
            self.display.set_message(self.message());
        }
    }

    /// Displays the logical size of the item being removed.
    pub fn removing(&self, bytes: u64) {
        self.display
            .set_prefix(format!("Removing ({})", ByteSize::b(bytes)));
    }

    /// Restores the checking status after a removal.
    pub fn checking(&self) {
        self.display.set_prefix(CHECKING);
    }

    /// Prints an item listing while the progress display is suspended.
    pub fn list(&self, action: &str, path: &Path, bytes: u64) {
        let size = ByteSize::b(bytes);
        self.display
            .suspend(|| println!("{action} {} ({size})", path.display()));
    }

    /// Draws the completed bar before it is cleared for the summary.
    pub fn draw(&self) {
        self.display.force_draw();
    }

    /// Clears the display after success or failure.
    pub fn finish(&self) {
        self.display.finish_and_clear();
    }

    /// Formats the running count and byte totals.
    fn message(&self) -> String {
        let size = ByteSize::b(self.bytes);
        if let Some(label) = self.preview_label {
            return format!("{} {label} ({size})", self.count);
        }
        let total = ByteSize::b(self.bytes.saturating_add(self.remaining.bytes));
        format!("{} removed ({size}/{total})", self.count)
    }
}
