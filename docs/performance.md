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
| `dene run --apply` (one file changed) | 0.30 s |
| `dene run` (no changes, no retention) | 0.36–0.38 s |
| First checkpoint (10k unique files) | 1.13 s |
| Warm checkpoint (one file changed) | 0.05 s |
| `hammer` per run (4 workers, `true`) | 0.10 s |
| `dene run` on a wide tree (10k files in 1 dir) | 1.80 s |
| `dene run --apply` touching all 10k files | 4.58 s |
| Turn checkpoint, 4 KB edit in a 300 MB file | 1.78 s |
| Hook turn checkpoint in steady state (pruning) | 0.19 s |
| Store manifests after 20+ checkpoints | 1.67 MB |
| Blob contents (logical) | 1.85 MB |

Ceilings used by `--check`: run/apply 0.60 s, no-change 0.50 s, first
checkpoint 2.00 s, warm checkpoint 0.20 s, hammer 0.20 s per run, plus
the audit scenarios above (wide 2.10 s, touch-all 5.40 s, large-edit
2.10 s, turn-steady 0.23 s; baselines from the 2026-12-14 audit).

## History

| Milestone | `dene run` (10k) | 20 checkpoints |
|---|---|---|
| Full-tree clone snapshots | 1.9 s | 30.5 s / 61 MB real |
| Kernel tree-clone + parallel diff | 0.46 s | 1.9 s / ~2 MB real |
| Git-style fingerprints + reuse | 0.45 s | — |
| Async teardown + hammer reset + parallel capture | 0.28 s | ~1.0 s / ~2 MB real |

## Reading the storage numbers

- **Real allocation.** APFS clones share extents; `du` reports each
  clone's logical blocks, so the store's `du` (41 MB here) overstates
  real disk use by an order of magnitude. The meaningful numbers are
  the manifest sizes and the `df` delta around a batch of checkpoints
  (~2 MB for 20 checkpoints on this tree).
- **Manifests** are content-independent metadata: the first checkpoint
  stores every path (~1.7 MB for 10k entries), later checkpoints store
  only changed entries (kilobytes).
- **Blobs** hold one entry per unique content; unchanged files reuse
  their previous blob reference via the stat fingerprint, so a turn
  checkpoint after one edit stores one blob plus one manifest entry.

## What dominates

Snapshot creation is one kernel `clonefile` of the tree (~120 ms per
10k files) plus a one-pass plan scan; diffing walks the sandbox once
and reuses the stat index recorded at snapshot time; teardown
(~200 ms of APFS unlink) runs in a detached `rm` and no longer blocks
the command. First-checkpoint capture is the only O(bytes) path left:
it hashes and clones each unique file once (parallel, 8 workers).
