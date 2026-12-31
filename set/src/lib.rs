//! The index of a package set: all packages and fonts of one TeX Live date.
//!
//! The contents of the files are in parts, whose names are the SHA-256 of their
//! bytes. [`Index`] finds a file by its name, as Kpathsea does, and says where
//! it is and which package it belongs to. It borrows the bytes of the index and
//! reads nothing else, so it works in an engine without a disk or a network.
#![no_std]
#![deny(missing_docs)]

extern crate alloc;

mod write;

pub use write::{Entry, layout, order, write};

use alloc::string::String;
use core::cmp::Ordering;

/// The first bytes of an index. The last one is the version of the format.
pub const MAGIC: [u8; 8] = *b"pqtyset\x01";
/// The magic bytes and the numbers of files, parts and packages.
const HEADER: usize = 8 + 3 * 4;

type Number = [u8; 4];
/// Where the name and the directory are in the text.
type Name = [Number; 2];
/// The part that has the contents, where they begin in it, and their size.
type Location = [Number; 3];
/// The size of a part and its SHA-256.
type Sum = [Number; 9];
/// Where the name and the version are in the text.
type Origin = [Number; 2];

/// Where the contents of a file are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// The number of the part.
    pub part: usize,
    /// The first byte in the part.
    pub start: usize,
    /// The number of bytes.
    pub size: usize,
}

/// Some files of a set, stored together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    /// The number of bytes.
    pub size: usize,
    /// The SHA-256 of the bytes, which is also the name of the part.
    pub sha256: [u8; 32],
}

/// The origin of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Package<'a> {
    /// The name in TeX Live or in the registry.
    pub name: &'a str,
    /// The revision in TeX Live, or the version in the registry.
    pub version: &'a str,
}

/// The index of a set.
#[derive(Debug, Clone, Copy)]
pub struct Index<'a> {
    names: &'a [Name],
    places: &'a [Location],
    owners: &'a [[u8; 2]],
    parts: &'a [Sum],
    packages: &'a [Origin],
    text: &'a [u8],
}

fn number(bytes: Number) -> usize {
    u32::from_le_bytes(bytes) as usize
}

/// A table with this many rows, and what is behind it.
fn table<const FIELDS: usize>(bytes: &[u8], rows: usize) -> Option<(&[[Number; FIELDS]], &[u8])> {
    let size = rows.checked_mul(FIELDS * size_of::<Number>())?;
    let (table, rest) = bytes.split_at_checked(size)?;
    Some((table.as_chunks().0.as_chunks().0, rest))
}

