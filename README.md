# pqty

`pqty` discovers the TeX Live packages used by a LaTeX project, locks their
exact files, and installs those files into a package tree that a TeX renderer
can use reproducibly.

Use [texe](https://github.com/backmatter/texe) to build a paper and produce a
PDF. Its release bundles pqty and pqty-fls alongside the managed TeX engine.
Use pqty directly to integrate package management into a renderer, editor, or
CI service.

## Install standalone pqty

For standalone use, download the archive for your platform from
[GitHub Releases](https://github.com/backmatter/pqty/releases):

1. Download the `.tar.gz` or `.zip` archive for your platform and the release's
   `SHA256SUMS` file, which lists the SHA-256 of every archive.
2. Verify the archive against `SHA256SUMS`.
3. Extract it and place its directory, or the executables, on your `PATH`.
4. Run `pqty --version`.

The archive includes `pqty` and `pqty-fls`, the adapter for TeX `.fls`
recorder files.

On Linux, run this in the directory containing the downloaded files. It checks
the archive you downloaded and skips the ones you did not:

```sh
sha256sum -c --ignore-missing SHA256SUMS
```

On macOS:

```sh
shasum -a 256 --ignore-missing -c SHA256SUMS
```

Both print `<archive>: OK` when the archive matches.

On Windows, the two lines printed by this must show the same hash:

```powershell
$archive = Get-ChildItem .\pqty-*.zip | Select-Object -First 1
(Get-FileHash $archive.FullName -Algorithm SHA256).Hash.ToLower()
Select-String -Path .\SHA256SUMS -Pattern $archive.Name -SimpleMatch
```

To build from source instead, install Git and Rust, then run:

```sh
git clone https://github.com/backmatter/pqty.git
cd pqty
cargo install --path .
```

Install the optional recorder adapter with:

```sh
cargo install --path adapters/fls
```

The repository pins its minimum supported toolchain in
`rust-toolchain.toml`.

## Quick start

Save this as `main.tex`:

```tex
\documentclass{article}
\usepackage{amsmath}
\begin{document}
\[
  E = mc^2
\]
\end{document}
```

Create an exact lock using an immutable TeX Live snapshot:

```sh
pqty lock main.tex --remote 2026-07-26 -o pqty.lock
```

Install the locked packages and emit the environment description:

```sh
pqty install --lock pqty.lock -d .pqty/texmf
pqty env --lock pqty.lock --output pqty.env.json
```

Commit `pqty.lock`, which records the snapshot, packages, files, and integrity
data. The generated `.pqty/texmf` tree contains the installed package files;
`pqty.env.json` describes the environment and its cache fingerprint. Configure
your renderer to search this tree before fallback package roots.

Inspect what pqty discovered without changing the project:

```sh
pqty scan main.tex
pqty explain main.tex
pqty tree main.tex --remote 2026-07-26
pqty why main.tex amsmath --remote 2026-07-26
```

When the entry file is nested below the project root, declare the root:

```sh
pqty --project-root /work/project lock paper/main.tex --remote 2026-07-26 -o pqty.lock
```

Repeatable `--input-root` values add confined, project-owned search
directories. Files resolved through them enter the source digest set.

See the [complete CLI reference](docs/cli.md) or run
`pqty <command> --help`.

For complete static publication, `pqty mirror` prepares every runtime provider
serially and publishes a completion catalog only after verifying all public
objects. Hosts can then serve the catalog read-only without request-time
downloads or package processes.

For lazy browser package loading, a host can prepare packages without project
sources and publish verified files from a shared server cache. The small
browser adapter persists only requested files using native browser storage.
See [package serving](docs/package-serving.md).

## Packages from outside TeX Live

TeX Live does not ship most conference and thesis styles. The
[pqty registry](docs/registry-format.md) has them:

```sh
pqty add neurips@2025
pqty lock main.tex
```

`pqty.toml` records the choice, and the lock records the exact download. pqty
suggests such a package when a document needs one but never adds it by itself.
The registry index is signed; pqty refuses one that is changed or outdated.

A package you need is missing? [Add it](docs/adding-a-package.md) with a pull
request.

## Snapshots and offline use

Remote resolution accepts:

- `--remote latest` for the rolling TeX Live registry;
- `--remote YYYY-MM-DD` for an immutable dated snapshot;
- `--tlpdb-url <URL>` for an expert custom source.

Use a dated snapshot for reproducible environments. The lock records the
registry origin, metadata digest, container integrity, provider manifests, and
runtime-file index.

`--offline` is strict. It accepts cached dated metadata and content or an
already complete exact lock. `--remote latest --offline` is rejected. A local
TeX Live database remains available through `--tlpdb <path>`.

Project defaults may be recorded in `pqty.toml`; see the
[configuration reference](docs/cli.md#configuration-file). Process integrations
should pass `--no-config` and explicit project, registry, and store choices so
ambient configuration cannot alter a build.

## Renderer integration

pqty manages packages; the caller owns the engine, build passes, and PDF output.
A renderer or build system:

1. negotiates schemas with `pqty --no-config capabilities`;
2. creates or updates an exact lock;
3. installs its TEXMF tree;
4. reads `pqty.env/v1` and includes its fingerprint in cache keys;
5. mounts the tree ahead of package fallback roots.

Static scanning cannot see every filename assembled by macros or selected at
runtime. An integration can emit `pqty.trace/v1` and use
[`check-trace` or `converge`](docs/cli.md#runtime-observation-commands) to
reconcile or extend the lock. Convergence returns `stable`, `changed`, or
`unresolved`; the caller must bound the render-and-converge loop.

Integrations can request the negotiated
[JSON Lines progress stream](docs/progress-schema.md) on stderr without
changing artifact JSON on stdout or the environment fingerprint.
[`pqty-fls`](https://github.com/backmatter/pqty/blob/main/adapters/fls/README.md)
converts `.fls` recorder output from kpathsea-based engines into the common
trace format.

Hosts can explicitly require complete language data with `--require-language`
or `require --language`, query snapshot-bound declarations with `languages`,
export verified file hashes and sizes with `files`, and copy one locked file
with `file`. Typed font-map declarations and profile templates are available
through `font-maps`. See the
[language and lazy-input guide](docs/lazy-inputs.md) for compatibility negotiation
and offline browser-consumer contracts. Engines still activate and validate
patterns; hosts still provide the file transport and cache.

## Safety and limits

Registry data, archives, locks, and traces are treated as untrusted input.
pqty validates paths, identifiers, ownership, digests, sizes, redirects, and
archive expansion before publishing content. The index of the pqty registry is
signed. TeX Live metadata is protected by HTTPS, and by its digest once a lock
or the caller records that; pqty does not verify TeX Live's own signatures.

Store objects are immutable and corrupt content is quarantined. TEXMF
replacement accepts a new or empty destination or a tree carrying pqty's
ownership marker. OS file locks serialize writers to each destination and shared
store. Locks sleep while contended and release when their process exits. Unchanged
environments retain their files and generated `ls-R` database after integrity
checks against the exact lock. Valid copied environments need neither the shared
cache nor network access to be reused. Missing, altered, or extra package files
cause a complete replacement.
Copy is the supported installation mode.

Installations reserve a sibling `.<destination>.pqty-install` directory for their
persistent lock and temporary work. Interrupted replacements recover the previous
tree on the next installation. Keep this directory private to pqty and do not
remove its lock while processes may be running. Changed environments use a
recoverable two-step directory replacement, not an atomic snapshot for arbitrary
readers. Consumers must coordinate builds or tolerate files disappearing during
updates. Successful installation does not claim power-loss durability on every
filesystem.

Current limits:

- scanning is conservative rather than a TeX interpreter;
- registry backends are TeX Live `tlpdb` and the pqty registry format;
- environment fingerprints cover packages, not engine binaries, formats,
  external tools, or system fonts;
- lock and trace JSON inputs are limited to 64 MiB;
- symlink and hardlink installations are experimental.

## Reference

- [Architecture](docs/architecture.md)
- [Complete CLI and configuration reference](docs/cli.md)
- [Rust API overview](docs/rust-api.md)
- [Registry format](docs/registry-format.md) and
  [how to add a package](docs/adding-a-package.md)
- [Decisions](docs/adr/)
- [Lock format](docs/lockfile-schema.md)
- [Environment format](docs/environment-schema.md)
- [Trace format](docs/trace-schema.md)
- [Runtime convergence](docs/convergence.md)
- [Progress stream](docs/progress-schema.md)
- [Machine-readable schemas](schemas/)

Artifact Protocol v1 covers `pqty.lock/v1`, `pqty.env/v1`, `pqty.trace/v1`,
`pqty.trace-report/v1`, `pqty.convergence-report/v1`, and
`pqty.progress/v1`. A binary that advertises these v1 schemas retains read
compatibility for their valid artifacts; integrations should still negotiate
capabilities. `pqty.lock/v2` and `pqty.env/v2` are produced only with a pqty
registry.

## Help and contributing

For a bug or unclear behavior, open a
[GitHub issue](https://github.com/backmatter/pqty/issues) with the pqty
version, platform, command, complete error, and smallest source file that
reproduces it. See [CONTRIBUTING.md](CONTRIBUTING.md) before sending a change.

Report vulnerabilities privately as described in
[SECURITY.md](SECURITY.md).

## License

pqty and pqty-fls are available under the [MIT License](LICENSE).
