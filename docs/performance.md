# Performance

Numbers come from `scripts/bench.sh` on an Apple-silicon Mac (APFS,
macOS 26), against `.build/dene`. **The table below records the pre-migration Rust
baseline; current Blood medians and the side-by-side comparison are in
[`benchmark.md`](benchmark.md).** The tree has 10,000 files
in 100 directories with **unique contents** (a sha256 digest repeated
three times), so content-addressed capture cannot dedupe anything.
Each scenario is the median of repeated runs after warm-up; the disk
measurement is the minimum `statvfs` delta of three fresh stores
after `os.sync()`. Ambient `DENE_*` hook variables are stripped so
the normal CLI path is measured.

```bash
blood build --release -o .build/dene
scripts/bench.sh          # table below
scripts/bench.sh --check  # fail on a regression past the ceilings
```

| Scenario | Current |
|---|---|
| `dene run --apply` (one file changed) | 0.21 s |
| `dene run` (no changes, no retention) | 0.20 s |
| First checkpoint (10k unique files) | 0.20 s |
| Warm checkpoint (one file changed) | 0.05 s |
| `hammer` per run (4 workers, `true`) | 0.09 s |
| `dene run` on a wide tree (10k files in 1 dir) | 0.26 s |
| `dene run --apply` touching all 10k files | 3.30 s |
| Turn checkpoint, 4 KB edit in a 300 MB file | 0.19 s |
| Hook turn checkpoint in steady state (pruning) | 0.07 s |
| Store manifests after 20+ checkpoints | 0.57 MB |
| Blob contents (logical) | 0.81 MB |
| First checkpoint actual disk (statvfs delta) | 1.39 MB |
| Store files after 20+ checkpoints | 79 |

Ceilings used by `--check`: run/apply 0.60 s, no-change 0.50 s, first
checkpoint 1.20 s, warm checkpoint 0.15 s, hammer 0.20 s per run, wide
0.60 s, touch-all 3.60 s, large-edit 0.40 s, turn-steady 0.11 s;
manifests 0.80 MB, blobs 1.20 MB, store `du` 3.00 MB, first-checkpoint
actual disk 2.50 MB.

## History

| Milestone | `dene run` (10k) | 20 checkpoints |
|---|---|---|
| Full-tree clone snapshots | 1.9 s | 30.5 s / 61 MB real |
| Kernel tree-clone + parallel diff | 0.46 s | 1.9 s / ~2 MB real |
| Git-style fingerprints + reuse | 0.45 s | — |
| Async teardown + hammer reset + parallel capture | 0.28 s | ~1.0 s / ~2 MB real |
| Whole-tree clone + parallel apply + hardware SHA-256 (2026-12-14 audit) | 0.25 s (wide tree 1.80 s → 0.31 s) | large-file turn 1.78 s → 0.17 s; manifests 1.67 MB → 1.14 MB |
| Packed small blobs + manifest v3 + delta composition + parallel plan scan (2026-12-14) | 0.20 s (wide tree 0.26 s) | first checkpoint 1.16 s → 0.15 s (bench 0.20 s) / 6.3 → 1.39 MiB real; manifests 1.14 → 0.57 MB; blobs 1.85 → 0.81 MB; turn steady 0.145 → 0.066 s |

## Reading the storage numbers

- **Real allocation.** APFS clones share extents, so `du` overstates
  loose reflink blobs. `scripts/bench.sh` now records the `statvfs`
  delta of a fresh first checkpoint after `os.sync()`: 1.39 MiB for
  10k unique small files, versus ~6.3 MiB before packing (the store
  used to create 10,000 blob inodes and now creates 10 files).
- **Manifests (v3)** store raw 32-byte digests, tagged kinds,
  front-coded sorted paths, and delta-encoded timestamp/inode/device
  fields; the first 10k-file checkpoint is a 0.57 MB manifest (from
  1.14 MB). Legacy `DENE-MF2` and JSON manifests still load. Each
  checkpoint is a delta against the previous full checkpoint, and
  dropping a checkpoint composes the two adjacent deltas directly
  (O(changed entries)) instead of re-resolving the whole tree.
- **Blobs** are hybrid. Capture batches with at least 512 files of at
  most 512 bytes pack those files into bounded `.pack` files (records
  are per-file LZ4 when that is smaller, otherwise raw; 10k 195-byte
  bench files compress from 1.85 MB to 0.81 MB). Manifest entries
  locate packed records by a manifest-local pack table + offset.
  Larger files and small batches stay as loose APFS/reflink blobs so
  a one-file turn does not allocate a 4 KiB pack block. GC and budget
  eviction cover both representations.

## What dominates

Snapshot creation is one kernel `clonefile` of the whole tree
(~105 ms per 10k files, wide single-directory trees included) plus
a parallel top-level plan scan that records the diff index and
skips `.git` indexing (it is still cloned and checked for fixups);
diffing walks the sandbox once and reuses the stat index recorded at
snapshot time; teardown (~200 ms of APFS unlink) runs in a detached
`rm` and no longer blocks the command. First-checkpoint capture reads
and hashes small files once and writes compressed pack records
(no per-file clone/rename), so it is now roughly on par with a
no-change run. Applying a 10k-file change is parallel placement
(rename fast path without a prior lstat; the mutator's own CoW-write
cost inside the sandbox dominates the touch-all bench scenario).

Shape note: the plan scan and diff collect parallelize across
top-level entries; a single-top-directory tree
(`one/{500 subdirs × 20}`) still walks that one subtree serially,
the known ~1.24× penalty from the previous audit. Below the 1.5×
trigger for a work-queue walker rewrite; revisit if that shape
regresses or dominates real workloads.
