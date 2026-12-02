//! Exercise the command against fixture caches and a real Cargo build.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(unix)]
use std::time::SystemTime;
use std::time::{Duration, UNIX_EPOCH};
use std::{env, iter};

// These dependencies are used by the binary exercised by this test target.
use bytesize as _;
use clap as _;
use humantime as _;
use indicatif as _;
use serde_json as _;

const CRATE_CACHE: &str = "example-0000000000000";
const OLD: &str = "s-0000000001-0000000-0000000000000000000000000";
const NEW: &str = "s-0000000002-0000000-0000000000000000000000000";
const WORKING: &str = "s-0000000003-0000000-working";
const WORKING_LOCK: &str = "s-0000000003-0000000.lock";
const OLD_ARTIFACT_TIME: Duration = Duration::from_secs(864_000_000);
#[cfg(unix)]
const SESSION_AGE: Duration = Duration::from_secs(6_000);

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

/// Isolated directory for one test's build output.
struct Fixture(PathBuf);

impl Fixture {
    /// Allocates a private fixture below the system temporary directory.
    fn new() -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("cargo-prune-test-{}-{id}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// Creates one session with a small cache payload.
    fn session(&self, profile: &str, name: &str) -> PathBuf {
        let dir = self
            .0
            .join(profile)
            .join("incremental")
            .join(CRATE_CACHE)
            .join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("dep-graph.bin"), b"cache").unwrap();
        dir
    }

    /// Runs the standalone binary with an explicit build directory.
    fn prune(&self, args: &[&str]) -> String {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-prune"));
        cmd.arg("--build-dir").arg(&self.0).args(args);
        run(&mut cmd)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn dry_run_and_retention_respect_target_and_profile() {
    let fixture = Fixture::new();
    let old = fixture.session("debug", OLD);
    let newest = fixture.session("debug", NEW);
    let working = fixture.session("debug", WORKING);
    let unknown = fixture.session("debug", "s-unknown-name-format");
    let release = fixture.session("release", OLD);
    let cross = fixture.session("wasm32-wasip1/debug", OLD);
    let artifact = fixture.0.join("debug/executable");
    fs::write(&artifact, b"artifact").unwrap();

    let args = [
        "--older-than=0",
        "--keep-last",
        "1",
        "--target",
        "host",
        "--profile",
        "dev",
    ];
    let mut preview = args.to_vec();
    preview.push("--dry-run");
    assert!(
        fixture
            .prune(&preview)
            .contains("Would remove 2 incremental session(s) (10 B of cache files)")
    );
    assert!(old.exists() && working.exists());

    assert!(
        fixture
            .prune(&args)
            .contains("Removed 2 incremental session(s)")
    );
    assert!(!old.exists() && !working.exists());
    assert!(newest.exists() && unknown.exists() && release.exists() && cross.exists());
    assert!(artifact.exists());
    assert!(
        fixture
            .prune(&args)
            .contains("Removed 0 incremental session(s)")
    );
    fixture.prune(&["--older-than", "0", "--target=wasm32-wasip1"]);
    assert!(!cross.exists() && newest.exists());
}

#[test]
fn artifact_pruning_respects_age_preview_and_profile_filters() {
    let fixture = Fixture::new();
    let session = fixture.session("debug", OLD);
    let old_artifacts = [
        fixture.0.join("debug/example"),
        fixture.0.join("debug/deps/libexample.rlib"),
    ];
    let preserved = [
        fixture.0.join("debug/examples/recent"),
        fixture.0.join("debug/.fingerprint/example/lib-example"),
        fixture.0.join("release/example"),
        fixture.0.join("wasm32-wasip1/debug/example.wasm"),
        fixture.0.join("doc/debug/index.html"),
    ];
    for path in old_artifacts.iter().chain(&preserved) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"artifact").unwrap();
    }
    for path in old_artifacts.iter().chain(&preserved[1..]) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + OLD_ARTIFACT_TIME)
            .unwrap();
    }

    fixture.prune(&["--older-than=1d"]);
    assert!(old_artifacts.iter().all(|path| path.is_file()));
    let args = [
        "--artifacts",
        "--older-than=1d",
        "--profile=dev",
        "--target=host",
    ];
    let preview = fixture.prune(&[&args[..], &["--dry-run"]].concat());
    assert!(preview.contains("Would remove 2 build artifact(s) (16 B)"));
    assert!(old_artifacts.iter().all(|path| path.is_file()));
    assert!(fixture.prune(&args).contains("Removed 2 build artifact(s)"));
    assert!(old_artifacts.iter().all(|path| !path.exists()));
    assert!(preserved.iter().all(|path| path.is_file()) && session.is_dir());
    assert!(
        fixture
            .prune(&["--artifacts", "--older-than=1d", "--target=wasm32-wasip1"])
            .contains("Removed 1 build artifact(s)")
    );
    assert!(!preserved[3].exists());
}

