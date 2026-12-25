# pqty registry format

Status: version 1, published at <https://backmatter.github.io/registry>. To add
a package, read [the guide](adding-a-package.md).

A pqty registry is a directory of static files. It can be served by any web
server, copied to a mirror, or used from a local disk. No account, API, or
running service is needed to read it.

The registry distributes LaTeX **packages**: classes, styles, bibliography
styles, fonts, and their runtime files. TeX engines and document templates are
outside its scope.

## Goals

- `\usepackage` stays the dependency list. A project names a package only when
  it comes from outside the TeX distribution or needs another version.
- A published release never changes and never disappears. It can only be
  withdrawn, which stops it from being selected by default.
- One date reproduces a whole environment.
- Every name used on CTAN stays reserved for its CTAN maintainer.
- Anyone can mirror or audit the registry from its public files.

## Layout

```text
registry.json                          signed entry point
snapshots/<snapshot>.json.gz           every package at one date, immutable
snapshots/<snapshot>.community.json.gz the same without TeX Live packages
packages/<name>.json                   all releases of one package, append-only
objects/<sha256>                       mirrored downloads
compat/<snapshot>.json                 build results of test papers
```

Only `registry.json`, `packages/`, and `compat/` change after publication.
Everything else can be cached forever.

All documents are JSON. Readers **must** ignore fields they do not know, and
**must** refuse a document whose `requires` list names a feature they do not
support. A later version can therefore add information, such as publisher
signatures, without breaking existing clients, or make it mandatory by naming
it in `requires`.

The JSON Schemas are
[`pqty.registry-signed`](../schemas/pqty.registry-signed.schema.json),
[`pqty.registry-root`](../schemas/pqty.registry-root.schema.json),
[`pqty.registry-snapshot`](../schemas/pqty.registry-snapshot.schema.json),
[`pqty.registry-package`](../schemas/pqty.registry-package.schema.json), and
[`pqty.registry-compat`](../schemas/pqty.registry-compat.schema.json).

### `registry.json`

```json
{
  "schema": "pqty.registry-signed/v1",
  "signed": "{\"schema\":\"pqty.registry-root/v1\",…}",
  "signatures": [{ "key": "ed25519:…", "signature": "…" }]
}
```

`signed` is the text of the index. The signature is Ed25519 over
`pqty registry root v1`, a newline, and that text. A client verifies it before it
parses the text, which contains:

```json
{
  "schema": "pqty.registry-root/v1",
  "id": "pqty",
  "signed_at": 1798156800,
  "expires_at": 1803340800,
  "latest": "2026-12-25",
  "snapshots": {
    "2026-12-25": {
      "digest": "sha256:…",
      "size": 14155776,
      "community": { "digest": "sha256:…", "size": 41266 }
    }
  }
}
```

Times are seconds since 1970. `digest` and `size` describe the uncompressed
documents. An entry in `snapshots` never changes. A client that has seen one
refuses a registry that later reports another digest for it.

A registry in a local directory may also have the index as a plain file,
without the signature around it.

### Snapshots

A snapshot holds the current release of every package, so one download answers
which package supplies a file.

```json
{
  "schema": "pqty.registry-snapshot/v1",
  "registry": "pqty",
  "snapshot": "2026-07-26",
  "packages": { "neurips": { "version": "2026", "…": "…" } },
  "superseded": { "neurips_2025.sty": ["neurips@2025"] },
  "older": { "neurips": { "2": { "version": "2025", "digest": "sha256:…" } } }
}
```

`superseded` lists files that only older community releases ship, with the
requests that supply them. It lets a client suggest `neurips@2025` for a paper
that loads `neurips_2025.sty`.

`older` lists every release that is not current by its number, with the digest
of its record and the reason if it was withdrawn. The records are in the package
histories. Those files change and are not signed, so a client uses a record from
them only if it matches this digest or the one in a lock.

A package that TeX Live no longer has is left out of new snapshots, because its
files may have moved to another package. Earlier snapshots keep it.

