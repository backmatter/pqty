//! The index of a package set: all packages and fonts of one TeX Live date.
//!
//! The contents of the files are in parts, whose names are the SHA-256 of their
//! bytes. [`Index`] finds a file by its name, as Kpathsea does, and says where
//! it is and which package it belongs to. It borrows the bytes of the index and
//! reads nothing else, so it works in an engine without a disk or a network.
//!
//! Everybody who builds a paper needs the index first, so it is made to be small
//! when it is compressed. After [`MAGIC`] and the counts of [`Counts`], it has
//! these columns, one after the other. Numbers have their lowest byte first.
//!
//! 1. The SHA-256 of each part, so that a host finds them without a search.
//! 2. The number of files in each part, in 4 bytes.
//! 3. The size of each file, in the order in which the parts have them: sorted by
//!    their directories and then by their names. The first column has the lowest
//!    byte of all sizes, and the fourth one the highest.
//! 4. The number of the package of each file, in 2 bytes, in the same order.
//! 5. The number of the directory of each file, in 2 bytes, in the order of 6.
//! 6. The names of the files, in order, as a [list of texts](names).
//! 7. The directories, in order, as a list of texts.
//! 8. The names of the packages and their versions, as two lists of texts.
//!
//! Where a file is follows from the sizes of those before it.
#![no_std]
#![deny(missing_docs)]

extern crate alloc;

mod names;
mod write;

pub use write::{Entry, layout, order, split, write};

use alloc::string::String;
use alloc::vec::Vec;
use names::{Names, Text};

/// The first bytes of an index. The last one is the version of the format.
pub const MAGIC: [u8; 8] = *b"pqtyset\x01";

/// How much there is of everything, in 4 bytes each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Counts {
    files: usize,
    parts: usize,
    directories: usize,
    packages: usize,
}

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// The name in TeX Live or in the registry.
    pub name: String,
    /// The revision in TeX Live, or the version in the registry.
    pub version: String,
}

/// The index of a set.
#[derive(Debug, Clone)]
pub struct Index<'a> {
    names: Names<'a>,
    /// The directory of each file.
    homes: &'a [[u8; 2]],
    /// How many files the parts have before each file.
    ranks: Vec<u32>,
    /// The four columns with the sizes of the files, by their ranks.
    sizes: [&'a [u8]; 4],
    /// The package of each file, by its rank.
    owners: &'a [[u8; 2]],
    /// The rank of the first file of each part, and the number of files.
    firsts: Vec<u32>,
    sums: &'a [[u8; 32]],
    directories: Names<'a>,
    packages: Names<'a>,
    versions: Names<'a>,
}

/// Take a column with this many rows from the bytes.
fn column<'a, const SIZE: usize>(bytes: &mut &'a [u8], rows: usize) -> Option<&'a [[u8; SIZE]]> {
    let (column, rest) = bytes.split_at_checked(rows.checked_mul(SIZE)?)?;
    *bytes = rest;
    Some(column.as_chunks().0)
}

/// What the numbers before each one add up to, and at the end all of them.
fn totals(numbers: impl Iterator<Item = u32>) -> Option<Vec<u32>> {
    let mut totals = Vec::with_capacity(numbers.size_hint().0 + 1);
    let mut total = 0_u32;
    totals.push(total);
    for number in numbers {
        total = total.checked_add(number)?;
        totals.push(total);
    }
    Some(totals)
}

impl Counts {
    const SIZE: usize = 4 * 4;

    fn read(bytes: &mut &[u8]) -> Option<Self> {
        let numbers = column::<4>(bytes, 4)?;
        let number = |at: usize| u32::from_le_bytes(numbers[at]) as usize;
        Some(Self {
            files: number(0),
            parts: number(1),
            directories: number(2),
            packages: number(3),
        })
    }

    fn write(self) -> Option<[u8; Self::SIZE]> {
        let counts = [self.files, self.parts, self.directories, self.packages];
        let mut bytes = [0; Self::SIZE];
        for (place, count) in bytes.as_chunks_mut().0.iter_mut().zip(counts) {
            *place = u32::try_from(count).ok()?.to_le_bytes();
        }
        Some(bytes)
    }
}

