# Performance

Numbers come from `scripts/bench.sh` on an Apple-silicon Mac (APFS,
macOS 26), against `target/release/dene`. The tree has 10,000 files
in 100 directories with **unique contents** (a sha256 digest repeated
three times), so content-addressed capture cannot dedupe anything.
Each scenario is the median of repeated runs after warm-up.

```bash
cargo build --release --locked
scripts/bench.sh          # table below
scripts/bench.sh --check  # fail on a regression past the ceilings
```

| Scenario | Current |
|---|---|
| `dene run --apply` (one file changed) | 0.25 s |
| `dene run` (no changes, no retention) | 0.35 s |
| First checkpoint (10k unique files) | 0.96 s |
| Warm checkpoint (one file changed) | 0.05 s |
| `hammer` per run (4 workers, `true`) | 0.10 s |
| `dene run` on a wide tree (10k files in 1 dir) | 0.31 s |
| `dene run --apply` touching all 10k files | 3.03 s |
| Turn checkpoint, 4 KB edit in a 300 MB file | 0.17 s |
| Hook turn checkpoint in steady state (pruning) | 0.14 s |
| Store manifests after 20+ checkpoints | 1.14 MB |
| Blob contents (logical) | 1.85 MB |

Ceilings used by `--check`: run/apply 0.60 s, no-change 0.50 s, first
checkpoint 2.00 s, warm checkpoint 0.20 s, hammer 0.20 s per run, wide
0.60 s, touch-all 3.60 s, large-edit 0.40 s, turn-steady 0.17 s.

## History

| Milestone | `dene run` (10k) | 20 checkpoints |
|---|---|---|
| Full-tree clone snapshots | 1.9 s | 30.5 s / 61 MB real |
| Kernel tree-clone + parallel diff | 0.46 s | 1.9 s / ~2 MB real |
| Git-style fingerprints + reuse | 0.45 s | — |
| Async teardown + hammer reset + parallel capture | 0.28 s | ~1.0 s / ~2 MB real |
| Whole-tree clone + parallel apply + hardware SHA-256 (2026-12-14 audit) | 0.25 s (wide tree 1.80 s → 0.31 s) | large-file turn 1.78 s → 0.17 s; manifests 1.67 MB → 1.14 MB |

## Reading the storage numbers

- **Real allocation.** APFS clones share extents; `du` reports each
  clone's logical blocks, so the store's `du` (41 MB here) overstates
  real disk use by an order of magnitude. The meaningful numbers are
  the manifest sizes and the `df` delta around a batch of checkpoints
  (~2 MB for 20 checkpoints on this tree).
- **Manifests** are content-independent metadata: the first checkpoint
  stores every path (~1.1 MB postcard binary for 10k entries; legacy
  JSON manifests still load), later checkpoints store only changed
  entries (kilobytes).
- **Blobs** hold one entry per unique content; unchanged files reuse
  their previous blob reference via the stat fingerprint, so a turn
  checkpoint after one edit stores one blob plus one manifest entry.

## What dominates

Snapshot creation is one kernel `clonefile` of the whole tree
(~120 ms per 10k files, wide single-directory trees included) plus a
one-pass plan scan (~60 ms per 10k) and small fixups; diffing walks
the sandbox once and reuses the stat index recorded at snapshot
time; teardown (~200 ms of APFS unlink) runs in a detached `rm` and
no longer blocks the command. First-checkpoint capture is the only
O(bytes) path left: it hashes (hardware SHA-256) and clones each
unique file once (parallel, 8 workers). Applying a 10k-file change
is parallel placement (~1 s; the mutator's own CoW-write cost inside
the sandbox dominates the touch-all bench scenario).

Shape note (2026-12-14 gate): a single-top-directory tree
(`one/{500 subdirs × 20}`) runs 0.44 s vs 0.35 s spread — a 1.24×
penalty from the serial subtree walk. Below the 1.5× trigger for a
work-queue collect rewrite; revisit if that shape regresses or
dominates real workloads.
