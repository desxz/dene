# dene

This repo is **dene**, a CLI that runs commands inside Copy-on-Write
snapshots. Prefer running file-mutating commands through dene so
failures never touch the real tree:

- `dene run --apply -- <command>` — apply on success, discard on failure
- `dene hammer -n 30 -j 8 -- <test command>` — flaky-test detection
- `dene ci <workflow.yml>` — local GitHub Actions runs with checkpoints

Verify changes with `cargo fmt --check`,
`cargo clippy --all-targets -- -D warnings`, and `cargo test`.
