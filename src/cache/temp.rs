//! Inventory recognizable Cargo output directories under the process temporary directory.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use super::artifacts::{PACKAGE, PACKAGE_SCRATCH, has_profile_lock, package_archives};
use super::{TreeStats, at, directories, is_dir, is_reparse_point, metadata};
use crate::progress::{Estimate, Progress};

const RUSTC_INFO: &str = ".rustc_info.json";
const CACHE_TAG: &str = "CACHEDIR.TAG";
const WORKSPACE_TARGET: &str = "target";

/// Lists and sizes Cargo output roots without taking locks or removing files.
pub fn scan(temp: &Path, progress: &mut Progress) -> io::Result<()> {
    let temp = at(temp, temp.canonicalize())?;
    progress.start_scan();
    let result = collect(&temp, progress);
    progress.draw();
    progress.finish();
    let mut candidates = result?;
    candidates.sort_unstable_by(|(left_path, left_size), (right_path, right_size)| {
        right_size
            .cmp(left_size)
            .then_with(|| left_path.cmp(right_path))
    });
    for (path, size) in &candidates {
        if let Some(size) = size {
            progress.list("Cargo output", path, *size);
        } else {
            println!("Cargo output {} (size unavailable)", path.display());
        }
    }
    println!(
        "Found {} Cargo output director{} under {}",
        candidates.len(),
        if candidates.len() == 1 { "y" } else { "ies" },
        temp.display()
    );
    Ok(())
}

/// Checks immediate children and the conventional target directory of scratch checkouts.
fn collect(temp: &Path, progress: &mut Progress) -> io::Result<Vec<(PathBuf, Option<u64>)>> {
    let children = directories(temp)?;
    progress.start_processing(children.len(), []);
    let mut candidates = Vec::new();
    for child in children {
        if !is_dir(&child)? {
            progress.record(Estimate::default(), u64::default(), None);
            continue;
        }
        let nested = child.join(WORKSPACE_TARGET);
        let mut found_bytes = None;
        for path in [child, nested] {
            match is_output(&path) {
                Ok(true) => {
                    let size = TreeStats::read(&path)
                        .ok()
                        .flatten()
                        .map(|stats| stats.bytes);
                    found_bytes = Some(size.unwrap_or_default());
                    candidates.push((path, size));
                    // The already-discovered root accounts for any nested output.
                    break;
                }
                Ok(false) => {}
                Err(error) if error.kind() == ErrorKind::PermissionDenied => break,
                Err(error) => return Err(error),
            }
        }
        progress.record(Estimate::default(), u64::default(), found_bytes);
    }
    Ok(candidates)
}

/// Recognizes Cargo's optional rustc cache, build locks, or packaged output.
fn is_output(path: &Path) -> io::Result<bool> {
    if !is_dir(path)? {
        return Ok(false);
    }
    let package = path.join(PACKAGE);
    if is_marker(&path.join(RUSTC_INFO))?
        || has_profile_lock(path)?
        || (is_marker(&path.join(CACHE_TAG))?
            && (!package_archives(&package)?.is_empty()
                || !package_archives(&package.join(PACKAGE_SCRATCH))?.is_empty()))
    {
        return Ok(true);
    }
    for profile_or_target in directories(path)? {
        // A scratch checkout's target directory is checked as its own output root.
        if profile_or_target
            .file_name()
            .is_some_and(|name| name == WORKSPACE_TARGET)
            || !is_dir(&profile_or_target)?
        {
            continue;
        }
        if has_profile_lock(&profile_or_target)? {
            return Ok(true);
        }
        for profile in directories(&profile_or_target)? {
            if is_dir(&profile)? && has_profile_lock(&profile)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Checks for a regular marker file without following links.
fn is_marker(path: &Path) -> io::Result<bool> {
    Ok(metadata(path)?.is_some_and(|info| info.is_file() && !is_reparse_point(&info)))
}