#[test]
fn artifact_pruning_skips_locked_profiles() {
    let fixture = Fixture::new();
    let profile = fixture.0.join("debug");
    fs::create_dir(&profile).unwrap();
    let binary = profile.join("example");
    fs::write(&binary, b"artifact").unwrap();
    let args = ["--artifacts", "--older-than=0"];
    for name in [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"] {
        let lock = File::create(profile.join(name)).unwrap();
        lock.try_lock().unwrap();
        assert!(
            fixture
                .prune(&args)
                .contains("Skipped 1 locked Cargo profile(s)")
        );
        assert!(binary.is_file());
    }
    assert!(fixture.prune(&args).contains("Removed 1 build artifact(s)"));
    assert!(!binary.exists() && profile.join(".cargo-lock").is_file());
}

#[test]
fn temporary_output_scan_finds_build_roots_without_pruning() {
    let fixture = Fixture::new();
    let package = fixture.0.join("package-output");
    let staging = fixture.0.join("package-build");
    let scratch = fixture.0.join("scratch/target");
    let failed = fixture.0.join("cargo-installA1b2C3");
    let unrelated = fixture.0.join("unrelated");
    for path in [&package, &staging, &scratch, &failed, &unrelated] {
        fs::create_dir_all(path).unwrap();
    }
    let crate_file = package.join("package/example.crate");
    fs::create_dir(crate_file.parent().unwrap()).unwrap();
    fs::write(&crate_file, b"archive").unwrap();
    fs::write(package.join("CACHEDIR.TAG"), b"cache").unwrap();
    fs::create_dir_all(staging.join("package/tmp-crate")).unwrap();
    fs::write(staging.join("package/tmp-crate/example.crate"), b"copy").unwrap();
    fs::write(staging.join("CACHEDIR.TAG"), b"cache").unwrap();
    fs::write(scratch.join(".rustc_info.json"), b"{}").unwrap();
    let profile = failed.join("aarch64-unknown-linux-gnu/release");
    fs::create_dir_all(&profile).unwrap();
    File::create(profile.join(".cargo-lock")).unwrap();
    fs::write(profile.join("artifact"), b"fixture").unwrap();
    fs::write(unrelated.join("CACHEDIR.TAG"), b"cache").unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-prune"));
    let output = run(command
        .env("TMPDIR", &fixture.0)
        .env("TMP", &fixture.0)
        .env("TEMP", &fixture.0)
        .arg("--scan-temp"));
    assert!(output.contains("Found 4 Cargo output directories"));
    assert!(output.contains("package-output (12 B)"));
    assert!(output.contains("target (2 B)"));
    assert!(output.contains("cargo-installA1b2C3 (7 B)"));
    assert!(output.contains("package-build (9 B)"));
    assert!(output.find("package-output").unwrap() < output.find("scratch").unwrap());
    assert!(!output.contains("unrelated"));
    assert!(crate_file.is_file() && scratch.is_dir() && unrelated.is_dir());
}

