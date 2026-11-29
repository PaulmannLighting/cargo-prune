//! Age-based cleanup of Cargo's profile-scoped build outputs.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{
    CacheLock, HOST, INCREMENTAL, Outcome, TreeStats, at, directories, is_old, metadata, optional,
};
use crate::cargo::OutputDirs;
use crate::cli::Options;
use crate::progress::{Estimate, Progress};

const LOCK_FILES: [&str; 3] = [".cargo-build-lock", ".cargo-lock", ".cargo-artifact-lock"];
const DEPS: &str = "deps";
const EXAMPLES: &str = "examples";
const BUILD: &str = "build";
const FINGERPRINT: &str = ".fingerprint";
const BUILTIN_PROFILES: [&str; 2] = ["debug", "release"];
const AUXILIARY_DIRS: [&str; 4] = ["doc", "package", "cargo-timings", "tmp"];
const BUILD_HASH_LEN: usize = 16;
const DEBUG_BUNDLE_EXTENSION: &str = "dSYM";

/// Artifact counts and logical file sizes for the summary.
#[derive(Default)]
pub struct Report {
    pub(crate) count: usize,
    pub(crate) bytes: u64,
    pub(crate) busy: usize,
}

/// Artifact candidates grouped by the Cargo profiles whose locks protect them.
#[derive(Default)]
pub(super) struct Plan {
    groups: Vec<ProfilePlan>,
    busy: usize,
}

/// Matching profiles in the build and target directories and their candidates.
struct ProfilePlan {
    profiles: Vec<PathBuf>,
    artifacts: Vec<Artifact>,
}

/// One file or complete bundle and its optional scan estimate.
struct Artifact {
    path: PathBuf,
    bundle: bool,
    estimate: Estimate,
}

impl Plan {
    /// Scans profiles under their locks and sizes potential removals for the progress bar.
    pub(super) fn scan(
        dirs: &OutputDirs,
        options: &Options,
        now: SystemTime,
        estimate_sizes: bool,
    ) -> io::Result<Self> {
        let mut plan = Self::default();
        for profiles in profiles(dirs, options)?.into_values() {
            let Some(_locks) = lock_profiles(&profiles)? else {
                plan.busy += 1;
                continue;
            };
            let mut artifacts = Vec::new();
            for profile in &profiles {
                scan_files(profile, &mut artifacts)?;
                let deps = profile.join(DEPS);
                scan_files(&deps, &mut artifacts)?;
                scan_files(&profile.join(EXAMPLES), &mut artifacts)?;
                if is_dir(&deps)? {
                    scan_units(&deps.join("artifact"), false, &mut artifacts)?;
                }
                scan_units(&profile.join(BUILD), true, &mut artifacts)?;
            }
            if artifacts.is_empty() {
                continue;
            }
            if estimate_sizes {
                for artifact in &mut artifacts {
                    if let Some(stats) = artifact.stats().ok().flatten() {
                        artifact.estimate = stats.estimate(now, options);
                    }
                }
            }
            plan.groups.push(ProfilePlan {
                profiles,
                artifacts,
            });
        }
        Ok(plan)
    }

    /// Counts every discovered candidate, including those that may be kept.
    pub(super) fn len(&self) -> usize {
        self.groups.iter().map(|group| group.artifacts.len()).sum()
    }

    /// Streams artifact estimates into the combined progress totals.
    pub(super) fn estimates(&self) -> impl Iterator<Item = Estimate> + '_ {
        self.groups
            .iter()
            .flat_map(|group| group.artifacts.iter().map(|item| item.estimate))
    }

    /// Reacquires profile locks and accounts for every candidate in the progress bar.
    pub(super) fn prune(
        self,
        options: &Options,
        now: SystemTime,
        progress: &mut Progress,
    ) -> io::Result<Report> {
        let mut report = Report {
            busy: self.busy,
            ..Report::default()
        };
        for group in self.groups {
            let locks = lock_profiles(&group.profiles)?;
            if locks.is_none() {
                report.busy += 1;
            }
            for artifact in group.artifacts {
                let outcome = if locks.is_some() {
                    artifact.prune(options, now, progress)?
                } else {
                    Outcome::default()
                };
                if let Some(bytes) = outcome.bytes {
                    report.count += 1;
                    report.bytes = report.bytes.saturating_add(bytes);
                }
                progress.record(artifact.estimate, outcome.work, outcome.bytes);
            }
        }
        Ok(report)
    }
}

/// Finds matching profiles across Cargo's output roots so they share a lock scope.
fn profiles(dirs: &OutputDirs, options: &Options) -> io::Result<BTreeMap<PathBuf, Vec<PathBuf>>> {
    let mut roots = Vec::new();
    for path in [&dirs.build, &dirs.target] {
        if let Some(root) = optional(at(path, fs::canonicalize(path)))? {
            roots.push(root);
        }
    }
    roots.sort_unstable();
    roots.dedup();

    let mut profiles = BTreeMap::new();
    for root in &roots {
        for dir in directories(root)? {
            if roots.contains(&dir)
                || dir.file_name().is_some_and(hidden)
                || dir
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| AUXILIARY_DIRS.contains(&name))
            {
                continue;
            }
            let target = options.target.as_deref();
            if target.is_none_or(|target| target == HOST) {
                add_profile(root, &dir, options, &mut profiles)?;
            }
            if target.is_none_or(|target| target != HOST && dir.file_name() == Some(target)) {
                for profile in directories(&dir)? {
                    if !roots.contains(&profile) {
                        add_profile(root, &profile, options, &mut profiles)?;
                    }
                }
            }
        }
    }

    Ok(profiles)
}

