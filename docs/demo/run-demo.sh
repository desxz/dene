#!/usr/bin/env bash
# Deterministic dene undo demo.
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
printf 'port = 8080\n' > app.conf

echo "\$ dene checkpoint create base"
"$DENE" checkpoint create base

echo "\$ # the agent goes rogue: overwrites, deletes, adds junk"
printf 'BROKEN{{$bad syntax\n' > src.txt
rm app.conf
printf 'junk\n' > junk.log

echo "\$ dene checkpoint status base"
"$DENE" checkpoint status base

echo "\$ dene undo base --yes"
"$DENE" undo base --yes

printf 'port = 8080\n' > expected.conf
cmp src.txt <(printf 'good code\n') && cmp app.conf expected.conf && [ ! -e junk.log ]
echo "PASS: workspace restored exactly (src.txt + app.conf back, junk.log gone)"
