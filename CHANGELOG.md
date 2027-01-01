# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.16](https://github.com/backmatter/pqty/compare/v0.1.15...v0.1.16) - 2027-01-01

### Fixed

- start on Windows without the C runtime of Microsoft ([#42](https://github.com/backmatter/pqty/pull/42))

## [0.1.15](https://github.com/backmatter/pqty/compare/v0.1.14...v0.1.15) - 2026-12-31

### Added

- [**breaking**] make one package set for every engine ([#40](https://github.com/backmatter/pqty/pull/40))

### Other

- hash a downloaded package list once ([#38](https://github.com/backmatter/pqty/pull/38))

## [0.1.14](https://github.com/backmatter/pqty/compare/v0.1.13...v0.1.14) - 2026-12-30

### Other

- read the package database once, and only when it is needed ([#36](https://github.com/backmatter/pqty/pull/36))

## [0.1.13](https://github.com/backmatter/pqty/compare/v0.1.12...v0.1.13) - 2026-12-28

### Added

- lock only what an engine with its own packages lacks ([#34](https://github.com/backmatter/pqty/pull/34))

## [0.1.12](https://github.com/backmatter/pqty/compare/v0.1.11...v0.1.12) - 2026-12-27

### Fixed

- *(cli)* do not show a class as a \usepackage in why
- *(cli)* find older files with capitals in their name
- *(cli)* refuse a sign inside a registry date
- *(lock)* keep the line of a missing bibliography style
- *(install)* count TeX Live containers in the plan of a mixed lock
- *(registry)* ignore files outside TEXMF when naming a language or map
- *(discovery)* find files whose name contains a dot
- *(discovery)* end a bare \input at a blank line
- *(discovery)* do not take a distant group as the argument of \begin
- *(discovery)* scan the branches of \IfFileExists
- *(cli)* refuse two TeX Live databases in one command
- *(cli)* let --tlpdb replace the registry of pqty.toml
- *(fetch)* ignore a leftover cache record when the metadata is gone
- *(package)* rebuild a prepared record that no longer validates
- *(install)* keep a healthy store manifest when the lock is wrong

### Other

- *(lock)* look up a request in the shared list
- *(store)* match runtime files with the resolver's rule
- *(store)* follow dependencies with the resolver's loop
- *(store)* publish objects through the function that hydration uses
- share one loopback server and one tar.xz fixture
- use tempfile for every temporary folder
- share the steps that many tests repeat
- make tests fail for the fault they describe
- *(source)* scan a root file one way with or without input roots
- *(artifact)* validate locks, traces and paths once
- describe the lock and environment types as they are
- apply the lint rules to xtask and drop repeated defaults
- *(xtask)* check runtime convergence once and share helpers
- *(browser)* corrupt a cached file without changing its size
- *(cli)* build a registry request once
- *(cli)* give each command handler its own arguments
- *(store)* remove the count of missing runfiles
- *(store)* build the request for a locked TeX Live registry once
- *(store)* drop HTTP checks that cannot trigger
- *(store)* require a container's checksum and size once
- *(store)* bound decompression with one writer
- *(registry)* use the shared error and digest helpers
- *(registry)* resolve the files of a language in one place
- *(registry)* index and match files in one place
- *(registry)* state the closure rules once
- *(registry)* pin the order of requests and dependents in a lock
- *(store)* recover missing and corrupt providers with one call
- *(store)* reuse the store's small helpers
- *(store)* drop the branch for providers that are already locked
- *(store)* plan container downloads in one place
- *(store)* export files outside the store with one function
- *(store)* verify objects through copy_object
- *(store)* check a package manifest against its lock in one place
- *(store)* unpack a provider in one place
- *(store)* build path errors with the shared constructor
- define the shared helpers once
- make checks and releases faster ([#31](https://github.com/backmatter/pqty/pull/31))
- *(fls)* find the deepest classification root directly

## [0.1.11](https://github.com/backmatter/pqty/compare/v0.1.10...v0.1.11) - 2026-12-25

### Added

- *(registry)* offer the TeX Live packages of 18 December 2026 ([#28](https://github.com/backmatter/pqty/pull/28))

## [0.1.10](https://github.com/backmatter/pqty/compare/v0.1.9...v0.1.10) - 2026-12-25

### Fixed

- *(registry)* add the 2027 styles and explain lost downloads ([#27](https://github.com/backmatter/pqty/pull/27))

### Other

- *(registry)* say that the recovery key has a backup ([#25](https://github.com/backmatter/pqty/pull/25))

## [0.1.9](https://github.com/backmatter/pqty/compare/v0.1.7...v0.1.9) - 2026-12-25

### Other

- *(store)* stop syncing every stored file to disk ([#22](https://github.com/backmatter/pqty/pull/22))
- update Cargo.lock dependencies

## [0.1.8](https://github.com/backmatter/pqty/compare/v0.1.7...v0.1.8) - 2026-12-25

### Added

- *(registry)* sign the registry and use it by default ([#20](https://github.com/backmatter/pqty/pull/20))

## [0.1.7](https://github.com/backmatter/pqty/compare/v0.1.6...v0.1.7) - 2026-12-25

### Added

- *(registry)* add a registry for packages outside TeX Live ([#18](https://github.com/backmatter/pqty/pull/18))

### Other

- *(profile)* build dev and test profiles with line tables only ([#17](https://github.com/backmatter/pqty/pull/17))

## [0.1.6](https://github.com/backmatter/pqty/compare/v0.1.5...v0.1.6) - 2026-12-04

### Fixed

- *(fetch)* wait a minute for a slow package host and retry registry metadata
- *(lock)* keep package requests no provider ships when refreshing a lock ([#13](https://github.com/backmatter/pqty/pull/13))
- *(lock)* keep packages no provider ships as unresolved instead of refusing ([#12](https://github.com/backmatter/pqty/pull/12))
- *(discovery)* find project files ignoring ASCII case after an exact miss ([#11](https://github.com/backmatter/pqty/pull/11))
- *(fetch)* retry transient container download failures ([#9](https://github.com/backmatter/pqty/pull/9))
- *(discovery)* resolve package graphics and preserve locked languages ([#8](https://github.com/backmatter/pqty/pull/8))

### Other

- *(store)* reuse a provider already unpacked into the store
- *(readme)* verify release archives against the published SHA256SUMS ([#14](https://github.com/backmatter/pqty/pull/14))
- *(deps)* update rustix and url for RUSTSEC-2026-0486 and RUSTSEC-2026-0592 ([#15](https://github.com/backmatter/pqty/pull/15))

## [0.1.5](https://github.com/backmatter/pqty/compare/v0.1.4...v0.1.5) - 2026-11-04

### Fixed

- *(browser)* remove OPFS entries for failed downloads

### Other

- drop the release dispatch to texe
- run the checks on every PR without a scope job
- restore release-plz and its version-only CI reuse
- move browser checks to Vite+ and pnpm, drop release-plz
- *(bundle)* reject crafted bundles before publication
- correct the 0.1.3 changelog and document bundle import trust
- move to Rust 1.99.1 and the newest crates
- *(pqty)* verify browser integrity and persistent offline storage

## [0.1.4](https://github.com/backmatter/pqty/compare/v0.1.3...v0.1.4) - 2026-11-02

### Changed

- Exclude reserved TeX Live distribution metadata from package-file ownership;
  source-image and generated-file records have no installable containers.
- Consolidate all capabilities into `pqty.capabilities/v1`; remove intermediate
  v2/v3 selectors. Consumers must accept the documented v1 capability fields.

### Added

- Add standalone serial `mirror` publication of all runtime providers, with
  verified resumable public objects and a completion catalog published last.
- Prepare and cache standalone `pqty.package/v1` manifests without project
  sources or TEXMF installations. Resolve unique filenames and export verified
  individual files for immutable hosting.
- Add a standalone browser-worker adapter using streaming verification and
  native OPFS persistence, with direct reads into WASM memory and no whole-file
  JavaScript byte buffers or compatibility storage branches.
- Export snapshot-bound runtime filename ownership for stateless host lookups.

## [0.1.3](https://github.com/backmatter/pqty/compare/v0.1.2...v0.1.3) - 2026-11-02

### Fixed

- Reuse the HTTP agent's connection pool across package and metadata fetches.
- Retain verified runtime indexes and compact parsed requests only within a
  hydration operation, rechecking resolution as new providers are added.
- Own temporary files and bundle staging with `tempfile` so ordinary errors and
  unwinding clean them up automatically. Keep atomic artifact replacement,
  competing-writer checks, existing permissions, and persistent recovery data.
- Delegate transfer buffering to standard I/O for package ingestion, download,
  verification, and export. Callers and pqty implementation code no longer tune
  transfer buffer sizes; artifact limits remain enforced.
- Preserve declared TEXMF data dependencies across `Package`, `TLCore`, and
  `ConTeXt` categories, including script and configuration data. Keep platform
  binaries and distribution-root installer helpers outside file ownership lookup.
- Resolve unique literal `\input` requests after project lookup, follow bare
  literal inputs in package files, and refresh closures when input targets or
  declared data dependencies change. Preserve existing v1 artifact formats.
- Scan legacy text bytes without changing source digests or rewriting files;
  dependency arguments still require valid UTF-8.

### Added

- Export and import portable package bundles.
- Stream provider ingestion, locked recovery, and bundle object publication
  through bounded buffers instead of retaining complete provider contents.
- Export one verified locked file offline through `file`, `copy_verified_file`,
  and atomic `export_file`, without a TEXMF tree or private store paths.
- Preserve typed Map/MixedMap/KanjiMap declarations and profile templates in
  `pqty.font-maps/v1`, exposed by `font-maps` and `font_map_manifest`.
  The Rust API adds the required `IndexPackage.font_map_declarations` field.
- Resolve explicit language names and aliases from TeX Live `AddHyphen`
  declarations, retaining loaders, patterns, exceptions, minima, and attributes.
  `lock --require-language`, `require --language`, and `languages` use exact
  snapshot-bound package ownership and preserve the existing v1 lock format.
- Export verified per-file hashes and sizes with `files` and
  `export_file_manifest`, without materializing another TEXMF tree or exposing
  private store paths. Add closed `pqty.files/v1` and `pqty.languages/v1` schemas.
  The Rust API adds the required `IndexPackage.hyphenation` field.
- Advertise these interfaces through capabilities; 0.1.4 folded the interim
  capability selectors into `pqty.capabilities/v1`.

### Other

- Reuse checked source for version-only releases.
- Streaming and reuse changes are functionally tested; this release makes no
  quantified speed or memory-reduction claims.

## [0.1.2](https://github.com/backmatter/pqty/compare/v0.1.1...v0.1.2) - 2026-10-28

### Fixed

- flush transaction ownership through its writable handle
- pass Windows transaction lint and update TLS dependencies
- reuse and coordinate package installations safely

### Other

- verify native handoff access before publishing releases
- hand published pqty releases to texe suite validation

## [0.1.1](https://github.com/backmatter/pqty/compare/v0.1.0...v0.1.1) - 2026-09-08

### Fixed

- qualify package reuse and command suite contracts ([#2](https://github.com/backmatter/pqty/pull/2))

### Added

- `pqty env --output <PATH>` atomically exports an environment without shell
  redirection and preserves the previous output when export fails.

### Fixed

- Reuse local package closures after validating registry identity, source
  requirements, store manifests, and installed package contents.
- Inspect each installed directory once per registry load, with bounded memory
  and file-lookup fallback for directories that cannot be listed.
- Bound pqty-fls recorder and environment reads to 64 MiB, rejecting oversized
  or non-UTF-8 inputs before replacing a trace.