#[test]
fn artifact_pruning_reclaims_stale_package_archives_under_cargo_locks() {
    let fixture = Fixture::new();
    let package = fixture.0.join("package");
    let scratch = package.join("tmp-crate");
    fs::create_dir_all(&scratch).unwrap();
    let archive = package.join("example-1.0.0.crate");
    let scratch_archive = scratch.join("example-1.0.0.crate");
    let active = package.join("active-1.0.0.crate");
    let active_scratch = scratch.join("active-1.0.0.crate");
    let uploading = package.join("uploading-1.0.0.crate");
    let legacy = package.join("legacy-1.0.0.crate");
    let legacy_scratch = package.join(".legacy-1.0.0.crate");
    let recent = package.join("recent-1.0.0.crate");
    let unrelated = package.join("notes.txt");
    for path in [
        &archive,
        &scratch_archive,
        &active,
        &active_scratch,
        &uploading,
        &legacy,
        &legacy_scratch,
        &unrelated,
    ] {
        fs::write(path, b"archive").unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + OLD_ARTIFACT_TIME)
            .unwrap();
    }
    fs::write(&recent, b"archive").unwrap();
    let scratch_lock = File::options()
        .read(true)
        .write(true)
        .open(&active_scratch)
        .unwrap();
    let upload_lock = File::options()
        .read(true)
        .write(true)
        .open(&uploading)
        .unwrap();
    let legacy_lock = File::options()
        .read(true)
        .write(true)
        .open(&legacy_scratch)
        .unwrap();
    scratch_lock.try_lock().unwrap();
    upload_lock.try_lock().unwrap();
    legacy_lock.try_lock().unwrap();

    let args = ["--artifacts", "--older-than=1d"];
    let filtered = fixture.prune(&["--artifacts", "--older-than=1d", "--profile=release"]);
    assert!(filtered.contains("Removed 0 build artifact(s)"));
    let preview = fixture.prune(&[&args[..], &["--dry-run"]].concat());
    assert!(preview.contains("Would remove 2 build artifact(s) (14 B)"));
    assert!(preview.contains("Would clear"));
    assert!(archive.is_file() && fs::metadata(&scratch_archive).unwrap().len() > 0);

    assert!(
        fixture
            .prune(&args)
            .contains("Removed 2 build artifact(s) (14 B)")
    );
    assert!(!archive.exists());
    assert_eq!(fs::metadata(&scratch_archive).unwrap().len(), 0);
    assert!(
        [
            &active,
            &active_scratch,
            &uploading,
            &legacy,
            &legacy_scratch,
            &recent,
            &unrelated
        ]
        .iter()
        .all(|path| fs::metadata(path).unwrap().len() == 7)
    );
    assert!(fixture.prune(&args).contains("Removed 0 build artifact(s)"));

    drop((scratch_lock, upload_lock, legacy_lock));
    assert!(
        fixture
            .prune(&args)
            .contains("Removed 4 build artifact(s) (28 B)")
    );
    assert!(!active.exists() && !uploading.exists() && !legacy.exists());
    assert_eq!(fs::metadata(active_scratch).unwrap().len(), 0);
}

#[cfg(unix)]
#[test]
fn artifact_pruning_preserves_recent_bundles_and_symlinks() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let old = fixture.0.join("debug/build/example-1234567890abcdef");
    let recent = fixture.0.join("debug/build/example-abcdef1234567890");
    for bundle in [&old, &recent] {
        fs::create_dir_all(bundle).unwrap();
        fs::write(bundle.join("output"), b"build script output").unwrap();
        File::open(bundle)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
    }
    File::open(old.join("output"))
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();

    let external = Fixture::new();
    let external_file = external.0.join("external");
    fs::write(&external_file, b"outside the build directory").unwrap();
    let linked_deps = fixture.0.join("debug/deps");
    let linked_artifact = fixture.0.join("debug/linked");
    symlink(&external.0, &linked_deps).unwrap();
    symlink(&external_file, &linked_artifact).unwrap();

    assert!(
        fixture
            .prune(&["--artifacts", "--older-than=1d"])
            .contains("Removed 1 build artifact(s)")
    );
    assert!(!old.exists() && recent.join("output").is_file());
    fixture.prune(&["--artifacts", "--older-than=0"]);
    assert!(external_file.is_file() && linked_deps.is_symlink() && linked_artifact.is_symlink());
}

#[test]
fn hides_progress_when_stderr_is_piped() {
    let fixture = Fixture::new();
    fixture.session("debug", OLD);

    let output = Command::new(env!("CARGO_BIN_EXE_cargo-prune"))
        .arg("--build-dir")
        .arg(&fixture.0)
        .arg("--older-than=0")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("Removed 1 incremental session(s) (5 B of cache files)")
    );
}

