# Add a package to the registry

The registry is for LaTeX packages that TeX Live does not have: conference and
journal styles, thesis classes, and the like. If you wrote a general package,
send it to [CTAN](https://ctan.org/upload) instead. It then reaches TeX Live,
and with it everyone.

You need a pull request with two files.

## 1. Describe the release

Create `registry/packages/<name>/<version>.toml`:

```toml
version = "2025"
released = "2025-05-12"
description = "NeurIPS conference paper style"
homepage = "https://neurips.cc"
license = "unknown"

[[artifact]]
urls = ["https://media.neurips.cc/Conferences/NeurIPS2025/Styles.zip"]
format = "zip"
sha256 = "72032130232955b785cd622b7c52d893e3166f30a90e1e6279d0a28e8373beef"
size = 188273
files = ["Styles/neurips_2025.sty"]
```

- **Name**: lowercase letters, digits, and hyphens. Names on CTAN are taken.
- **Released**: the day the author published this version. It decides which
  version `pqty add <name>` selects.
- **Download**: from the author, over HTTPS, at an address whose content does
  not change. For GitHub, use the commit and not a branch:
  `https://raw.githubusercontent.com/<owner>/<repo>/<commit>/<file>`.
  `format` is `file`, `zip`, `tar-gz`, or `tar-xz`. `sha256sum` and `wc -c`
  give the checksum and the size.
- **Files**: only the package's own. Leave out bundled copies of packages that
  TeX Live has, such as `fancyhdr.sty`.
- **License**: what the author states, as an
  [SPDX identifier](https://spdx.org/licenses/), or `unknown`. An unknown license
  is fine: users then download the package from the author. Do not guess, and do
  not take the license of a repository for files that say something else.
- Add `redistributable = true` only if the license lets anyone pass on **every**
  listed file unchanged. The registry then keeps a copy for the day the original
  address disappears. If the license asks for its text to be included, as MIT
  and Apache-2.0 do, add that file too; see
  [`tmlr`](../registry/packages/tmlr/2023-06-30.toml).

The [format documentation](registry-format.md#building-a-registry) lists the
other keys.

## 2. Add a small paper

Create `registry/papers/<name>/main.tex` with one page that uses the package the
way its authors intend, and `pqty.toml` next to it:

```toml
[packages]
neurips = "2025"
```

Write the text yourself; do not copy a template with an unclear license. The
first line can choose an engine: `% !TEX program = lualatex`.

## 3. Check it

With [Rust](https://rustup.rs/) and TeX Live installed:

```sh
cargo xtask registry --changed-since origin/main
```

This downloads and checks your files and builds your paper from nothing but the
registry. The pull request runs the same check. It fails if the checksum is
wrong, the name or a filename belongs to somebody else, a release has no paper,
or the paper does not build.

A maintainer then compares the entry with its source and reads the package. A
day after the merge, `pqty add <name>` finds it.

## Later

- **New version**: add another file and another paper. A check looks for new
  yearly styles every week, so you need not ask for one. Leave the old ones alone;
  a published release never changes.
- **Mistake in a published entry**: add `<version>-2.toml` with `revision = 2`.
- **Broken release**: set `withdrawn = "reason"`. It is no longer chosen by
  default, and papers that already use it keep working.
- **Your package was added and you object, or want to maintain it**: open an
  issue. Copies are removed on request.

## When the weekly check fails

The job "Entries match their authors' files" of the
[registry workflow](https://github.com/backmatter/pqty/actions/workflows/registry.yml)
fails when an entry and its source differ. `cargo xtask registry upstream` shows
the same list. It never changes an entry; that is up to a maintainer:

- **A style for a new year is out**, or **the author has a newer file**: read the
  changes and add the new version. If you do not want it, add the address and its
  checksum to `known` in [`registry/upstream.json`](../registry/upstream.json).
  The check then stays quiet until the file changes again.
- **The download changed**: new users cannot install this release. Compare the
  files. Add the new one as `<version>-2.toml` with `revision = 2`, and set
  `withdrawn` in the old entry, whose checksum no longer matches anything.
- **The download is gone**: look for the same file at another address of the
  author and publish that with `revision = 2`. Otherwise set `withdrawn` and
  remove its paper. Packages with a copy in the registry still install, so
  these can wait.
- **The author moved or removed a file**, or **a page no longer mentions it**: the
  entry still works, but the check cannot see new versions. Update the
  entry's next version or `upstream.json`.
- **Could not check**: the host did not answer several times. Run the job again
  before you act on it.
