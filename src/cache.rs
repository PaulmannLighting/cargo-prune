//! Discover and prune rustc sessions under Cargo's incremental cache directories.

use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(unix)]
use rustix::fs::{FlockOperation, fcntl_lock};
#[cfg(unix)]
use rustix::io::Errno;

use crate::cargo::OutputDirs;
use crate::cli::Options;
use crate::progress::{Estimate, Progress};

pub mod artifacts;
pub mod temp;

const INCREMENTAL: &str = "incremental";
const HOST: &str = "host";
const WORKING: &str = "working";
const CRATE_HASH_LEN: usize = 13;
const TIMESTAMP_LEN: usize = 10;
const NONCE_LEN: usize = 7;
const SESSION_HASH_LEN: usize = 25;
const BASE_ITEM_WORK: u64 = 1;
const BYTES_PER_WORK_UNIT: u64 = 1024 * 1024;

/// Counters for the current prune operation.
#[derive(Default)]
pub struct Report {
    pub(crate) sessions: usize,
    pub(crate) bytes: u64,
    pub(crate) busy: usize,
    pub(crate) artifacts: artifacts::Report,
}

/// A recognized rustc session and the lock shared by its working and completed names.
struct Session {
    path: PathBuf,
    lock_path: PathBuf,
    completed: bool,
    modified: SystemTime,
}

/// A discovered session with its retention decision and sizing result.
struct PlannedSession {
    session: Session,
    retained: bool,
    estimate: Estimate,
}

/// Work performed and the logical size of an eligible removal, if any.
#[derive(Default)]
struct Outcome {
    work: u64,
    bytes: Option<u64>,
}

/// Eligibility of the lock file at the time of the operation.
enum CacheLock {
    Held(File),

    Missing,

    Busy,

    Unknown,
}

/// File bytes, filesystem entries, and most recent modification time in a directory tree.
struct TreeStats {
    bytes: u64,
    entries: u64,
    modified: SystemTime,
}

/// Plans all requested removals before processing them with one progress display.
pub fn prune(
    dirs: &OutputDirs,
    options: &Options,
    now: SystemTime,
    progress: &mut Progress,
) -> io::Result<Report> {
    let estimate_sizes = progress.start_scan();
    let sessions = plan_sessions(&dirs.build, options, now, estimate_sizes)?;
    let artifacts = if options.artifacts {
        artifacts::Plan::scan(dirs, options, now, estimate_sizes)?
    } else {
        artifacts::Plan::default()
    };
    progress.start_processing(
        sessions.len().saturating_add(artifacts.len()),
        sessions
            .iter()
            .map(|item| item.estimate)
            .chain(artifacts.estimates()),
    );

    let mut report = Report::default();
    for item in sessions {
        let outcome = if item.retained {
            Outcome::default()
        } else {
            item.session
                .prune(options, now, &mut report.busy, progress)?
        };
        if let Some(bytes) = outcome.bytes {
            report.sessions += 1;
            report.bytes = report.bytes.saturating_add(bytes);
        }
        progress.record(item.estimate, outcome.work, outcome.bytes);
    }
    report.artifacts = artifacts.prune(options, now, progress)?;
    progress.draw();
    Ok(report)
}

/// Discovers the selected incremental sessions and applies retention.
fn plan_sessions(
    root: &Path,
    options: &Options,
    now: SystemTime,
    estimate_sizes: bool,
) -> io::Result<Vec<PlannedSession>> {
    let Some(root) = optional(fs::canonicalize(root))? else {
        return Ok(Vec::new());
    };
    let mut plan = Vec::new();
    for dir in directories(&root)? {
        if options
            .target
            .as_deref()
            .is_none_or(|target| target == HOST)
        {
            scan_profile(&dir, options, now, estimate_sizes, &mut plan)?;
        }
        if options
            .target
            .as_deref()
            .is_none_or(|target| target != HOST && dir.file_name() == Some(target))
        {
            for profile in directories(&dir)? {
                scan_profile(&profile, options, now, estimate_sizes, &mut plan)?;
            }
        }
    }

    Ok(plan)
}

