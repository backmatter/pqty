# Contributing to pqty

Bug reports and focused pull requests are welcome. Open an issue before work
that changes Artifact Protocol v1, resolution semantics, registry behavior,
store ownership, or supported platforms.

Security reports belong in the private channel described in
[SECURITY.md](SECURITY.md), not the public issue tracker.

To add a LaTeX package to the registry, follow
[this guide](docs/adding-a-package.md).

## Development setup

The repository pins its minimum supported Rust toolchain. Install
[`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) for the dependency
policy check:

```sh
cargo install cargo-deny --locked
```

Run before opening a pull request:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo deny check
```

The CI browser job also verifies streaming integrity, OPFS persistence across a
Chromium restart, offline reuse, and corrupt or truncated input rejection. Run
the same self-contained fixture locally with [Vite+](https://viteplus.dev/)
(`vp`), which runs Node 26 and pnpm:

```sh
vp install
vp run check
vp exec -- playwright install --with-deps --only-shell chromium
cargo build --locked --bin pqty
vp run test:browser
```

`vp run check` formats and lints the browser adapter. The root package is
private verification tooling; it is not a runtime dependency of the Rust CLI or
the standalone browser adapter.

When TeX Live is available, also run:

```sh
cargo xtask tex
```

Use `cargo xtask tex common`, `cargo xtask tex convergence`, or
`cargo xtask tex corpus [CASE...]` for a focused acceptance run. The
[corpus notes](corpus/README.md) describe the required TeX tools. The harness
uses a locally discoverable `texlive.tlpdb` by default. Set
`PQTY_XTASK_REMOTE=YYYY-MM-DD` to exercise an immutable remote snapshot instead;
CI pins the snapshot used for the release acceptance suite. State any checks
you could not run in the pull request.

After changing `registry/` or registry code, also run:

```sh
cargo xtask registry
```

It builds the registry into `target/registry` and typesets every paper in
`registry/papers/` from it. Pass paper names, or `--changed-since origin/main`,
for a focused run. It needs
pdfLaTeX, XeLaTeX, LuaLaTeX, and BibTeX, and downloads packages on first use.
`cargo xtask registry arxiv` also builds the published papers listed in
`registry/arxiv.json`; it downloads their sources into `target/`.
`cargo xtask registry upstream` lists entries whose authors have published
something newer, or whose downloads changed or disappeared.

## Releasing a package set

`cargo xtask set TEXLIVE-DATE REGISTRY-DATE` makes the [package set](docs/package-set.md)
that Shipout, texe and Citet share. Publish `target/sets/set-DATE.tar.zst` as the release
`set-DATE`, not as the latest one, with the two SHA-256 that the command prints in its
text. Shipout pins this file, and texe and Citet get the set with their next Shipout.

## Releasing to texe

texe pins an exact pqty revision. After a pqty release, bump that pin in texe
by hand; see [texe's release procedure](https://github.com/backmatter/texe/blob/main/docs/releasing.md).
Use a new release version for changed binaries rather than replacing an
existing tag.

## Pull requests

- Keep changes focused and add regression tests for behavior changes.
- Keep Rust models, JSON Schemas, golden artifacts, and protocol documentation
  aligned.
- Do not weaken path, ownership, digest, download, expansion, or resource
  limits to make a fixture pass.
- Explain user-visible behavior and trust-boundary changes.
- Use a Conventional Commit title. Accepted types are `feat`, `fix`, `docs`,
  `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `style`, and `revert`;
  for example, `fix(store): reject a corrupt object`.

By contributing, you agree that your contribution is licensed under the
repository's MIT license.
