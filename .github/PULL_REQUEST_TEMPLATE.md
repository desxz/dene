## What & why

<!-- One or two sentences. Link the issue if there is one. -->

## Verification

- [ ] `cargo fmt --check` passes
- [ ] `cargo clippy --all-targets -- -D warnings` passes
- [ ] `cargo test` passes (new behaviour has tests; coverage gate stays at 100% lines on macOS)
- [ ] README updated if CLI behaviour or output changed (examples verified verbatim)
- [ ] JSON `schema_version` bumped if the envelope changed
