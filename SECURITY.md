# Security Policy

## Supported versions

SpotVisual is pre-1.0. Only the latest commit on `main` receives security
fixes.

## Reporting a vulnerability

Please **do not** report security problems in public issues, discussions or
pull requests.

Report them privately through GitHub:
[Security → Report a vulnerability](https://github.com/honestyan/SpotVisual/security/advisories/new).

Include:

- what the problem is and what an attacker could do with it,
- steps or a proof of concept to reproduce it,
- the SpotVisual version or commit, and your OS.

Never include real tokens, passwords or Spotify credentials in a report. Use
placeholders.

You should get a first response within 7 days. Once a fix is available, the
advisory is published with credit to the reporter unless you ask otherwise.

## Scope

Examples of issues we want to hear about:

- leaking Spotify tokens, auth codes or PKCE verifiers (logs, files, errors),
- token files or caches written with unsafe permissions,
- the OAuth loopback callback accepting requests it should reject,
- path traversal or unbounded reads when loading playlists or lyrics files,
- crashes triggered by malicious lyrics, playlist or preset files.