impl<'a> Index<'a> {
    /// Read an index. There is none if the bytes are of another version of the
    /// format or end too early. This only looks at the sizes of the tables, so
    /// that an engine can do it every time it begins. Somebody who does not
    /// know the SHA-256 of the bytes calls [`is_sound`](Self::is_sound) too.
    #[must_use]
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        let (header, rest) = bytes.split_at_checked(HEADER)?;
        let counts = header.strip_prefix(&MAGIC)?;
        let &[files, parts, packages] = counts.as_chunks().0 else {
            return None;
        };
        let (names, rest) = table(rest, number(files))?;
        let (places, rest) = table(rest, number(files))?;
        let (parts, rest) = table(rest, number(parts))?;
        let (packages, rest) = table(rest, number(packages))?;
        let (owners, text) = rest.split_at_checked(number(files).checked_mul(2)?)?;
        Some(Self {
            names,
            places,
            owners: owners.as_chunks().0,
            parts,
            packages,
            text,
        })
    }

    /// Whether everything that an entry points to is there.
    #[must_use]
    pub fn is_sound(&self) -> bool {
        let has_text = |rows: &[[Number; 2]]| {
            let mut texts = rows.iter().flatten();
            texts.all(|start| self.text_at(*start).is_some())
        };
        let is_placed = |place: &Location| {
            let [part, start, size] = place.map(number);
            let part = self.parts.get(part).map(|part| number(part[0]));
            part.is_some_and(|all| start.checked_add(size).is_some_and(|end| end <= all))
        };
        let has_owner =
            |owner: &[u8; 2]| usize::from(u16::from_le_bytes(*owner)) < self.packages.len();
        has_text(self.names)
            && has_text(self.packages)
            && self.places.iter().all(is_placed)
            && self.owners.iter().all(has_owner)
    }

    /// A text of up to 255 bytes with its length before it.
    fn text_at(&self, start: Number) -> Option<&'a str> {
        let (size, rest) = self.text.get(number(start)..)?.split_first()?;
        core::str::from_utf8(rest.get(..usize::from(*size))?).ok()
    }

    fn text(&self, start: Number) -> &'a str {
        self.text_at(start).unwrap_or_default()
    }

    /// The number of files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether the set has no files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The path of a file below the root of a TeX tree.
    #[must_use]
    pub fn path(&self, file: usize) -> String {
        let [name, directory] = self.names[file];
        [self.text(directory), self.text(name)].concat()
    }

    /// Where the contents of a file are.
    #[must_use]
    pub fn place(&self, file: usize) -> Place {
        let [part, start, size] = self.places[file].map(number);
        Place { part, start, size }
    }

    /// The package that has a file.
    #[must_use]
    pub fn package(&self, file: usize) -> Package<'a> {
        let owner = u16::from_le_bytes(self.owners[file]);
        let [name, version] = self.packages[usize::from(owner)].map(|start| self.text(start));
        Package { name, version }
    }

    /// The number of parts.
    #[must_use]
    pub fn parts(&self) -> usize {
        self.parts.len()
    }

    /// A part by its number.
    #[must_use]
    pub fn part(&self, part: usize) -> Option<Part> {
        let (size, sum) = self.parts.get(part)?.split_first()?;
        Some(Part {
            size: number(*size),
            sha256: sum.as_flattened().try_into().ok()?,
        })
    }

    /// The first file with a name below one of these directories, such as
    /// `tex/`. If the name has directories, the path of the file must end with
    /// them.
    #[must_use]
    pub fn find(&self, name: &[u8], roots: &[&str]) -> Option<usize> {
        let at = name.iter().rposition(|byte| *byte == b'/');
        let (wanted, name) = name.split_at(at.map_or(0, |at| at + 1));
        let compare = |file: &Name| self.text(file[0]).as_bytes().cmp(name);
        let first = self.names.partition_point(|file| compare(file).is_lt());
        let same = self.names[first..].iter();
        let mut same = same.take_while(|file| compare(file) == Ordering::Equal);
        let found = same.position(|file| {
            let directory = self.text(file[1]);
            let inner = roots.iter().find_map(|root| directory.strip_prefix(root));
            let rest = inner.and_then(|inner| inner.as_bytes().strip_suffix(wanted));
            rest.is_some_and(|rest| rest.is_empty() || rest.ends_with(b"/"))
        });
        Some(first + found?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::borrow::ToOwned as _;
    use alloc::vec::Vec;

    const PATHS: [&str; 6] = [
        "tex/later/a.sty",
        "tex/early/a.sty",
        "tex/early/b/c.sty",
        "tex/early/bb/c.sty",
        "fonts/a.sty",
        "tex/top.tex",
    ];

    fn example() -> Vec<u8> {
        let entries = PATHS.iter().enumerate().map(|(start, path)| Entry {
            path: (*path).to_owned(),
            place: Place {
                part: start % 2,
                start,
                size: 7,
            },
            package: start / 3,
        });
        let part = |size, byte| Part {
            size,
            sha256: [byte; 32],
        };
        let packages = [("one", "77"), ("two", "2025-01-02")];
        let packages = packages.map(|(name, version)| Package { name, version });
        write(
            &Vec::from_iter(entries),
            &[part(20, 1), part(30, 2)],
            &packages,
        )
        .unwrap()
    }

    #[test]
    fn a_file_has_the_first_path_with_its_name() {
        let bytes = example();
        let index = Index::new(&bytes).unwrap();
        assert_eq!(index.len(), PATHS.len());
        for (name, roots, path) in [
            ("a.sty", ["tex/", "fonts/"], Some(0)),
            ("a.sty", ["fonts/", "bibtex/"], Some(4)),
            ("early/a.sty", ["tex/", "fonts/"], Some(1)),
            ("c.sty", ["tex/", "fonts/"], Some(2)),
            ("bb/c.sty", ["tex/", "fonts/"], Some(3)),
            ("early/bb/c.sty", ["tex/", "fonts/"], Some(3)),
            ("top.tex", ["tex/", "fonts/"], Some(5)),
            ("rly/a.sty", ["tex/", "fonts/"], None),
            ("tex/early/a.sty", ["tex/", "fonts/"], None),
            ("/a.sty", ["tex/", "fonts/"], None),
            ("a.sty/", ["tex/", "fonts/"], None),
            ("a.st", ["tex/", "fonts/"], None),
            ("", ["tex/", "fonts/"], None),
        ] {
            let found = index.find(name.as_bytes(), &roots);
            assert_eq!(found.map(|file| index.place(file).start), path, "{name}");
            if let (Some(file), Some(path)) = (found, path) {
                assert_eq!(index.path(file), PATHS[path]);
            }
        }
    }

    #[test]
    fn a_file_knows_its_part_and_its_package() {
        let bytes = example();
        let index = Index::new(&bytes).unwrap();
        let top = index.find(b"top.tex", &["tex/"]).unwrap();
        assert_eq!(index.part(index.place(top).part).unwrap().sha256, [2; 32]);
        assert_eq!((index.parts(), index.part(2)), (2, None));
        let package = index.package(top);
        assert_eq!((package.name, package.version), ("two", "2025-01-02"));
        let first = index.find(b"later/a.sty", &["tex/"]).unwrap();
        assert_eq!(index.package(first).name, "one");
    }

    #[test]
    fn damaged_indexes_are_refused() {
        let bytes = example();
        let is_sound = |bytes: &[u8]| Index::new(bytes).is_some_and(|index| index.is_sound());
        for size in 0..bytes.len() {
            assert!(!is_sound(&bytes[..size]), "{size}");
        }
        assert!(is_sound(&bytes));
        let mut other = bytes.clone();
        other[7] = 2;
        assert!(!is_sound(&other), "another version");
        // The part, start and size of the first file.
        let places = HEADER + PATHS.len() * size_of::<Name>();
        for at in [places, places + 4, places + 8] {
            let mut other = bytes.clone();
            other[at..at + 4].fill(0xff);
            assert!(!is_sound(&other), "{at}");
        }
    }
}