The document without TeX Live packages is otherwise the same. Clients that take
those packages from a TeX Live database read only this small file.

### Package histories

`packages/<name>.json` holds every release in publication order, numbered from
1 without gaps. `withdrawn` maps release numbers to a reason. It is kept
outside the releases because a release record never changes.

### Releases

| Field | Meaning |
| --- | --- |
| `version` | The author's version text, kept as written except that spaces become hyphens. It carries no order. |
| `sequence` | The registry's release number, which does. |
| `published` | UTC date of first publication in this registry. |
| `origin` | `texlive` or `community`; see [selection](#selection). |
| `category` | TeX Live category, `Package` when absent. |
| `description`, `license`, `homepage` | For people. `license` is `unknown` when upstream states none. |
| `dependencies` | Packages needed in addition to those the files load by name. |
| `actions` | TeX Live `execute` lines such as `addMap` and `AddHyphen`. |
| `artifacts` | Downloads that together supply `files`. |
| `files` | TDS path of every runtime file, sorted. |
| `integrity` | SHA-256 over the sorted path and content manifest, when the registry has unpacked the artifacts. |

LaTeX authors write versions such as `2.17z`, `v3b`, or a date. pqty never
compares them: a snapshot names the current release of each package. That is the
version its author released last, even when an older one is added or corrected
later.

The **release digest** is the SHA-256 of the record as compact JSON with
sorted object keys, including unknown fields. Locks record it, so a changed
release is detected even when the registry itself is not trusted to be
consistent.

### Artifacts

| Field | Meaning |
| --- | --- |
| `urls` | Locations of the same bytes, tried in order. A relative URL is below the registry. |
| `format` | `tar-xz`, `tar-gz`, `zip`, or `file`. |
| `checksum` | `sha256:` or `sha512:` of the download. |
| `size` | Exact length in bytes. |
| `members` | TDS path to archive member. Absent when a `tar-xz` archive already uses TDS paths and supplies every file. |

Listing members lets the registry publish a conference kit exactly as its
organisers released it, while installing only the files that belong to it.
Kits often bundle old copies of packages such as `fancyhdr`; those are left
out, and the maintained package is used.

A mirrored artifact lists its original location first and `objects/<sha256>`
last. Files are mirrored only when their licence allows it. Otherwise the
registry depends on the original host, which `pqty info` shows.

## Names

New names use lowercase ASCII letters, digits, and hyphens, up to 64
characters. Names that differ from an existing one only in case, `_`, or `.`
are refused.

Names used by TeX Live or CTAN are reserved for their maintainers.
`registry/reserved-names.txt` records them. Names of the form `@owner/name` are
reserved for private and organisation packages and are not accepted yet.

A runtime filename has one owner. A package that ships a file another package
owns must list it under `replaces`. That marks a deliberate fork, and it takes
effect only in projects that select the fork.

## Selection

For each file a document loads, pqty uses, in this order:

1. a file in the project;
2. a package the project selected in `[packages]`;
3. a package of TeX Live, from the snapshot or from a named database;
4. a community package that a selected package depends on.

A community package the project did not select is never used. pqty names it and
the command that adds it. Anyone may be able to publish in the future, so a
mistyped or newly registered name must not bring code into a document
unnoticed.

A selected package may name an exact version. Everything else comes from the
snapshot. There is no version solver: packages are used in the combination the
snapshot was tested with, plus the project's own choices.

Locks resolved this way use [`pqty.lock/v2`](lockfile-schema.md#pqtylockv2).

## Building a registry

The sources of this repository's registry are in [`registry/`](../registry):

```text
registry.toml                       registry id and TeX Live base
reserved-names.txt                  names in use on CTAN
packages/<name>/<version>.toml      one reviewed community release
papers/<paper>/                     test papers
arxiv.json                          published papers to build as a check
upstream.json                       author pages to watch for new versions
```

A release description looks like this:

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

`released` is the date of the author's release. The latest one that is not
withdrawn is the current release.
Files go to the conventional directory for their type. Use
`{ from = "member", to = "tds/path" }` for another one. Optional keys are
`dependencies`, `actions`, `replaces`, `redistributable`, `withdrawn` with a
reason, and `revision`, which republishes the same author version with
corrected content.

```sh
pqty --snapshot 2026-12-25 registry build --source registry --output public
pqty registry check public
PQTY_REGISTRY_SIGNING_KEY=... pqty registry sign public
```

`build` imports the pinned TeX Live database, downloads and verifies every
community artifact, reports loaded files that no package supplies, and appends
to `public`. It refuses to change a published release or snapshot, and publishes
nothing when the newest snapshot already has the same content. It writes
`registry.json` last, so an interrupted build can be repeated. Run `check`
before uploading: it verifies every digest and that snapshots and histories
agree. `sign` makes the index valid for 60 days; run it again every week, with or
without a new snapshot.

The [publishing workflow](https://github.com/backmatter/registry/blob/main/.github/workflows/publish.yml)
does all this for the registry at the built-in address; see
[the decision](adr/0001-registry-hosting.md).

`cargo xtask registry` builds the registry and then every test paper, using
only the project, the files pqty installed, and the engines with their fonts.
It writes the results to `compat/<snapshot>.json`, which `pqty info` shows.
`cargo xtask registry arxiv` does the same for published papers in
`arxiv.json`, after removing the style files their authors bundled. Every
release needs a paper that selects it. `--changed-since <REF>` builds only the
papers of changed entries, which is what pull requests run.

`cargo xtask registry upstream` compares the entries with what their authors
publish today. It downloads every listed file again, reads the same files from
the default branch of a GitHub repository, tries the address of the next year,
and looks for the next year on the pages in `upstream.json`. It fails and lists
the differences, but changes nothing. The
[weekly run](../.github/workflows/registry.yml) includes it.

The LaTeX formats for these tests are built from the snapshot as well. Engines
preload a format that contains the LaTeX kernel, and packages such as `expl3`
stop with "Mismatched LaTeX support files" when the kernel is from another
release. A tool that runs the engine should build its formats from the locked
snapshot in the same way.

### Moving to a newer TeX Live

`registry.toml` names the day whose TeX Live packages the registry offers. Move
it forward about every two months; the weekly check asks for it after that.

1. Pick a day from the [archive](https://texlive.info/tlnet-archive/) and put it
   into `snapshot`.
2. Put the SHA-256 of the uncompressed database into `sha256`:

   ```sh
   curl --location --user-agent Wget \
     https://texlive.info/tlnet-archive/YYYY/MM/DD/tlnet/tlpkg/texlive.tlpdb.xz |
     xz --decompress | sha256sum
   ```

3. Add new names from <https://ctan.org/json/2.0/packages> to
   `reserved-names.txt`. Never remove one.
4. Run `cargo xtask registry` and `cargo xtask registry arxiv`.

The databases of 19 to 24 December 2026 have no descriptions, licenses, or
versions. `build` refuses such a database; pick another day.

## Trust

The signature on `registry.json` says that the publisher made it. Digests lead
from there to every snapshot, release, download, and installed file. The index
expires, and clients never return to an older one, so a host cannot hide
updates for long. [The decision](adr/0002-registry-trust.md) explains the keys,
how to replace them, and what still works without a valid index.

Package authors do not sign anything. Releases from outside TeX Live are
reviewed changes to this repository. Before other people can publish directly,
releases need signatures of their own; release records and the `requires` list
leave room for them.

### Licenses

The registry keeps a copy of a file only when the license of every file in the
release allows anyone to pass it on. For all others it holds the address, the
checksum, and a description, and each user downloads the files from the author.
Such a package can become unavailable when the author removes it.

A package can run code: TeX macros are programs. The registry does not sandbox
them. That is the job of the tool that runs the engine.