/// Groups recognized Cargo profiles by their relative target and profile path.
fn add_profile(
    root: &Path,
    path: &Path,
    options: &Options,
    profiles: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
) -> io::Result<()> {
    let Some(name) = path.file_name().filter(|name| !hidden(name)) else {
        return Ok(());
    };
    if options
        .profile
        .as_deref()
        .is_some_and(|profile| profile != name)
    {
        return Ok(());
    }
    let mut recognized = name
        .to_str()
        .is_some_and(|name| BUILTIN_PROFILES.contains(&name));
    for lock in LOCK_FILES {
        recognized |= metadata(&path.join(lock))?.is_some();
    }
    if !recognized {
        for marker in [DEPS, EXAMPLES, BUILD, FINGERPRINT, INCREMENTAL] {
            recognized |= is_dir(&path.join(marker))?;
        }
    }
    if recognized && let Ok(relative) = path.strip_prefix(root) {
        profiles
            .entry(relative.to_path_buf())
            .or_default()
            .push(path.to_path_buf());
    }
    Ok(())
}

/// Holds Cargo's existing profile locks without creating files during a dry run.
pub(super) fn lock_profiles(profiles: &[PathBuf]) -> io::Result<Option<Vec<File>>> {
    let mut locks = Vec::new();
    for profile in profiles {
        if !still_present(profile)? {
            continue;
        }
        for name in LOCK_FILES {
            match CacheLock::try_acquire(&profile.join(name))? {
                CacheLock::Held(file) => locks.push(file),
                CacheLock::Missing => {}
                CacheLock::Busy | CacheLock::Unknown => return Ok(None),
            }
        }
    }
    Ok(Some(locks))
}

/// Discovers regular files and debug-symbol bundles under a Cargo output directory.
fn scan_files(dir: &Path, artifacts: &mut Vec<Artifact>) -> io::Result<()> {
    if !is_dir(dir)? {
        return Ok(());
    }
    let Some(entries) = optional(at(dir, fs::read_dir(dir)))? else {
        return Ok(());
    };
    for entry in entries {
        let entry = at(dir, entry)?;
        if hidden(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        let Some(kind) = optional(at(&path, entry.file_type()))? else {
            continue;
        };
        if kind.is_file() {
            artifacts.push(Artifact::new(path, false));
        } else if kind.is_dir()
            && path
                .extension()
                .is_some_and(|ext| ext == DEBUG_BUNDLE_EXTENSION)
        {
            artifacts.push(Artifact::new(path, true));
        }
    }
    Ok(())
}

/// Discovers legacy package-hash directories and newer package/hash build units.
fn scan_units(dir: &Path, nested: bool, artifacts: &mut Vec<Artifact>) -> io::Result<()> {
    if !is_dir(dir)? {
        return Ok(());
    }
    for package in directories(dir)? {
        let Some(name) = package
            .file_name()
            .filter(|name| !hidden(name))
            .and_then(OsStr::to_str)
        else {
            continue;
        };
        let mut has_units = false;
        if nested {
            for unit in directories(&package)? {
                if unit
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(is_build_hash)
                {
                    has_units = true;
                    artifacts.push(Artifact::new(unit, true));
                }
            }
        }
        if !has_units
            && name
                .rsplit_once('-')
                .is_some_and(|(name, hash)| !name.is_empty() && is_build_hash(hash))
        {
            artifacts.push(Artifact::new(package, true));
        }
    }
    Ok(())
}

impl Artifact {
    /// Records a discovered path for inspection under its profile locks.
    fn new(path: PathBuf, bundle: bool) -> Self {
        Self {
            path,
            bundle,
            estimate: Estimate::default(),
        }
    }

    /// Gets the artifact's size and newest modification time without following its symlinks.
    fn stats(&self) -> io::Result<Option<TreeStats>> {
        if self.bundle {
            return TreeStats::read(&self.path);
        }
        let Some(info) = metadata(&self.path)?.filter(Metadata::is_file) else {
            return Ok(None);
        };
        Ok(Some(TreeStats {
            bytes: info.len(),
            entries: 0,
            modified: at(&self.path, info.modified())?,
        }))
    }

    /// Rechecks the artifact and records the work and any eligible removal.
    fn prune(
        &self,
        options: &Options,
        now: SystemTime,
        progress: &Progress,
    ) -> io::Result<Outcome> {
        if let Some(parent) = self.path.parent()
            && !still_present(parent)?
        {
            return Ok(Outcome::default());
        }
        let Some(stats) = self.stats()? else {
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
            let removed = if self.bundle {
                fs::remove_dir_all(&self.path)
            } else {
                fs::remove_file(&self.path)
            };
            progress.checking();
            if optional(at(&self.path, removed))?.is_none() {
                return Ok(Outcome {
                    work: stats.work(false),
                    bytes: None,
                });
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

/// Checks that a discovered directory has not disappeared or become a symlink.
fn still_present(path: &Path) -> io::Result<bool> {
    Ok(optional(at(path, fs::canonicalize(path)))?.is_some_and(|current| current == path))
}

/// Identifies a Cargo metadata hash in a build output path.
fn is_build_hash(name: &str) -> bool {
    name.len() == BUILD_HASH_LEN && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Identifies hidden entries without requiring a UTF-8 file name.
fn hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

/// Checks for a real directory before reading its contents.
fn is_dir(path: &Path) -> io::Result<bool> {
    Ok(metadata(path)?.as_ref().is_some_and(Metadata::is_dir))
}
