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

    /// Runs failed-install mode with the fixture as the system temporary directory.
    fn install_command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-prune"));
        cmd.current_dir(&self.0)
            .env("TMPDIR", &self.0)
            .env("TMP", &self.0)
            .env("TEMP", &self.0)
            .arg("--failed-install-dir");
        cmd
    }

    /// Requests cleanup of a single failed install.
    fn prune_install(&self, path: &Path) -> Command {
        let mut cmd = self.install_command();
        cmd.arg(path);
        cmd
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
fn failed_install_scan_lists_candidates_and_preserves_every_directory() {
    let fixture = Fixture::new();
    let leftover = fixture.0.join("cargo-installA1b2C3/release");
    let active = fixture.0.join("cargo-installD4e5F6/release");
    let no_lock = fixture.0.join("cargo-installG7h8I9/release");
    let unrelated = fixture.0.join("unrelated/release");
    let paths = [&leftover, &active, &no_lock, &unrelated];
    for profile in paths {
        fs::create_dir_all(profile).unwrap();
        fs::write(profile.join("artifact"), b"artifact").unwrap();
    }
    File::create(leftover.join(".cargo-lock")).unwrap();
    File::create(unrelated.join(".cargo-lock")).unwrap();
    let lock = File::create(active.join(".cargo-lock")).unwrap();
    lock.try_lock().unwrap();

    let aged = run(&mut fixture.install_command());
    assert!(aged.contains("Found 0 candidate Cargo install"));
    let output = run(fixture.install_command().arg("--older-than=0"));
    assert!(output.contains("Found 1 candidate Cargo install directory(s) (8 B)"));
    assert!(output.contains("Skipped 1 locked Cargo install directory(s)"));
    assert!(output.contains("cargo-installA1b2C3"));
    assert!(!output.contains("cargo-installD4e5F6"));
    assert!(!output.contains("cargo-installG7h8I9"));
    assert!(!output.contains("unrelated"));
    assert!(
        paths
            .iter()
            .all(|profile| profile.join("artifact").is_file())
    );
}

#[test]
fn failed_install_cleanup_previews_and_removes_only_the_reported_directory() {
    let fixture = Fixture::new();
    let install = fixture.0.join("cargo-installA1b2C3");
    let profile = install.join("aarch64-unknown-linux-gnu/release");
    fs::create_dir_all(&profile).unwrap();
    let lock_path = profile.join(".cargo-lock");
    File::create(&lock_path).unwrap();
    let artifact = profile.join("artifact");
    fs::write(&artifact, b"artifact").unwrap();

    let another = fixture.0.join("cargo-installX1y2Z3");
    fs::create_dir_all(another.join("release")).unwrap();
    File::create(another.join("release/.cargo-lock")).unwrap();
    assert!(run(&mut fixture.prune_install(&install)).contains("Removed 0 temporary"));
    assert!(
        run(fixture
            .prune_install(&install)
            .args(["--older-than=0", "--dry-run"]))
        .contains("Would remove 1 temporary Cargo install directory(s) (8 B)")
    );
    assert!(artifact.is_file());
    assert!(
        run(fixture.prune_install(&install).arg("--older-than=0"))
            .contains("Removed 1 temporary Cargo install directory(s) (8 B)")
    );
    assert!(!install.exists() && another.is_dir());
    assert!(
        run(fixture.prune_install(&install).arg("--older-than=0")).contains("Removed 0 temporary")
    );
}

#[test]
fn failed_install_cleanup_preserves_locked_unrecognized_and_external_directories() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    let install = fixture.0.join("cargo-installA1b2C3");
    let profile = install.join("release");
    fs::create_dir_all(&profile).unwrap();
    let artifact = profile.join("artifact");
    fs::write(&artifact, b"artifact").unwrap();

    let mut command = fixture.prune_install(&install);
    command.arg("--older-than=0");
    assert!(run(&mut command).contains("no Cargo build lock was found"));
    let lock = File::create(profile.join(".cargo-build-lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(run(&mut command).contains("Skipped locked Cargo install directory"));
    assert!(artifact.is_file());

    let external_install = outside.0.join("cargo-installA1b2C3");
    fs::create_dir(&external_install).unwrap();
    assert!(
        !fixture
            .prune_install(&external_install)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(external_install.is_dir());
}

#[cfg(unix)]
#[test]
fn failed_install_cleanup_preserves_linked_directories() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let outside = Fixture::new();
    let install = fixture.0.join("cargo-installA1b2C3");
    let external = outside.0.join("file");
    fs::write(&external, b"outside").unwrap();

    symlink(&outside.0, &install).unwrap();
    let output = fixture
        .prune_install(&install)
        .arg("--older-than=0")
        .output()
        .unwrap();
    assert!(!output.status.success() && install.is_symlink());
    fs::remove_file(&install).unwrap();

    let profile = install.join("release");
    fs::create_dir_all(&profile).unwrap();
    File::create(profile.join(".cargo-lock")).unwrap();
    symlink(&outside.0, profile.join("linked")).unwrap();
    assert!(
        run(fixture.prune_install(&install).arg("--older-than=0")).contains("Removed 0 temporary")
    );
    assert!(install.is_dir() && external.is_file());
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