#[test]
fn displays_cache_sizes_in_binary_units() {
    const SIZES: [(u64, &str); 2] = [(1_536, "1.5 KiB"), (2_621_440, "2.5 MiB")];

    let fixture = Fixture::new();
    for (bytes, size) in SIZES {
        let session = fs::canonicalize(fixture.session("debug", OLD)).unwrap();
        File::options()
            .write(true)
            .open(session.join("dep-graph.bin"))
            .unwrap()
            .set_len(bytes)
            .unwrap();

        let preview = fixture.prune(&["--older-than=0", "--dry-run"]);
        assert!(preview.contains(&format!("Would remove {} ({size})", session.display())));
        assert!(preview.contains(&format!(
            "Would remove 1 incremental session(s) ({size} of cache files)"
        )));

        let removed = fixture.prune(&["--older-than=0", "--verbose"]);
        assert!(removed.contains(&format!("Removed {} ({size})", session.display())));
        assert!(removed.contains(&format!(
            "Removed 1 incremental session(s) ({size} of cache files)"
        )));
    }
}

#[cfg(unix)]
#[test]
fn checks_file_age_and_preserves_symlinked_paths() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let old = fixture.session("debug", OLD);
    let recent = fixture.session("debug", NEW);
    File::open(old.join("dep-graph.bin"))
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    for dir in [&old, &recent] {
        File::open(dir).unwrap().set_modified(UNIX_EPOCH).unwrap();
    }

    let outside = Fixture::new();
    let outside_session = outside.session("debug", OLD);
    symlink(outside.0.join("debug"), fixture.0.join("linked-profile")).unwrap();
    let linked = fixture.session("debug", WORKING);
    symlink(&outside_session, linked.join("external")).unwrap();

    assert!(
        fixture
            .prune(&[])
            .contains("Removed 1 incremental session(s)")
    );
    assert!(!old.exists() && recent.exists());
    fixture.prune(&["--older-than=0"]);
    assert!(outside_session.join("dep-graph.bin").exists() && linked.exists());
}

#[cfg(unix)]
#[test]
fn prunes_sessions_at_sub_day_thresholds() {
    let fixture = Fixture::new();
    let old = fixture.session("debug", OLD);
    let recent = fixture.session("debug", NEW);
    let modified = SystemTime::now() - SESSION_AGE;
    for path in [&old, &old.join("dep-graph.bin")] {
        File::open(path).unwrap().set_modified(modified).unwrap();
    }

    for (age, eligible) in [
        ("2h", 0),
        ("1d", 0),
        ("1", 0),
        ("1.5h", 1),
        ("90m", 1),
        ("5400s", 1),
        ("1h45m", 0),
    ] {
        assert!(
            fixture
                .prune(&["--older-than", age, "--dry-run"])
                .contains(&format!("Would remove {eligible} incremental session(s)")),
            "{age}"
        );
    }
    assert!(
        fixture
            .prune(&["--older-than", "1h 30m"])
            .contains("Removed 1 incremental session(s)")
    );
    assert!(!old.exists() && recent.exists());
}

#[test]
fn skips_locked_sessions_until_they_are_released() {
    let fixture = Fixture::new();
    let working = fixture.session("debug", WORKING);
    let lock_path = working.with_file_name(WORKING_LOCK);
    let lock = File::create(&lock_path).unwrap();
    lock.try_lock_shared().unwrap();

    let args = ["--older-than=0"];
    assert!(fixture.prune(&args).contains("Skipped 1 locked session(s)"));
    assert!(working.exists() && lock_path.exists());
    drop(lock);

    #[cfg(unix)]
    {
        use rustix::fs::{FlockOperation, fcntl_lock};

        let lock = File::options()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        fcntl_lock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(fixture.prune(&args).contains("Skipped 1 locked session(s)"));
        assert!(working.exists() && lock_path.exists());
    }

    assert!(
        fixture
            .prune(&args)
            .contains("Removed 1 incremental session(s)")
    );
    assert!(!working.exists() && !lock_path.exists());
}