impl<'a> Index<'a> {
    /// Read an index. There is none if the bytes are of another version of the
    /// format, or if there are too few or too many of them. This only looks at
    /// what it needs to find the files, so that an engine can do it every time
    /// it begins. Somebody who does not know the SHA-256 of the bytes calls
    /// [`is_sound`](Self::is_sound) too.
    #[must_use]
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        let rest = &mut bytes.strip_prefix(&MAGIC)?;
        let counts = Counts::read(rest)?;
        let sums = column(rest, counts.parts)?;
        let held = column(rest, counts.parts)?.iter();
        let firsts = totals(held.map(|count| u32::from_le_bytes(*count)))?;
        let mut sizes = [&[][..]; 4];
        for sizes in &mut sizes {
            *sizes = column::<1>(rest, counts.files)?.as_flattened();
        }
        let owners = column(rest, counts.files)?;
        let homes = column(rest, counts.files)?;
        let names = Names::read(rest, counts.files)?;
        let directories = Names::read(rest, counts.directories)?;
        let packages = Names::read(rest, counts.packages)?;
        let versions = Names::read(rest, counts.packages)?;
        if !rest.is_empty() || firsts.last().map(|all| *all as usize) != Some(counts.files) {
            return None;
        }
        Some(Self {
            names,
            homes,
            ranks: ranks(homes, counts.directories)?,
            sizes,
            owners,
            firsts,
            sums,
            directories,
            packages,
            versions,
        })
    }

    /// Whether everything is there that an entry points to, and in its order.
    #[must_use]
    pub fn is_sound(&self) -> bool {
        let has_package =
            |owner: &[u8; 2]| usize::from(u16::from_le_bytes(*owner)) < self.packages.len();
        let has_size = |part: &[u32]| {
            let mut files = part[0] as usize..part[1] as usize;
            files
                .try_fold(0_u32, |all, rank| {
                    all.checked_add(u32::try_from(self.size(rank)).ok()?)
                })
                .is_some()
        };
        self.names.are_sound(|one, next| one <= next)
            && self.directories.are_sound(|one, next| one < next)
            && self.packages.are_sound(|_, _| true)
            && self.versions.are_sound(|_, _| true)
            && self.owners.iter().all(has_package)
            && self.firsts.windows(2).all(has_size)
    }

    /// The number of files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.homes.len()
    }

    /// Whether the set has no files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.homes.is_empty()
    }

    fn directory(&self, file: usize) -> Text {
        let home = u16::from_le_bytes(self.homes[file]);
        self.directories.get(usize::from(home))
    }

    /// The path of a file below the root of a TeX tree.
    #[must_use]
    pub fn path(&self, file: usize) -> String {
        let mut path = String::from(self.directory(file).as_str());
        path.push_str(self.names.get(file).as_str());
        path
    }

    fn size(&self, rank: usize) -> usize {
        u32::from_le_bytes(self.sizes.map(|sizes| sizes[rank])) as usize
    }

    /// Where the contents of a file are.
    #[must_use]
    pub fn place(&self, file: usize) -> Place {
        let rank = self.ranks[file];
        let part = self.firsts.partition_point(|first| *first <= rank) - 1;
        let rank = rank as usize;
        let before = self.firsts[part] as usize..rank;
        Place {
            part,
            start: before.map(|rank| self.size(rank)).sum(),
            size: self.size(rank),
        }
    }

    /// The package that has a file.
    #[must_use]
    pub fn package(&self, file: usize) -> Package {
        let owner = u16::from_le_bytes(self.owners[self.ranks[file] as usize]);
        let owner = usize::from(owner);
        Package {
            name: self.packages.get(owner).as_str().into(),
            version: self.versions.get(owner).as_str().into(),
        }
    }

    /// The number of parts.
    #[must_use]
    pub fn parts(&self) -> usize {
        self.sums.len()
    }

    /// A part by its number.
    #[must_use]
    pub fn part(&self, part: usize) -> Option<Part> {
        let sha256 = *self.sums.get(part)?;
        let files = self.firsts[part] as usize..self.firsts[part + 1] as usize;
        Some(Part {
            size: files.map(|rank| self.size(rank)).sum(),
            sha256,
        })
    }

    /// The first file with a name below one of these directories, such as
    /// `tex/`. If the name has directories, the path of the file must end with
    /// them.
    #[must_use]
    pub fn find(&self, name: &[u8], roots: &[&str]) -> Option<usize> {
        let at = name.iter().rposition(|byte| *byte == b'/');
        let (wanted, name) = name.split_at(at.map_or(0, |at| at + 1));
        self.names.same(name).find(|file| {
            let directory = self.directory(*file);
            let directory = directory.as_str();
            let inner = roots.iter().find_map(|root| directory.strip_prefix(root));
            let rest = inner.and_then(|inner| inner.as_bytes().strip_suffix(wanted));
            rest.is_some_and(|rest| rest.is_empty() || rest.ends_with(b"/"))
        })
    }
}

