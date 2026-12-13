#!/usr/bin/env bash
# Deterministic dene run demo: failure rolls back, success applies.
# Binary: $DENE_BIN, else <repo>/target/release/dene
# (build with `cargo build --release` first).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
DENE="${DENE_BIN:-$REPO_ROOT/target/release/dene}"
if [ ! -x "$DENE" ]; then
  echo "dene binary not found at $DENE (build: cargo build --release, or set DENE_BIN)" >&2
  exit 2
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"

printf 'good code\n' > src.txt

echo "\$ dene run -- sh -c \"echo BROKEN > src.txt; exit 1\""
"$DENE" run -- sh -c "echo BROKEN > src.txt; exit 1" || true
grep -qx 'good code' src.txt || { echo "FAIL: workspace changed after failed command"; exit 1; }
echo "PASS 1/2: failed command left the workspace untouched"

echo "\$ dene run --apply -- sh -c \"echo fixed > src.txt\""
"$DENE" run --apply -- sh -c "echo fixed > src.txt"
grep -qx 'fixed' src.txt || { echo "FAIL: successful change was not applied"; exit 1; }
echo "PASS 2/2: successful change applied after review"
