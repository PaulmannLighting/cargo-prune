//! Render the real progress bar into a recording terminal while pruning fixture caches.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use std::{env, io, mem, process};

use clap::Parser;
use indicatif::{ProgressBar, ProgressDrawTarget, TermLike};

use crate::cache::{self, Report};
use crate::cargo::OutputDirs;
use crate::cli::Options;

const TERMINAL_WIDTH: u16 = 80;
const CRATE_CACHE: &str = "debug/incremental/example-0000000000000";
const OLDEST: &str = "s-0000000001-0000000-working";
const LOCKED: &str = "s-0000000002-0000000-working";
const NEWEST: &str = "s-0000000003-0000000-working";
const LOCK_FILE: &str = "s-0000000002-0000000.lock";
const ARTIFACT: &str = "debug/deps/libexample.rlib";
const LOCKED_ARTIFACT: &str = "release/example";
const PROFILE_LOCK: &str = "release/.cargo-lock";
const SMALL_FILE_BYTES: u64 = 5;
const LOCKED_FILE_BYTES: u64 = 16 * 1024 * 1024;
const PRUNE_ARGS: [&str; 2] = ["--target=host", "--older-than=0"];

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

/// One rendered line and the ETA tracker's state when it was drawn.
#[derive(Debug)]
struct Frame {
    text: String,
    completed_work: u64,
    remaining_work: u64,
    eta: Duration,
}

/// The render history and a lock to acquire at the processing transition.
#[derive(Debug)]
struct Recording {
    frames: Vec<Frame>,
    lock: Option<File>,
    locked: bool,
}

/// Records text from indicatif and synchronizes the lock with its first processing frame.
#[derive(Debug)]
struct RecordingTerminal {
    recording: Arc<Mutex<Recording>>,
    work: ProgressBar,
}

impl TermLike for RecordingTerminal {
    fn width(&self) -> u16 {
        TERMINAL_WIDTH
    }

    fn move_cursor_up(&self, _: usize) -> io::Result<()> {
        Ok(())
    }

    fn move_cursor_down(&self, _: usize) -> io::Result<()> {
        Ok(())
    }

    fn move_cursor_right(&self, _: usize) -> io::Result<()> {
        Ok(())
    }

    fn move_cursor_left(&self, _: usize) -> io::Result<()> {
        Ok(())
    }

    fn write_line(&self, text: &str) -> io::Result<()> {
        self.write_str(text)
    }

    fn write_str(&self, text: &str) -> io::Result<()> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        let mut recording = self
            .recording
            .lock()
            .map_err(|_| io::Error::other("recording mutex poisoned"))?;
        if !recording.locked
            && text.contains(" | ETA ")
            && let Some(lock) = &recording.lock
        {
            // The initial processing frame is drawn after sizing and before the first removal.
            lock.try_lock_shared().map_err(io::Error::other)?;
            recording.locked = true;
        }