/// Discovers sessions and applies retention within each crate, newest first.
fn scan_profile(
    profile: &Path,
    options: &Options,
    now: SystemTime,
    estimate_sizes: bool,
    plan: &mut Vec<PlannedSession>,
) -> io::Result<()> {
    if options
        .profile
        .as_deref()
        .is_some_and(|name| profile.file_name() != Some(name))
    {
        return Ok(());
    }
    let incremental = profile.join(INCREMENTAL);
    if !metadata(&incremental)?.is_some_and(|info| info.is_dir()) {
        return Ok(());
    }

    for crate_dir in directories(&incremental)? {
        if !crate_dir
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.rsplit_once('-'))
            .is_some_and(|(name, hash)| !name.is_empty() && is_base36(hash, CRATE_HASH_LEN))
        {
            continue;
        }
        let mut sessions = Vec::new();
        for dir in directories(&crate_dir)? {
            if let Some(session) = Session::read(dir)? {
                sessions.push(session);
            }
        }
        // rustc encodes the timestamp at a fixed width, so it sorts chronologically.
        sessions.sort_unstable_by(|left, right| right.path.cmp(&left.path));
        let mut keep = options.keep_last;
        for session in sessions {
            let retained = session.completed && keep > 0;
            if retained {
                keep -= 1;
            }
            let estimate = if estimate_sizes && !retained {
                session.estimate(now, options)
            } else {
                Estimate::default()
            };
            plan.push(PlannedSession {
                session,
                retained,
                estimate,
            });
        }
    }
    Ok(())
}

impl Session {
    /// Recognizes `s-<timestamp>-<nonce>-<hash|working>` session directories.
    fn read(path: PathBuf) -> io::Result<Option<Self>> {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return Ok(None);
        };
        let mut parts = name.split('-');
        let (Some("s"), Some(timestamp), Some(nonce), Some(state), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Ok(None);
        };
        let completed = state != WORKING;
        if !is_base36(timestamp, TIMESTAMP_LEN)
            || !is_base36(nonce, NONCE_LEN)
            || (completed && !is_base36(state, SESSION_HASH_LEN))
        {
            return Ok(None);
        }
        let Some(info) = metadata(&path)?.filter(Metadata::is_dir) else {
            return Ok(None);
        };
        let lock_path = path.with_file_name(format!("s-{timestamp}-{nonce}.lock"));
        let modified = at(&path, info.modified())?;
        Ok(Some(Self {
            path,
            lock_path,
            completed,
            modified,
        }))
    }

    /// Sizes a potential removal while holding its lock, without changing the cache.
    fn estimate(&self, now: SystemTime, options: &Options) -> Estimate {
        if !is_old(self.modified, now, options) {
            return Estimate::default();
        }
        let Ok(_lock @ (CacheLock::Held(_) | CacheLock::Missing)) =
            CacheLock::try_acquire(&self.lock_path)
        else {
            return Estimate::default();
        };
        // Sizing is advisory. Processing rechecks the session and reports current I/O errors.
        TreeStats::read(&self.path)
            .ok()
            .flatten()
            .map_or_else(Estimate::default, |stats| stats.estimate(now, options))
    }

    /// Checks the age, removes the session under its lock, and returns the work performed.
    fn prune(
        &self,
        options: &Options,
        now: SystemTime,
        busy: &mut usize,
        progress: &Progress,
    ) -> io::Result<Outcome> {
        if !is_old(self.modified, now, options) {
            return Ok(Outcome::default());
        }
        let lock = CacheLock::try_acquire(&self.lock_path)?;
        match lock {
            CacheLock::Busy => {
                *busy += 1;
                return Ok(Outcome::default());
            }
            CacheLock::Unknown => return Ok(Outcome::default()),
            _ => {}
        }
        let Some(stats) = TreeStats::read(&self.path)? else {
            return Ok(Outcome::default());
        };
        if !is_old(stats.modified, now, options) {
            return Ok(Outcome {
                work: stats.work(false),
                bytes: None,
            });
        }

        if !options.dry_run {
            progress.removing(stats.bytes);
            let removed = optional(at(&self.path, fs::remove_dir_all(&self.path)))?;
            progress.checking();
            if removed.is_none() {
                return Ok(Outcome {
                    work: stats.work(false),
                    bytes: None,
                });
            }
            if let CacheLock::Held(_) = &lock {
                optional(at(&self.lock_path, fs::remove_file(&self.lock_path)))?;
            }
        }
        if options.dry_run || options.verbose {
            progress.list(options.action(), &self.path, stats.bytes);
        }
        Ok(Outcome {
            work: stats.work(!options.dry_run),
            bytes: Some(stats.bytes),
        })
    }
}