/// How many files the parts have before each file. The files of a directory are
/// together there, and in the same order as here.
fn ranks(homes: &[[u8; 2]], directories: usize) -> Option<Vec<u32>> {
    let home = |home: &[u8; 2]| usize::from(u16::from_le_bytes(*home));
    let mut counts = alloc::vec![0_u32; directories];
    for directory in homes {
        *counts.get_mut(home(directory))? += 1;
    }
    let mut next = totals(counts.into_iter())?;
    let ranks = homes.iter().map(|directory| {
        let next = &mut next[home(directory)];
        *next += 1;
        *next - 1
    });
    Some(ranks.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::borrow::ToOwned as _;
    use alloc::format;

    /// In the order in which TeX prefers them.
    const PATHS: [&str; 6] = [
        "tex/later/a.sty",
        "tex/early/a.sty",
        "tex/early/b/c.sty",
        "tex/early/bb/c.sty",
        "fonts/a.sty",
        "tex/top.tex",
    ];

    fn example() -> Vec<u8> {
        let mut stored = PATHS;
        stored.sort_by_key(|path| split(path));
        let entries = PATHS.iter().enumerate().map(|(size, path)| {
            let rank = stored.iter().position(|one| one == path).unwrap();
            let before = &stored[rank / 4 * 4..rank];
            let size_of = |path: &str| PATHS.iter().position(|one| *one == path).unwrap();
            Entry {
                path: (*path).to_owned(),
                place: Place {
                    part: rank / 4,
                    start: before.iter().map(|one| size_of(one)).sum(),
                    size,
                },
                package: size / 3,
            }
        });
        let sums = [[1; 32], [2; 32]];
        let packages = [("one", "77"), ("two", "2025-01-02")];
        let packages = packages.map(|(name, version)| Package {
            name: name.to_owned(),
            version: version.to_owned(),
        });
        write(&Vec::from_iter(entries), &sums, &packages).unwrap()
    }

    #[test]
    fn a_file_has_the_first_path_with_its_name() {
        let bytes = example();
        let index = Index::new(&bytes).unwrap();
        assert!(index.is_sound());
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
            ("z.sty", ["tex/", "fonts/"], None),
            ("", ["tex/", "fonts/"], None),
        ] {
            let found = index.find(name.as_bytes(), &roots);
            assert_eq!(found.map(|file| index.place(file).size), path, "{name}");
            if let (Some(file), Some(path)) = (found, path) {
                assert_eq!(index.path(file), PATHS[path]);
            }
        }
    }

    #[test]
    fn a_file_knows_its_part_and_its_package() {
        let bytes = example();
        let index = Index::new(&bytes).unwrap();
        let find = |name: &str| index.find(name.as_bytes(), &["tex/", "fonts/"]).unwrap();
        // The parts have: fonts/a, tex/top, tex/early/a, tex/early/b/c | bb/c, later/a.
        let place = |part, start, size| Place { part, start, size };
        assert_eq!(index.place(find("top.tex")), place(0, 4, 5));
        assert_eq!(index.place(find("b/c.sty")), place(0, 10, 2));
        assert_eq!(index.place(find("later/a.sty")), place(1, 3, 0));
        let part = |size, byte| Part {
            size,
            sha256: [byte; 32],
        };
        let parts: Vec<_> = (0..index.parts()).map(|at| index.part(at)).collect();
        assert_eq!(parts, [Some(part(12, 1)), Some(part(3, 2))]);
        assert_eq!(index.part(2), None);
        let package = index.package(find("top.tex"));
        assert_eq!((&*package.name, &*package.version), ("two", "2025-01-02"));
        assert_eq!(index.package(find("later/a.sty")).name, "one");
    }

    #[test]
    fn every_file_of_a_large_set_is_found() {
        let mut paths: Vec<_> = (0..500)
            .map(|n| format!("tex/{}/{}.sty", n % 7, n / 3))
            .collect();
        paths.sort_by(|one, other| split(one).cmp(&split(other)));
        let entries = paths.iter().enumerate().map(|(rank, path)| Entry {
            path: path.clone(),
            place: Place {
                part: rank / 100,
                start: rank % 100 * 300,
                size: 300,
            },
            package: 0,
        });
        let package = Package {
            name: "one".to_owned(),
            version: "1".to_owned(),
        };
        let bytes = write(&Vec::from_iter(entries), &[[0; 32]; 5], &[package]).unwrap();
        let index = Index::new(&bytes).unwrap();
        assert!(index.is_sound());
        for (rank, path) in paths.iter().enumerate() {
            let name = path.strip_prefix("tex/").unwrap();
            let file = index.find(name.as_bytes(), &["tex/"]).unwrap();
            assert_eq!(index.path(file), *path);
            let place = index.place(file);
            assert_eq!(place.part * 100 + place.start / 300, rank);
        }
    }

    #[test]
    fn damaged_indexes_are_refused() {
        let bytes = example();
        let is_sound = |bytes: &[u8]| Index::new(bytes).is_some_and(|index| index.is_sound());
        for size in 0..bytes.len() {
            assert!(!is_sound(&bytes[..size]), "{size}");
        }
        assert!(is_sound(&bytes));
        assert!(!is_sound(&[&bytes[..], b"x"].concat()));
        for at in 0..bytes.len() {
            let mut other = bytes.clone();
            other[at] = 0xff;
            // It can be another index, but nobody falls over it.
            if let Some(index) = Index::new(&other) {
                let _ = index.is_sound();
                for file in 0..index.len() {
                    let _ = index.path(file);
                }
                let _ = index.find(b"a.sty", &["tex/"]);
            }
            assert!(at >= MAGIC.len() || !is_sound(&other), "{at}");
        }
        let homes = MAGIC.len() + Counts::SIZE + 2 * (32 + 4) + PATHS.len() * (4 + 2);
        let mut other = bytes.clone();
        other[homes] = 9;
        assert!(!is_sound(&other), "a directory that is not there");
    }
}
