# Contributing

Issues and pull requests are welcome.

## Development setup

- Blood **0.0.19** — install from <https://github.com/anomalyco/blood>.
- Fetch dependencies once per checkout: `blood pkg fetch`
- Build: `blood build --release -o .build/dene`

## Gates (must pass before opening a PR)

```sh
blood pkg fetch
blood check --all-errors
blood lint
BLOOD_NO_VERDICT_CACHE=1 blood test
blood build --release -o .build/dene
```

CI runs these gates on macOS and Ubuntu. `blood-lint.json` allows
`unwired_export` for the small set of parity-kept public compatibility and
test-helper symbols; every other warning rule remains enabled. Remaining lint
output is advisory (`needless_clone`, etc.).

## Conventions

- New behaviour comes with tests first (TDD): write the failing test,
  watch it fail, then implement; keep original test names and behavior.
- Write idiomatic Blood per `blood-style.md`: explicit ownership with
  `move`/borrows, typed `needs`/`fails`, `defer`/`errdefer` cleanup,
  state in service layers, no `let mut`, `use`, `as` casts, or block comments.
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
