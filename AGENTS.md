# Agent instructions

This repository is **dene** — a CLI that runs commands inside
Copy-on-Write snapshots. When working in this repo:

- Wrap file-mutating commands in a snapshot so failures never touch
  the real tree: `dene run --apply -- <command>`
  (build the binary first with `cargo build --release` if needed).
- Verify changes with the project gates, in order:
  `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`.
- Dogfood: `dene ci --discard .github/workflows/ci.yml` runs this
  repo's own CI inside dene itself.
- Line coverage is gated at 100% on macOS CI — new code needs tests
  covering every line, including error paths.
- The JSON output contract (`schema_version`) is stable across
  `run`/`hammer`/`ci`; breaking it requires a version bump.
