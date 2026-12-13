#!/usr/bin/env bash
# dene Claude Code plugin hook.
# Delegates to the dene binary when it is installed; otherwise the
# command passes through unchanged (fail-open).
if command -v dene >/dev/null 2>&1; then
  exec dene hook claude
fi
cat >/dev/null
exit 0
