# Package sets

A package set has all packages and fonts of one TeX Live date, in a form that a
TeX engine reads directly. [ADR 4](adr/0004-one-package-set.md) says why.

```sh
pqty set --remote YYYY-MM-DD --tlpdb-sha256 sha256:HEX --store STORE --output ROOT
```

```text
ROOT/set.json          the name of the index and the TeX Live date
ROOT/files/<sha256>    the index and the parts
```

The files never change, so a host can serve them with
`Cache-Control: public, max-age=31536000, immutable`, and sets of several dates
can share a directory. `set.json` is written last. Without it, the set is not
complete, and another run continues it.

## Contents

A set has every runtime file of TeX Live, without documentation, sources and
programs. If two packages have the same path, the first package by name counts.
Two files are made by pqty, as TeX Live's installer would make them for a full
installation: `tex/generic/config/language.dat` with all hyphenation patterns, and
`fonts/map/pdftex/updmap/pdftex.map` with the maps of all fonts. Their package is
`pqty-config`.

## Index

All numbers are little-endian and unsigned, and have 32 bits unless noted.

| Part | Contents |
| --- | --- |
| Header | `pqtyset` and the version of the format, 1, in one byte; the numbers of files, parts and packages |
| Names | for each file, where its name and its directory are in the text |
| Places | for each file, its part, the first byte there, and its size |
| Parts | for each part, its size and its SHA-256 |
| Packages | for each package, where its name and its version are in the text |
| Owners | for each file, the number of its package in 16 bits |
| Text | strings of up to 255 bytes with their length in one byte before them |

Files are in the order of the bytes of their names. Of files with the same name,
those that LaTeX looks for come first: `tex/latex`, `tex/generic` and so on, as
`pqty_set::order` lists them. A directory ends with `/`.

A reader refuses an index with another version, and one in which something points
outside of its table. It checks each part against its SHA-256 before use.
