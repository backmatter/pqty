# 4. One package set for every engine and host

Date: 2026-12-31. Status: accepted.

## Context

Papers get their packages in four ways today:

- Shipout brings a selection of TeX Live, which its own scripts choose, pin and
  pack;
- texe asks pqty for what Shipout lacks, from another TeX Live date;
- citet.eu publishes a mirror of that other date, for the same purpose in a
  browser;
- the web app has a list of the registry's packages.

Each way finds files by its own rules. A paper can mix two dates of TeX Live,
its lock does not name what Shipout brought, and a file that two of them have
can still be looked for in the network. That happened to every BibTeX style.

## Decision

pqty owns all packages and fonts. It makes one **package set** from one TeX Live
date and one registry snapshot, and everything reads that set.

- **Contents.** All runtime files of TeX Live, about 4.3 GB, and the releases of
  the registry that everybody may pass on. There is no selection by size or by
  name, so nothing asks a network for a file that a package of that date has. The
  only others are in the registry: styles without a license to pass them on, and
  newer ones. pqty names their package for a missing file, and the lock selects it.
- **Form.** An index, and parts with the SHA-256 of their contents as names. The
  index has the name, directory, place and package of every file. A part has the
  files of one directory or a few, so that a paper needs few requests.
- **Identity.** The SHA-256 of the index fixes every byte of every package. A
  lock names it, so it does not need to list the packages of the set.
- **Configuration.** pqty also writes what TeX Live's installer would:
  `language.dat` and `pdftex.map`, from the declarations of all packages.
- **Code.** The crate `pqty-set` reads and writes the format. It has no
  dependencies, so that an engine can use it as WebAssembly.

An engine has no packages. It is built for one set, because a format contains
the LaTeX of its date, and it says which one. A release of an engine has what it
made from the set, such as formats, but not the set.

A package that a project selects itself, in another version for example, still
comes through `pqty.lock` and goes before the set.

This is not how npm and Cargo work, which solve for a version of each package.
LaTeX packages do not say which versions of others they work with, and are only
tried with those of the same day. Their declared dependencies are not complete
either: TeX asks for a file by its name when it comes to it. So all packages of a
day belong together, as in Debian's snapshots, Nixpkgs and Stackage, and the index
has every file.

## Consequences

- An engine release no longer contains gigabytes of packages. A set is published
  once per date, and not again for every version of an engine.
- `pqty lock --set` replaces `--provided`. Optional trace inputs and `pqty mirror`
  lose their only users and are removed.
- Shipout alone has no packages. It runs through texe, or with an installed
  TeX Live.
- Engines from TeX Live, such as pdfLaTeX, take their packages from the same set,
  so their binaries have to be of its date.
- A new date needs a new release of the engine and of texe, as before.
