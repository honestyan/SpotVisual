# Contributing to SpotVisual

Thanks for your interest in SpotVisual. This guide covers how to set up a
development environment, the checks every change must pass, and the project
rules that keep SpotVisual legal and safe to distribute.

By participating you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Ways to contribute

- **Bug reports and feature requests:** open an issue using one of the
  templates. Search existing issues first.
- **Code and documentation:** open a pull request. For anything larger than a
  small fix, open an issue first so the approach can be agreed on before you
  spend time on it.
- **Security problems:** do not open a public issue. Follow
  [SECURITY.md](SECURITY.md).

## Development setup

SpotVisual targets Linux first (Ubuntu 24.04 is the reference system); CI also
checks and tests it on Windows and macOS. The Rust
toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it on first
build. Install the system packages listed under
[Requirements](README.md#requirements-ubuntu-2404) in the README.

```bash
git clone https://github.com/honestyan/SpotVisual
cd SpotVisual
cargo run -- demo        # no account or credentials needed
```

projectM support (`milkdrop` / `hybrid` modes) is optional and needs
libprojectM 4; see [projectM](README.md#projectm-milkdrophybrid) in the README.

## Workspace layout

| Crate | Responsibility |
|---|---|
| `spotvisual-core` | Pure logic: lyrics parsing, timeline planning, playback clock, frame composition, display topology. No I/O. |
| `spotvisual-engine` | Providers (local, demo, Spotify, LRCLIB), scheduler, cache, audio analysis. |
| `spotvisual-projectm` | Optional runtime-loaded libprojectM bridge. |
| `spotvisual-render` | Bevy renderer and the desktop home screen. |
| `spotvisual-app` | CLI, configuration and wiring. |

Keep logic in the lowest crate that can own it. `spotvisual-core` must stay
free of I/O so it remains fast and deterministic to test.

## Checks

Every pull request must pass these commands. CI runs the same ones.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

If you touch `spotvisual-projectm` or the visual layer, also run:

```bash
cargo clippy --workspace --all-targets --features spotvisual-app/projectm -- -D warnings
cargo test -p spotvisual-projectm --features projectm
```

Guidelines:

- Add or update a test for every behaviour change. Bug fixes should include a
  test that fails without the fix.
- Tests must not need network access, credentials, audio devices or a GPU.
  Use the mock HTTP server (`wiremock`) and the fixtures in `tests/fixtures/`.
- Visual changes cannot be fully checked by CI. Describe what you checked by
  hand in the pull request, and attach a screenshot or short recording.
- Do not label a feature as working in the README unless it has been tested.

## Project rules

These rules are not negotiable. Pull requests that break them will be closed.

- **No copyrighted lyrics or audio in the repository.** Fixtures, tests,
  examples and screenshots must use original text and audio written for this
  project.
- **Spotify: official Web API only.** No unofficial or private endpoints, no
  scraping, no audio capture or download, no DRM circumvention. Features that
  combine Spotify playback with lyrics stay behind
  `spotify.synchronized_visuals_authorized` (off by default).
- **No secrets in code, config, logs or issues.** Never log tokens, auth codes
  or full lyrics. Never accept credentials as command-line arguments.
- **No automatic system changes.** SpotVisual must not install packages or
  change system settings on the user's behalf.
- **Third-party assets** must have a license compatible with MIT/Apache-2.0
  distribution, and the license file must be committed alongside them.

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/):

```
<type>(<optional scope>): <summary in the imperative, lower case, no period>

<optional body: what and why, wrapped at 72 columns>

<optional footer, e.g. "Fixes #12" or "BREAKING CHANGE: ...">
```

Types: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `build`, `ci`,
`chore`, `style`, `revert`. Scopes are crate names without the prefix
(`core`, `engine`, `projectm`, `render`, `app`) or an area such as `spotify`.

Examples:

```
feat(engine): fetch synced lyrics from LRCLIB
fix(render): keep the +50 ms button in place when the value changes
docs: explain the Spotify lyrics offset
```

Keep each commit focused on one change, and make sure it builds.

## Pull requests

1. Fork the repository and create a branch from `main`
   (for example `fix/offset-button`).
2. Make your change with tests, and run the checks above.
3. Update the README and `config.example.toml` if behaviour or configuration
   changes.
4. Open a pull request and fill in the template. Link the related issue.
5. A maintainer reviews it. Please respond to feedback by pushing new commits;
   the branch is squashed or rebased on merge as appropriate.

## Releases (maintainers)

1. Bump `version` in the root `Cargo.toml`, run `cargo check` to refresh
   `Cargo.lock`, and commit as `chore(release): vX.Y.Z`.
2. Tag and push: `git tag vX.Y.Z && git push origin vX.Y.Z`.
3. The Release workflow builds the packages for Linux, Windows and macOS with
   their SHA-256 files and publishes the GitHub release once all of them are
   ready. A pull request that changes the workflow or `packaging/` builds them
   without publishing. `install.sh` always
   installs the latest release.

## License

SpotVisual is dual-licensed under [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. Unless you explicitly state
otherwise, any contribution you intentionally submit for inclusion in the work,
as defined in the Apache-2.0 license, is dual-licensed as above, without any
additional terms or conditions.
