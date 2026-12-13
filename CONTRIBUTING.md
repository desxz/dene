# Contributing

Issues and pull requests are welcome.

## Development setup

- Rust **1.88+** (see `rust-version` in `Cargo.toml`); `rust-toolchain.toml`
  selects stable + rustfmt/clippy for contributors.
- Build: `cargo build --release`

## Gates (must pass before opening a PR)

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI also enforces:

- **100% line coverage** on the macOS build — every new line,
  including error paths, needs a test. Measure locally with
  `cargo llvm-cov --lcov --output-path target/coverage.lcov`
  (requires `cargo-llvm-cov` and LLVM tools).
- MSRV (1.88) build on Ubuntu.
- `cargo deny check` (licenses/advisories; see `deny.toml`).

Pedantic clippy (`cargo clippy -- -W clippy::pedantic`) is advisory
only — it currently reports style suggestions we deliberately don't
gate on.

## Conventions

- New behaviour comes with tests first (TDD): write the failing test,
  watch it fail, then implement.
- The JSON contract (`schema_version` in run/hammer/ci) is stable;
  breaking changes must bump it and update README + tests together.
- README examples must work verbatim — if you change CLI behaviour,
  update the README in the same PR.
- Dogfood when practical: `dene ci --discard .github/workflows/ci.yml`
  runs this repo's CI inside dene itself.

## Releases

Maintainers cut releases by pushing a `v*` tag; the release workflow
builds, checksums and publishes macOS/Linux binaries. Add notable
changes to `CHANGELOG.md` under **[Unreleased]**.

## Code of conduct

Be respectful and constructive. Harassment or discriminatory
behaviour is not tolerated; report violations to the maintainer
listed in `SECURITY.md`.