        let completed_work = self.work.position();
        let remaining_work = self
            .work
            .length()
            .unwrap_or_default()
            .saturating_sub(completed_work);
        recording.frames.push(Frame {
            text: text.to_owned(),
            completed_work,
            remaining_work,
            eta: self.work.eta(),
        });
        drop(recording);
        Ok(())
    }

    fn clear_line(&self) -> io::Result<()> {
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

/// Isolated incremental cache used by one progress test.
struct Fixture(PathBuf);

impl Fixture {
    /// Creates the fixture root.
    fn new() -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!("cargo-prune-progress-{}-{id}", process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    /// Creates a recognized session with a cache file of the requested size.
    fn session(&self, name: &str, bytes: u64) -> PathBuf {
        let session = self.0.join(CRATE_CACHE).join(name);
        fs::create_dir_all(&session).unwrap();
        File::create(session.join("dep-graph.bin"))
            .unwrap()
            .set_len(bytes)
            .unwrap();
        session
    }

    /// Creates a build artifact with the requested size.
    fn artifact(&self, path: &str, bytes: u64) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        File::create(&path).unwrap().set_len(bytes).unwrap();
        path
    }

    /// Records progress while pruning sessions with a lock acquired after sizing.
    fn prune_sessions(&self) -> (Report, Vec<Frame>) {
        self.prune(&PRUNE_ARGS, Some(&Path::new(CRATE_CACHE).join(LOCK_FILE)))
    }

    /// Records progress and acquires the optional lock after sizing.
    fn prune(&self, args: &[&str], lock: Option<&Path>) -> (Report, Vec<Frame>) {
        let options = Options::try_parse_from(args).unwrap();
        let dirs = OutputDirs {
            build: self.0.clone(),
            target: self.0.clone(),
        };
        self.record(&options, lock, |progress| {
            let report = cache::prune(&dirs, &options, SystemTime::now(), progress).unwrap();
            progress.finish();
            report
        })
    }

    /// Runs a prune operation with the recording terminal attached.
    fn record<T, F>(&self, options: &Options, lock: Option<&Path>, prune: F) -> (T, Vec<Frame>)
    where
        F: FnOnce(&mut super::Progress) -> T,
    {
        let mut progress = super::Progress::new(options).unwrap();
        let lock = lock.map(|path| {
            File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(self.0.join(path))
                .unwrap()
        });
        let recording = Arc::new(Mutex::new(Recording {
            frames: Vec::new(),
            lock,
            locked: false,
        }));
        progress
            .display
            .set_draw_target(ProgressDrawTarget::term_like(Box::new(RecordingTerminal {
                recording: Arc::clone(&recording),
                work: progress.work.clone(),
            })));
        let report = prune(&mut progress);
        let mut recording = recording.lock().unwrap();
        assert_eq!(
            recording.locked,
            recording.lock.is_some(),
            "the initial processing frame must acquire the lock"
        );
        (report, mem::take(&mut recording.frames))
    }
}

#[test]
fn tracks_failed_install_bytes_in_preview_and_removal() {
    let fixture = Fixture::new();
    let install = fixture.0.join("cargo-installA1b2C3");
    fixture.artifact("cargo-installA1b2C3/release/.cargo-lock", 0);
    fixture.artifact("cargo-installA1b2C3/release/example", SMALL_FILE_BYTES);
    let scan_options = Options::try_parse_from(["--failed-install-dir", "--older-than=0"]).unwrap();
    let ((), scan) = fixture.record(&scan_options, None, |progress| {
        cache::install::scan(&fixture.0, &scan_options, SystemTime::now(), progress).unwrap();
    });
    assert!(
        scan[0]
            .text
            .contains("Scanning for temporary Cargo install directories")
    );
    frame(&scan, "0/1 directories", "0 found (0 B)");
    frame(&scan, "1/1 directories | ETA 0s", "1 found (5 B)");
    assert!(install.is_dir());
    let args = [
        "--failed-install-dir",
        install.to_str().unwrap(),
        "--older-than=0",
    ];
    let preview_args = [&args[..], &["--dry-run"]].concat();
    let record = |args: &[&str]| {
        let options = Options::try_parse_from(args).unwrap();
        let ((), frames) = fixture.record(&options, None, |progress| {
            cache::install::prune(&install, &fixture.0, &options, SystemTime::now(), progress)
                .unwrap();
        });
        frames
    };

    let preview = record(&preview_args);
    assert!(
        preview[0]
            .text
            .contains("Scanning temporary Cargo install directory")
    );
    frame(&preview, "0/1 directory", "0 eligible (0 B)");
    frame(&preview, "1/1 directory | ETA 0s", "1 eligible (5 B)");
    assert!(install.is_dir());

    let removed = record(&args);
    frame(&removed, "0/1 directory", "0 removed (0 B/5 B)");
    frame(&removed, "1/1 directory | ETA 0s", "1 removed (5 B/5 B)");
    assert!(!install.exists());
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Finds a frame with both the expected session count and byte totals.
fn frame<'a>(frames: &'a [Frame], count: &str, totals: &str) -> &'a Frame {
    frames
        .iter()
        .find(|frame| frame.text.contains(count) && frame.text.contains(totals))
        .unwrap_or_else(|| panic!("missing {count:?} with {totals:?} in {frames:#?}"))
}

