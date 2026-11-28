//! Age-based cleanup of Cargo's profile-scoped build outputs.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bytesize::ByteSize;

use super::{CacheLock, HOST, INCREMENTAL, TreeStats, at, directories, is_old, metadata, optional};
use crate::cargo::OutputDirs;
use crate::cli::Options;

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

/// Applies one age threshold to the artifacts in the selected profiles.
struct Prune<'a> {
    options: &'a Options,
    now: SystemTime,
    action: &'a str,
    report: Report,
}

/// Scans build and target output together so their matching profiles share a lock scope.
pub fn prune(
    dirs: &OutputDirs,
    options: &Options,
    now: SystemTime,
    action: &str,
) -> io::Result<Report> {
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

    let mut prune = Prune {
        options,
        now,
        action,
        report: Report::default(),
    };
    for profiles in profiles.into_values() {
        let Some(_locks) = lock_profiles(&profiles)? else {
            prune.report.busy += 1;
            continue;
        };
        for profile in profiles {
            prune.files(&profile)?;
            let deps = profile.join(DEPS);
            prune.files(&deps)?;
            prune.files(&profile.join(EXAMPLES))?;
            if is_dir(&deps)? {
                prune.units(&deps.join("artifact"), false)?;
            }
            prune.units(&profile.join(BUILD), true)?;
        }
    }
    Ok(prune.report)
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
fn lock_profiles(profiles: &[PathBuf]) -> io::Result<Option<Vec<File>>> {
    let mut locks = Vec::new();
    for profile in profiles {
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

impl Prune<'_> {
    /// Removes eligible files and whole debug-symbol bundles from an output directory.
    fn files(&mut self, dir: &Path) -> io::Result<()> {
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
            let Some(info) = optional(at(&path, entry.metadata()))? else {
                continue;
            };
            if info.is_file() {
                let modified = at(&path, info.modified())?;
                self.remove(&path, modified, info.len(), false)?;
            } else if info.is_dir()
                && path
                    .extension()
                    .is_some_and(|ext| ext == DEBUG_BUNDLE_EXTENSION)
            {
                self.bundle(&path)?;
            }
        }
        Ok(())
    }

    /// Handles legacy package-hash directories and the newer package/hash build layout.
    fn units(&mut self, dir: &Path, nested: bool) -> io::Result<()> {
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
                        self.bundle(&unit)?;
                    }
                }
            }
            if !has_units
                && name
                    .rsplit_once('-')
                    .is_some_and(|(name, hash)| !name.is_empty() && is_build_hash(hash))
            {
                self.bundle(&package)?;
            }
        }
        Ok(())
    }

    /// Uses the newest timestamp of a whole bundle to avoid deleting it in pieces.
    fn bundle(&mut self, path: &Path) -> io::Result<()> {
        if let Some(stats) = TreeStats::read(path)? {
            self.remove(path, stats.modified, stats.bytes, true)?;
        }
        Ok(())
    }

    /// Uses the same eligibility check for previews and removals.
    fn remove(
        &mut self,
        path: &Path,
        modified: SystemTime,
        bytes: u64,
        dir: bool,
    ) -> io::Result<()> {
        if !is_old(modified, self.now, self.options) {
            return Ok(());
        }
        if !self.options.dry_run {
            let removed = if dir {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            if optional(at(path, removed))?.is_none() {
                return Ok(());
            }
        }
        if self.options.dry_run || self.options.verbose {
            let size = ByteSize::b(bytes);
            println!("{} {} ({size})", self.action, path.display());
        }
        self.report.count += 1;
        self.report.bytes = self.report.bytes.saturating_add(bytes);
        Ok(())
    }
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
