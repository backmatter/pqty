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

The registry's packages join with `--snapshot DATE`: the current release of each, and
the files that only older releases have. A set is made to be passed on, so it has no
package whose license does not allow that, such as some conference styles. A consumer
that lacks a file can still ask pqty who has it, and select that package. If a set
and the registry have the same TeX Live date, the [registry
snapshot](registry-format.md) lists the license of every package in the set.

## One file for a release

A build that needs the whole set, such as that of an engine, gets it faster in one
archive. `set.json` and the index come first in it.

```sh
cargo xtask set archive ROOT SET.tar.zst
```

`cargo xtask set TEXLIVE-DATE REGISTRY-DATE` makes the set as well, in `target/sets`.
It needs `tar`, `zstd` and about 15 GB. The [releases](https://github.com/backmatter/pqty/releases)
have the file as `set-TEXLIVE-DATE.tar.zst`, under a tag of the same name.

## Index

Everybody who builds a paper needs the index first, so it is made to be small when
it is compressed: 1.3 MB for a whole TeX Live, of which 0.7 MB are the digests of the
parts. It has columns, one after the other, and nothing that follows from others.
All numbers are little-endian and unsigned.

| Column | Contents |
| --- | --- |
| Header | `pqtyset` and the version of the format, 1, in one byte; the numbers of files, parts, directories and packages in 32 bits each |
| Digests | for each part, its SHA-256 |
| Counts | for each part, the number of its files in 32 bits |
| Sizes | the size of each file in 32 bits: first the lowest bytes of all of them, and the highest ones last |
| Owners | for each file, the number of its package in 16 bits |
| Homes | for each file, the number of its directory in 16 bits |
| Names | the names of the files, as a list of texts |
| Directories | the directories, each with `/` at its end, as a list of texts |
| Packages | the names of the packages, as a list of texts, and then their versions |

**Two orders.** Names and homes are in the order of the bytes of the names. Of files
with the same name, those that LaTeX looks for come first: `tex/latex`,
`tex/generic` and so on, as `pqty_set::order` lists them. Sizes and owners are in the
order in which the parts have the files, by directory and then by name. The place of a
file there is the number of files in earlier directories, plus those in its own that
come before it. Its first byte is the sum of the sizes before it in its part.

**A list of texts** has for each text the number of bytes that it shares with the
beginning of the one before, then for each text the number of its other bytes, in 8
bits each, and then all of these other bytes. Each sixteenth text shares nothing, so
that a search can begin there. A text has up to 255 bytes.

A reader refuses an index with another version. It checks the index and each part
against their SHA-256 before use, and an index without a known SHA-256 with
`Index::is_sound`.
