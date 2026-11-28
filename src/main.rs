//! Cargo subcommand for pruning stale incremental compilation sessions.

use std::process::ExitCode;
use std::time::SystemTime;

use bytesize::ByteSize;
use cli::Options;
use progress::Progress;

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
    let mut progress = Progress::new(options.dry_run, options.artifacts)?;
    let report = cache::prune(&dirs, options, SystemTime::now(), &mut progress);
    progress.finish();
    let report = report?;
    let action = options.action();
    let size = ByteSize::b(report.bytes);
    println!(
        "{action} {} incremental session(s) ({size} of cache files)",
        report.sessions,
    );
    if report.busy > 0 {
        println!("Skipped {} locked session(s)", report.busy);
    }
    if options.artifacts {
        let artifacts = report.artifacts;
        let size = ByteSize::b(artifacts.bytes);
        println!("{action} {} build artifact(s) ({size})", artifacts.count);
        if artifacts.busy > 0 {
            println!("Skipped {} locked Cargo profile(s)", artifacts.busy);
        }
    }
    Ok(())
}
