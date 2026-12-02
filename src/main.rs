//! Cargo subcommand for pruning stale build caches and listing temporary Cargo output.

use std::env;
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
    let mut progress = Progress::new(options)?;
    if options.scan_temp {
        cache::temp::scan(&env::temp_dir(), &mut progress)?;
        return Ok(());
    }
    let dirs = cargo::output_dirs(options)?;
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