impl CacheLock {
    /// Tries both lock styles on Unix for compatibility with older toolchains.
    fn try_acquire(path: &Path) -> io::Result<Self> {
        match metadata(path)? {
            Some(info) if info.is_file() && !is_reparse_point(&info) => {}
            Some(_) => return Ok(Self::Unknown),
            None => return Ok(Self::Missing),
        }
        let Some(file) = optional(at(
            path,
            OpenOptions::new().read(true).write(true).open(path),
        ))?
        else {
            return Ok(Self::Missing);
        };

        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(Self::Busy),
            Err(TryLockError::Error(error)) => return at(path, Err(error)),
        }
        #[cfg(unix)]
        match fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(Errno::ACCESS | Errno::AGAIN) => return Ok(Self::Busy),
            Err(error) => return at(path, Err(error.into())),
        }
        Ok(Self::Held(file))
    }
}

impl TreeStats {
    /// Estimates the cost of checking an item and reports bytes for eligible removals.
    fn estimate(&self, now: SystemTime, options: &Options) -> Estimate {
        let removing = is_old(self.modified, now, options);
        Estimate {
            work: self.work(removing),
            bytes: if removing { self.bytes } else { 0 },
        }
    }

    /// Weights filesystem entries and, for removals, logical file size.
    const fn work(&self, removing: bool) -> u64 {
        let size_work = if removing {
            self.bytes.div_ceil(BYTES_PER_WORK_UNIT)
        } else {
            0
        };
        BASE_ITEM_WORK
            .saturating_add(self.entries)
            .saturating_add(size_work)
    }

    /// Inspects a complete directory tree without following symlinks or accepting special files.
    fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(root) = metadata(path)?.filter(|info| info.is_dir() && !is_reparse_point(info))
        else {
            return Ok(None);
        };
        let mut stats = Self {
            bytes: 0,
            entries: 0,
            modified: at(path, root.modified())?,
        };
        let mut pending = vec![path.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let Some(entries) = optional(at(&dir, fs::read_dir(&dir)))? else {
                return Ok(None);
            };
            for entry in entries {
                let entry = at(&dir, entry)?;
                let path = entry.path();
                let Some(info) = optional(at(&path, entry.metadata()))? else {
                    return Ok(None);
                };
                if is_reparse_point(&info) {
                    return Ok(None);
                } else if info.is_dir() {
                    pending.push(path.clone());
                } else if info.is_file() {
                    stats.bytes = stats.bytes.saturating_add(info.len());
                } else {
                    return Ok(None);
                }
                stats.entries += 1;
                stats.modified = stats.modified.max(at(&path, info.modified())?);
            }
        }
        Ok(Some(stats))
    }
}

/// Lists real immediate subdirectories in a reproducible order.
fn directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if let Some(entries) = optional(at(root, fs::read_dir(root)))? {
        for entry in entries {
            let entry = at(root, entry)?;
            if optional(at(&entry.path(), entry.file_type()))?.is_some_and(|kind| kind.is_dir()) {
                paths.push(entry.path());
            }
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

/// Validates the lowercase, fixed-width identifiers used in rustc cache names.
fn is_base36(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// Checks the age against one reference time, preserving future-dated entries.
fn is_old(modified: SystemTime, now: SystemTime, options: &Options) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age >= options.age)
}

/// Reads metadata without following symlinks.
fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    optional(at(path, fs::symlink_metadata(path)))
}

/// Checks for a directory without following symbolic links or Windows reparse points.
fn is_dir(path: &Path) -> io::Result<bool> {
    Ok(metadata(path)?.is_some_and(|info| info.is_dir() && !is_reparse_point(&info)))
}

/// Detects Windows reparse points, including directory junctions.
#[cfg(windows)]
fn is_reparse_point(info: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// On other platforms, directory entries are checked by file type.
#[cfg(not(windows))]
const fn is_reparse_point(_: &Metadata) -> bool {
    false
}

/// Treats entries concurrently removed by Cargo or rustc as absent.
fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Adds the affected path to a filesystem error.
fn at<T>(path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}
