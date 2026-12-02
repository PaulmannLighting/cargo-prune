# cargo-prune

`cargo prune` frees disk space by removing stale Rust incremental compilation sessions from the current workspace. Add `--artifacts` to also clean up stale build outputs.

## Install

From this directory, using Rust 1.89 or later:

```sh
cargo install --path . --locked
```

## Use

Run the command from a Cargo package or workspace:

```sh
cargo prune --dry-run
cargo prune
cargo prune --older-than '1h 30m' --keep-last 1 --profile dev --target host
cargo prune --artifacts --older-than 14d --dry-run
```

By default, sessions with no files or directories modified in the last 30 days are eligible. `--older-than 0` makes any unlocked session eligible by age. `--keep-last N` protects the `N` most recent completed sessions for each crate cache, even when they exceed the age threshold. This is useful if you want to keep a warm incremental cache for each crate. A later build can regenerate pruned data as needed.

| Option | Effect |
| --- | --- |
| `-n`, `--dry-run` | Preview eligible removals and their sizes without deleting anything. |
| `--older-than DURATION` | Set the minimum age with a duration such as `1d`, `2h`, `90m`, `1h30m`, or `4.2s`. Bare integers mean days. The default is `30d`. |
| `--artifacts` | Also prune stale binaries, libraries, examples, dependency artifacts, build-script output, and package archives. |
| `--scan-temp` | Inventory recognized Cargo output under the system temporary directory. |
| `--keep-last COUNT` | Preserve up to this many completed sessions per crate cache. The default is 0. |
| `--profile NAME` | Limit pruning to one profile. `dev` and `test` select `debug`, and `bench` selects `release`. |
| `--target NAME` | Select a target directory name, or `host` for builds that omit Cargo's `--target`. |
| `--manifest-path PATH` | Resolve the workspace using a specific `Cargo.toml`. |
| `--build-dir PATH`, `--target-dir PATH` | Scan a specific build directory, including outside a Cargo workspace. |
| `-v`, `--verbose` | List each removed session and artifact. |

Cargo metadata resolves configured build and target directories. Older Cargo versions that report only the target directory use that field. Use `--build-dir` when pruning a separate build directory an older Cargo does not report, or when cleaning an old build directory after changing Cargo configuration. Both host and cross-target caches are included by default.

With `--artifacts`, Cargo's target and intermediate build directories are both scanned for build outputs in the selected profiles and targets. An explicit `--build-dir` limits the scan to that directory. The age threshold uses each file's modification time or the newest modification time within a build output directory or debug-symbol bundle. Cargo profiles with active locks are skipped. Subsequent builds can regenerate removed artifacts.

Without a profile or target filter, `--artifacts` also removes stale `.crate` archives from Cargo's `package/` output. Cargo's reusable `package/tmp-crate/` archives are emptied under lock so future runs can reuse the files. Locked archives are skipped.

The output displays logical cache file sizes using units such as `B`, `KiB`, `MiB`, and `GiB`. Actual disk space recovered can differ, for example when another file still hard-links to the same data. Sessions locked by a running compiler are skipped.

On an interactive terminal, a spinner runs while scanning. The progress bar on stderr counts processed sessions and, with `--artifacts`, build artifacts in the same total. The count includes discovered items that are kept or skipped. During pruning, the bar shows bytes removed out of the estimated total and updates that estimate and the ETA as items are rechecked. During dry runs, the bar shows the running size of eligible items and estimates the remaining time from the item processing rate. Summaries and individual listings go to stdout.

## Incremental cache layout

The paths below are relative to the build directory resolved by Cargo metadata or selected with `--build-dir`.

```text
<profile>/incremental/<crate-cache>/                   # Build without --target
<target>/<profile>/incremental/<crate-cache>/          # Build with --target
```

A crate cache directory is named `<crate-name>-<hash>`. Inside it, rustc uses the same timestamp and nonce in the session directory name and its sibling lock file.

```text
<crate-name>-<hash>/
  s-<timestamp>-<nonce>-working/       # Session in progress
  s-<timestamp>-<nonce>-<hash>/        # Completed session
  s-<timestamp>-<nonce>.lock          # Lock for either form
```

A successful compilation renames the working directory to the completed form. `cargo prune` skips sessions whose lock is held and applies `--keep-last` to completed sessions within each crate cache.

## Temporary build output

Use the same temporary-directory environment as Cargo. `--scan-temp` lists recognized output directories. Pass one of those directories to `--build-dir` to preview cleanup, then omit `--dry-run` to prune it.

```sh
cargo prune --scan-temp
cargo prune --build-dir /path/to/confirmed/build/output --artifacts --dry-run
```

On Linux, set `TMPDIR` for the inventory if you need to look somewhere other than the current temporary directory. For example, `TMPDIR=/tmp cargo prune --scan-temp` scans `/tmp` after you redirect Cargo to another location.

The inventory checks immediate children of the temporary directory and their `target/` subdirectories for Cargo's rustc cache, build locks, or a cache tag with package archives. It reports logical file sizes in descending order when it can read the entire tree. The progress bar shows the count of output directories found and the total size measured so far. Cleanup applies the same age and lock checks to recognized build artifacts and incremental sessions in the selected directory.
