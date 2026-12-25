# 3. Let registry packages join a TeX Live database

Date: 2026-12-25. Status: accepted.

## Context

A registry snapshot contains the packages of one TeX Live date and those from
outside it. Tools such as texe and Citet already pin a TeX Live database by
digest, together with engines and formats that fit it. If a paper that needs one
conference style had to take everything from the registry, adding that style
would also exchange the whole distribution under the paper.

## Decision

When a TeX Live database is named, by option or in `pqty.toml`, it stays in
charge of the distribution. Packages selected from the registry are added to it:

- every snapshot is also published without TeX Live packages, as
  `<snapshot>.community.json.gz`. It is a few kilobytes;
- the lock is a `pqty.lock/v2` that pins both the database and the snapshot.
  Each package says which of the two it comes from;
- a project that selects nothing gets the same `pqty.lock/v1` as before.

Without a named database, a registry snapshot supplies everything, as before.
Without a registry option or a selected package, an installed TeX Live is used,
and the built-in registry only when there is none.

A package from outside TeX Live is still never used unless the project selects
it. `pqty lock` asks the registry only when a package is missing, to say which
`pqty add` command helps. Nothing else about the project is sent.

texe does select a package by itself when TeX stops at a missing file that the
built-in registry ships, tells the user, and records the exact release in
`texe.lock`. Its users expect a paper to build without setup. The built-in
registry makes that safe enough: every entry is reviewed, the index is signed,
and one file name belongs to one package. pqty itself also works with other
registries, for which none of this is known, so there the choice stays
explicit.

## Consequences

The combination of a database and a registry snapshot from different dates has
not been tested by the registry. The registry packages are few and load TeX
Live packages by name, so this is the situation their authors expect. A project
that wants the tested combination does not name a database.
