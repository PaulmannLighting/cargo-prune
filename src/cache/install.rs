//! Cleanup of a temporary build directory reported by a failed `cargo install`.

use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::{fs, io};

use bytesize::ByteSize;

use super::artifacts::lock_profiles;
use super::{TreeStats, at, directories, is_old, is_reparse_point, metadata, optional};
use crate::cli::Options;
use crate::progress::Progress;

const DIRECTORY_PREFIX: &str = "cargo-install";
const RANDOM_SUFFIX_LEN: usize = 6;

/// Result of checking a temporary install directory.
enum Report {
    Skipped,

    Locked,

    MissingLocks,

    Eligible(u64),
}

/// Checks and removes one confirmed failed install's temporary build directory.
pub fn prune(
    path: &Path,
    temp: &Path,
    options: &Options,
    now: SystemTime,
    progress: &mut Progress,
) -> io::Result<()> {
    let path = resolve(path, temp)?;
    progress.start_scan();
    let report = prune_directory(&path, options, now, progress);
    progress.draw();
    progress.finish();
    let bytes = match report? {
        Report::Eligible(bytes) => Some(bytes),
        Report::Locked => {
            println!("Skipped locked Cargo install directory {}", path.display());
            None
        }
        Report::MissingLocks => {
            println!(
                "Skipped {} because no Cargo build lock was found",
                path.display()
            );
            None
        }
        Report::Skipped => None,
    };
    let count = usize::from(bytes.is_some());
    let size = ByteSize::b(bytes.unwrap_or_default());
    println!(
        "{} {count} temporary Cargo install directory(s) ({size})",
        options.action()
    );
    Ok(())
}

/// Restricts cleanup to a Cargo-named immediate child of the platform's temporary directory.
fn resolve(path: &Path, temp: &Path) -> io::Result<PathBuf> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{}: expected a cargo-install temporary directory",
                path.display()
            ),
        )
    };
    let name = path.file_name().and_then(|name| name.to_str());
    let Some(name) = name.filter(|name| {
        name.strip_prefix(DIRECTORY_PREFIX).is_some_and(|suffix| {
            suffix.len() == RANDOM_SUFFIX_LEN
                && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
    }) else {
        return Err(invalid());
    };
    let parent = path.parent().ok_or_else(invalid)?;
    let temp = at(temp, fs::canonicalize(temp))?;
    if at(parent, fs::canonicalize(parent))? != temp {
        return Err(invalid());
    }
    Ok(temp.join(name))
}

/// Holds the existing locks for host and cross-target profiles through inspection and removal.
fn prune_directory(
    path: &Path,
    options: &Options,
    now: SystemTime,
    progress: &mut Progress,
) -> io::Result<Report> {
    let Some(root) = metadata(path)? else {
        return Ok(Report::Skipped);
    };
    if !root.is_dir() || is_reparse_point(&root) {
        return at(
            path,
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a real directory",
            )),
        );
    }

    let mut profiles = vec![path.to_path_buf()];
    for dir in directories(path)? {
        if metadata(&dir)?.is_some_and(|info| info.is_dir() && !is_reparse_point(&info)) {
            for profile in directories(&dir)? {
                if metadata(&profile)?.is_some_and(|info| info.is_dir() && !is_reparse_point(&info))
                {
                    profiles.push(profile);
                }
            }
            profiles.push(dir);
        }
    }
    let Some(locks) = lock_profiles(&profiles)? else {
        return Ok(Report::Locked);
    };
    if locks.is_empty() {
        return Ok(Report::MissingLocks);
    }

    let Some(stats) = TreeStats::read(path)? else {
        return Ok(Report::Skipped);
    };
    let estimate = stats.estimate(now, options);
    let estimates = [estimate];
    progress.start_processing(estimates.len(), estimates);
    if !is_old(stats.modified, now, options) {
        progress.record(estimate, stats.work(false), None);
        return Ok(Report::Skipped);
    }
    if !options.dry_run {
        progress.removing(stats.bytes);
        let removed = optional(at(path, fs::remove_dir_all(path)))?;
        progress.checking();
        if removed.is_none() {
            progress.record(estimate, stats.work(false), None);
            return Ok(Report::Skipped);
        }
    }
    if options.dry_run || options.verbose {
        progress.list(options.action(), path, stats.bytes);
    }
    progress.record(estimate, stats.work(!options.dry_run), Some(stats.bytes));
    Ok(Report::Eligible(stats.bytes))
}
