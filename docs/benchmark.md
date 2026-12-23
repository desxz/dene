# Rust vs Blood Benchmark

> Historical comparison from the migration session; the Rust implementation and Cargo files were removed afterward.

Harness: repository's existing `scripts/bench.sh` (10,000 unique 195-byte files in 100 directories, plus 300 MB large-file and 25-turn hook scenarios). Baseline reference: `docs/performance.md`.

Environment: Apple M1, macOS 26.6.2 (Darwin 25.6), APFS data volume, Blood 0.0.19 release vs Rust release (`target/release/dene`).

## Command

```sh
cargo build --release --locked
DENE="$PWD/target/release/dene" scripts/bench.sh
DENE=/tmp/dene-blood-final scripts/bench.sh

# regression gate
DENE="$PWD/target/release/dene" scripts/bench.sh --check
DENE=/tmp/dene-blood-final scripts/bench.sh --check
```

Three full runs of each binary were executed sequentially; table values are medians.

## Timing results

| Scenario | Rust median (s) | Blood median (s) | Blood / Rust | `--check` ceiling | Rust | Blood |
|---|---:|---:|---:|---:|---|---|
| `run --apply` (one file changed) | 0.185 | 0.239 | 1.29× | 0.60 | Pass | Pass |
| `run` (no changes, no retention) | 0.182 | 0.245 | 1.35× | 0.50 | Pass | Pass |
| First checkpoint (10k unique files) | 0.199 | 0.557 | 2.80× | 1.20 | Pass | Pass |
| Warm checkpoint (one file changed) | 0.051 | 0.042 | 0.82× | 0.15 | Pass | Pass |
| `hammer` per run (4 workers) | 0.088 | 0.111 | 1.26× | 0.20 | Pass | Pass (median) |
| `run` on wide tree (10k files, one dir) | 0.246 | 0.269 | 1.09× | 0.60 | Pass | Pass |
| `run --apply` touching all 10k files | 2.734 | 5.184 | 1.90× | 3.60 | Pass | **Fail** |
| Turn checkpoint, 4 KB edit in 300 MB file | 0.178 | 0.413 | 2.32× | 0.40 | Pass | **Fail** (median) |
| Hook turn checkpoint in steady state | 0.065 | 0.071 | 1.09× | 0.11 | Pass | Pass |

## Storage results

| Metric | Rust | Blood | Delta |
|---|---:|---:|---:|
| Store manifests | 0.57 MB | 0.57 MB | 0% |
| Store blob contents (logical) | 0.81 MB | 0.80 MB | -1.2% |
| Store logical (`du`) | 1.65 MB | 1.63 MB | -1.2% |
| First checkpoint actual disk (`statvfs` delta) | 1.39 MB | 1.37 MB | -1.4% |
| Store files after 20+ checkpoints | 79 | 73 | -6 files |

## `--check` gate

- Rust: exits **0**, `bench --check: within ceilings`.
- Blood: exits **1** in the check run (observed failures: `hammer_per_run_s=0.389 > 0.2` and `run_touch_all_s=4.451 > 3.6`); median timings above exceed ceilings on `run_touch_all_s` (5.184 > 3.60) and marginally on `checkpoint_large_edit_s` (0.413 > 0.40). Hammer median is within ceiling (0.111 < 0.20) but showed variance in the single `--check` run.

## Correctness checks alongside benchmark

- `blood check --all-errors`: `ok: check`
- Uncached Blood test suite: `picked=444 executed=444 passed=444 failed=0 skipped=0 refused=0`
- Every benchmark command completed successfully on both binaries (exit 0, expected store/files produced). Storage footprints match closely; Blood creates 6 fewer store files in the 20-checkpoint store.

## Likely causes of the slower Blood paths

- `run_touch_all`: Blood `dene.diff_engine.apply_diff` places added/modified entries sequentially; Rust uses `place_parallel`.
- `checkpoint_first`: Blood `capture_entries_parallel` walks/captures entries sequentially; Rust parallelizes capture.
- `checkpoint_large_edit`: Blood `sha256.hash_file_hex` reads the whole 300 MB file into memory before hashing; no streaming/hardware SHA path.
- `hammer`: Blood uses `std.tasks.parallel_for` for workers, but per-worker snapshot/reset overhead is higher than Rust.

## Conclusion

Functionally, both binaries run the benchmark successfully and produce near-identical store sizes; Blood's correctness is confirmed by 444/444 Blood tests and 213/213 Rust integration oracle tests. Performance is slower in several paths (notably first checkpoint 2.8×, touch-all apply 1.9×, large-file checkpoint 2.3×), and the Blood `--check` gate currently fails.


## Post-cleanup Blood run

After the Blood code-quality pass (streaming SHA-256, avoiding duplicate hashing after same-size probes, parallel `apply_diff`, `take_base_index` move, reduced env/report clones, lint cleanup), a fresh run gives:

| Scenario | Rust baseline median (s) | Blood before cleanup median (s) | Blood after cleanup (s) |
|---|---:|---:|---:|
| `run --apply` | 0.185 | 0.239 | 0.267 |
| `run` (no changes) | 0.182 | 0.245 | 0.261 |
| First checkpoint | 0.199 | 0.557 | 0.538 |
| Warm checkpoint | 0.051 | 0.042 | 0.038 |
| `hammer` per run | 0.088 | 0.111 | 0.136 |
| Wide-tree run | 0.246 | 0.269 | 0.263 |
| Touch-all apply | 2.734 | 5.184 | **3.276** |
| 300 MB turn checkpoint | 0.178 | 0.413 | **0.177** |
| Steady-state hook turn | 0.065 | 0.071 | **0.053** |

Storage remains equivalent (0.57 MB manifests, 0.80 MB blobs, 1.36 MB first-checkpoint disk delta). Functional gates after cleanup: 444/444 Blood tests pass, `blood check --all-errors` passes, `blood lint` exits 0 with zero warnings, release build succeeds, and `scripts/bench.sh --check` now passes (`bench --check: within ceilings`).