#[test]
fn drops_skipped_bytes_and_work_while_other_sessions_remain() {
    let fixture = Fixture::new();
    let newest = fixture.session(NEWEST, SMALL_FILE_BYTES);
    let locked = fixture.session(LOCKED, LOCKED_FILE_BYTES);
    let oldest = fixture.session(OLDEST, SMALL_FILE_BYTES);
    let (report, frames) = fixture.prune_sessions();

    assert!(frames[0].text.contains("Scanning incremental caches"));
    assert!(!frames[0].text.contains("ETA"));
    let start = frame(&frames, "0/3 sessions | ETA --", "0 removed (0 B/16.0 MiB)");
    let before_skip = frame(&frames, "1/3 sessions", "1 removed (5 B/16.0 MiB)");
    let after_skip = frame(&frames, "2/3 sessions", "1 removed (5 B/10 B)");
    let finish = frame(&frames, "3/3 sessions | ETA 0s", "2 removed (10 B/10 B)");

    assert_eq!(
        start.remaining_work,
        before_skip.completed_work + before_skip.remaining_work
    );
    assert_eq!(before_skip.completed_work, after_skip.completed_work);
    assert!(
        after_skip.remaining_work > 0 && after_skip.remaining_work < before_skip.remaining_work
    );
    assert_eq!(
        after_skip.completed_work + after_skip.remaining_work,
        finish.completed_work
    );
    assert_eq!(finish.remaining_work, 0);
    assert_eq!(report.bytes, 2 * SMALL_FILE_BYTES);
    assert_eq!(report.busy, 1);
    assert!(locked.exists() && !newest.exists() && !oldest.exists());
}

#[test]
fn eta_reaches_zero_when_the_last_session_is_skipped() {
    let fixture = Fixture::new();
    fixture.session(NEWEST, SMALL_FILE_BYTES);
    let locked = fixture.session(LOCKED, LOCKED_FILE_BYTES);
    let (report, frames) = fixture.prune_sessions();

    let before_skip = frame(&frames, "1/2 sessions", "1 removed (5 B/16.0 MiB)");
    let after_skip = frame(&frames, "2/2 sessions | ETA 0s", "1 removed (5 B/5 B)");
    // Assert that the estimate reaches zero without depending on a particular processing rate.
    assert!(before_skip.eta > Duration::ZERO);
    assert_eq!(after_skip.eta, Duration::ZERO);
    assert_eq!(before_skip.completed_work, after_skip.completed_work);
    assert_eq!(after_skip.remaining_work, 0);
    assert_eq!(report.sessions, 1);
    assert_eq!(report.busy, 1);
    assert!(locked.exists());
}

#[test]
fn tracks_artifacts_and_sessions_and_reconciles_a_newly_locked_profile() {
    let fixture = Fixture::new();
    let session = fixture.session(NEWEST, SMALL_FILE_BYTES);
    let artifact = fixture.artifact(ARTIFACT, SMALL_FILE_BYTES);
    let locked = fixture.artifact(LOCKED_ARTIFACT, LOCKED_FILE_BYTES);
    let (report, frames) = fixture.prune(
        &["--artifacts", "--target=host", "--older-than=0"],
        Some(Path::new(PROFILE_LOCK)),
    );

    assert!(
        frames[0]
            .text
            .contains("Scanning incremental caches and build artifacts")
    );
    let start = frame(&frames, "0/3 items | ETA --", "0 removed (0 B/16.0 MiB)");
    let before_skip = frame(&frames, "2/3 items", "2 removed (10 B/16.0 MiB)");
    let finish = frame(&frames, "3/3 items | ETA 0s", "2 removed (10 B/10 B)");
    assert_eq!(
        start.remaining_work,
        before_skip.completed_work + before_skip.remaining_work
    );
    assert!(before_skip.remaining_work > 0);
    assert_eq!(finish.completed_work, before_skip.completed_work);
    assert_eq!(finish.remaining_work, 0);
    assert_eq!(report.sessions, 1);
    assert_eq!(report.artifacts.count, 1);
    assert_eq!(report.artifacts.busy, 1);
    assert!(locked.exists() && !session.exists() && !artifact.exists());
}

#[test]
fn tracks_eligible_artifacts_in_a_dry_run_without_sessions() {
    let fixture = Fixture::new();
    let artifact = fixture.artifact(ARTIFACT, SMALL_FILE_BYTES);
    let (report, frames) = fixture.prune(&["--artifacts", "--older-than=0", "--dry-run"], None);

    let start = frame(&frames, "0/1 items | ETA --", "0 eligible (0 B)");
    let finish = frame(&frames, "1/1 items | ETA 0s", "1 eligible (5 B)");
    assert_eq!(start.remaining_work, 1);
    assert_eq!(finish.completed_work, 1);
    assert_eq!(finish.remaining_work, 0);
    assert_eq!(report.artifacts.count, 1);
    assert!(artifact.exists());
}
