## What & why

<!-- One or two sentences. Link the issue if there is one. -->

## Verification

- [ ] `blood check --all-errors` passes
- [ ] `blood lint` passes
- [ ] `BLOOD_NO_VERDICT_CACHE=1 blood test` passes (all tests preserved)
- [ ] `blood build --release -o .build/dene` succeeds
- [ ] README updated if CLI behaviour or output changed (examples verified verbatim)
- [ ] JSON `schema_version` bumped if the envelope changed
