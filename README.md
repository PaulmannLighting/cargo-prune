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
| `--artifacts` | Also remove stale binaries, libraries, examples, dependency artifacts, and build-script output. |
| `--failed-install-dir [PATH]` | Clean the temporary build directory reported by a failed `cargo install`. Omit the path to list candidates in the system temporary directory. |
| `--keep-last COUNT` | Preserve up to this many completed sessions per crate cache. The default is 0. |
| `--profile NAME` | Limit pruning to one profile. `dev` and `test` select `debug`, and `bench` selects `release`. |
| `--target NAME` | Select a target directory name, or `host` for builds that omit Cargo's `--target`. |
| `--manifest-path PATH` | Resolve the workspace using a specific `Cargo.toml`. |
| `--build-dir PATH`, `--target-dir PATH` | Scan a specific build directory, including outside a Cargo workspace. |
| `-v`, `--verbose` | List each removed session and artifact. |

Cargo metadata resolves configured build and target directories. Older Cargo versions that report only the target directory use that field. Use `--build-dir` when pruning a separate build directory an older Cargo does not report, or when cleaning an old build directory after changing Cargo configuration. Both host and cross-target caches are included by default.

With `--artifacts`, Cargo's target and intermediate build directories are both scanned for build outputs in the selected profiles and targets. An explicit `--build-dir` limits the scan to that directory. The age threshold uses each file's modification time or the newest modification time within a build output directory or debug-symbol bundle. Cargo profiles with active locks are skipped. Subsequent builds can regenerate removed artifacts.

The output displays logical cache file sizes using units such as `B`, `KiB`, `MiB`, and `GiB`. Actual disk space recovered can differ, for example when another file still hard-links to the same data. Sessions locked by a running compiler are skipped.

On an interactive terminal, a spinner runs while scanning. The progress bar on stderr counts processed sessions and, with `--artifacts`, build artifacts in the same total. The count includes discovered items that are kept or skipped. During pruning, the bar shows bytes removed out of the estimated total and updates that estimate and the ETA as items are rechecked. During dry runs, the bar shows the running size of eligible items and estimates the remaining time from the item processing rate. Summaries and individual listings go to stdout.

## Failed installs

Run the scan without a path to list possible leftovers in the system temporary directory. The scan works outside a workspace on Linux and Windows, skips locked or inaccessible directories, and lists candidates with their sizes. Cargo keeps the same directory layout during an install and after a failure, so the scan only lists paths for review.

```sh
cargo prune --failed-install-dir --older-than 0
cargo prune --failed-install-dir /tmp/cargo-installA1b2C3 --older-than 0 --dry-run
```

For cleanup, pass the exact path Cargo reported after the failed install and any retries using it have exited. On Windows, quote the path, for example `"$env:TEMP\cargo-installA1b2C3"` in PowerShell. Run both commands with the same temporary-directory environment as the install.

Cargo-prune checks for a Cargo-named directory with existing build lock files directly under the temporary directory. It skips the whole install directory if a lock is busy or the tree contains symbolic links or Windows reparse points. Cargo's locks cover compilation, so use this mode only for a directory reported by a completed failure. The same 30-day age threshold applies to the newest modification in the tree. Use `--older-than 0` to preview or remove a recent failure, and omit `--dry-run` to remove it.

On an interactive terminal, the same progress display shows the scan and the size of the temporary directory being removed.
