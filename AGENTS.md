# Agent instructions

This repository is **dene** — a Blood CLI that runs commands inside
Copy-on-Write snapshots. When working in this repo:

- Blood toolchain: v0.0.19. Read the Blood docs before changing language-level
  code (`blood-style.md`, `guide/language.md`, `guide/effects.md`,
  `guide/ownership.md`, `guide/concurrency.md`, `guide/testing.md`).
- First checkout: `blood pkg fetch` (fetches the pinned dependencies).
- Build: `blood build --release -o .build/dene`.
- Verify changes with the project gates, in order:
  `blood check --all-errors`, `blood lint`,
  `BLOOD_NO_VERDICT_CACHE=1 blood test`, and the release build.
- When mutating files with the built CLI, wrap the command in a snapshot so
  failures never touch the real tree: `.build/dene run --apply -- <command>`.
- Keep all tests: test names and behavior are the parity contract; do not
  weaken, skip, or delete tests to make a change pass.
- Dogfood: `.build/dene ci --discard .github/workflows/ci.yml` runs this
  repo's own CI inside dene itself.
- The JSON output contract (`schema_version`) is stable across
  `run`/`hammer`/`ci`; breaking it requires a version bump.