#[test]
fn cargo_subcommand_resolves_a_real_build_directory() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("src")).unwrap();
    fs::write(
        fixture.0.join("Cargo.toml"),
        "[package]\nname = 'example'\nversion = '0.1.0'\nedition = '2024'\n",
    )
    .unwrap();
    fs::write(
        fixture.0.join("src/main.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\")); fn main() {}\n",
    )
    .unwrap();
    fs::write(
        fixture.0.join("build.rs"),
        r#"fn main() {
            println!("cargo:rerun-if-changed=build.rs");
            let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
            std::fs::write(out.join("generated.rs"), "").unwrap();
        }"#,
    )
    .unwrap();
    let bin_dir = Path::new(env!("CARGO_BIN_EXE_cargo-prune"))
        .parent()
        .unwrap();
    let process_path = env::var_os("PATH").unwrap_or_default();
    let path =
        env::join_paths(iter::once(bin_dir.to_path_buf()).chain(env::split_paths(&process_path)))
            .unwrap();
    let cargo = || {
        let mut cmd = Command::new(env!("CARGO"));
        cmd.current_dir(&fixture.0)
            .env("PATH", &path)
            .env("CARGO_TARGET_DIR", fixture.0.join("final artifacts"))
            .env(
                "CARGO_BUILD_BUILD_DIR",
                fixture.0.join("intermediate cache"),
            )
            .env("CARGO_INCREMENTAL", "1");
        cmd
    };

    assert!(run(cargo().args(["help", "prune"])).contains("Usage: cargo prune [OPTIONS]"));
    run(cargo().args(["build", "--offline"]));
    let prune_args = [
        "prune",
        "--older-than",
        "0s",
        "--manifest-path",
        "Cargo.toml",
    ];
    assert!(
        run(cargo().args(prune_args).arg("--dry-run"))
            .contains("Would remove 2 incremental session(s)")
    );
    assert!(run(cargo().args(prune_args)).contains("Removed 2 incremental session(s)"));
    assert!(run(cargo().args(prune_args)).contains("Removed 0 incremental session(s)"));
    let executable = fixture
        .0
        .join("final artifacts/debug")
        .join(format!("example{}", env::consts::EXE_SUFFIX));
    assert!(executable.is_file());

    // A change to the source forces rustc to recreate a pruned cache.
    fs::write(
        fixture.0.join("src/main.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\")); fn main() { println!(\"rebuilt\"); }\n",
    )
    .unwrap();
    run(cargo().args(["build", "--offline"]));
    assert!(
        run(cargo().args(prune_args).arg("--dry-run"))
            .contains("Would remove 1 incremental session(s)")
    );

    let preview = run(cargo().args(prune_args).args(["--artifacts", "--dry-run"]));
    assert!(preview.contains(&format!("Would remove {} (", executable.display())));
    assert!(preview.contains("intermediate cache"));
    assert!(executable.is_file());
    run(cargo().args(prune_args).arg("--artifacts"));
    assert!(!executable.exists());
    run(cargo().args(["build", "--offline"]));
    assert!(executable.is_file());
}

#[test]
fn invalid_options_fail_before_pruning() {
    let fixture = Fixture::new();
    let session = fixture.session("debug", OLD);
    for invalid in [
        "--older-than=18446744073709551615",
        "--older-than=18446744073709551615h",
        "--older-than=1fortnight",
        "--older-than=1.5",
        "--target=../debug",
        "--profile=",
        "--build-dir=",
        "--dry-run=false",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-prune"))
            .arg("--target-dir")
            .arg(&fixture.0)
            .args(["--older-than=0", invalid])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{invalid}");
        assert!(session.is_dir(), "{invalid}");
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-prune"));
    cmd.arg("--target-dir")
        .arg(&fixture.0)
        .args(["--older-than=0", "-n"]);
    assert!(run(&mut cmd).contains("Would remove 1 incremental session(s)"));
}

#[test]
fn compound_duration_overflow_is_a_cli_error() {
    let fixture = Fixture::new();
    let session = fixture.session("debug", OLD);
    let max_seconds = Duration::MAX.as_secs();
    let max_nanoseconds = Duration::MAX.subsec_nanos();
    let max_age = format!("{max_seconds}s {max_nanoseconds}ns");
    assert!(
        fixture
            .prune(&["--older-than", &max_age, "--dry-run"])
            .contains("Would remove 0 incremental session(s)")
    );

    let overflow = format!("{max_age} 1ns");
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-prune"))
        .arg("--build-dir")
        .arg(&fixture.0)
        .args(["--older-than", &overflow])
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("number is too large"), "{stderr}");
    assert!(session.is_dir());
}

/// Runs a command and returns stdout, including stderr in any failure.
fn run(cmd: &mut Command) -> String {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
