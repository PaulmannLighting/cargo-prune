//! Cargo subcommand for pruning stale incremental compilation sessions.

use std::process::ExitCode;
use std::time::SystemTime;

use bytesize::ByteSize;
use cli::Options;

mod cache;
mod cargo;
mod cli;
mod progress;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    match run(&Options::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Finds the selected output directories and reports the effect of pruning them.
fn run(options: &Options) -> Result<()> {
    let dirs = cargo::output_dirs(options)?;
    let now = SystemTime::now();
    let (display, work_progress, process_style) = progress::new()?;
    let report = cache::prune(
        &dirs.build,
        options,
        now,
        &display,
        process_style,
        &work_progress,
    );
    display.finish_and_clear();
    let report = report?;
    let action = if options.dry_run {
        "Would remove"
    } else {
        "Removed"
    };
    let size = ByteSize::b(report.bytes);
    println!(
        "{action} {} incremental session(s) ({size} of cache files)",
        report.sessions,
    );
    if report.busy > 0 {
        println!("Skipped {} locked session(s)", report.busy);
    }
    if options.artifacts {
        let artifacts = cache::artifacts::prune(&dirs, options, now, action)?;
        let size = ByteSize::b(artifacts.bytes);
        println!("{action} {} build artifact(s) ({size})", artifacts.count);
        if artifacts.busy > 0 {
            println!("Skipped {} locked Cargo profile(s)", artifacts.busy);
        }
    }
    Ok(())
}
