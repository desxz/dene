# Security policy

## Reporting a vulnerability

Please **do not** open a public issue for security problems. Use
GitHub's private vulnerability reporting for this repository
(**Security → Report a vulnerability**), or email the maintainer at
muratgun545@gmail.com.

We aim to acknowledge reports within a few days and to ship a fix
or a mitigation plan before any public disclosure.

## Scope notes

dene executes user-supplied commands by design — running a command
through dene is running it with your privileges. The security
surface that matters is the *sandbox boundary*:

- snapshots must not write outside the workspace (except documented
  cache-sharing and symlink opt-outs),
- CI workflows run locally must not escape the sandbox via
  `working-directory:`, replaced sandbox roots, or path tricks,
- hooks and init must fail open (never block or corrupt the agent's
  normal permission flow) and never strand stale registrations.

Reports about those boundaries are especially welcome.

## Supported versions

Only the latest release is supported with security fixes.
