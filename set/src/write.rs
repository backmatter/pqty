//! What makes a set.
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use super::{Counts, MAGIC, Package, Place, names};

/// A part that is larger than this has only one file.
const LARGE: usize = 128 << 10;
/// A part that has reached this size ends with its directory.
const ENOUGH: usize = LARGE / 4;

/// Where TeX looks first. Of files with the same name, the one in the first of
/// these counts, and one that is in none of them comes last.
const PLACES: [&str; 20] = [
    "tex/latex/",
    "tex/generic/",
    "tex/xelatex/",
    "tex/xetex/",
    "tex/plain/",
    "fonts/tfm/",
    "fonts/vf/",
    "fonts/type1/",
    "fonts/enc/",
    "fonts/map/dvips/",
    "fonts/map/pdftex/",
    "fonts/map/fontname/",
    "fonts/misc/xetex/",
    "fonts/opentype/",
    "fonts/truetype/",
    "fonts/source/",
    "metafont/",
    "dvips/",
    "bibtex/",
    "makeindex/",
];

/// A file for the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The path below the root of a TeX tree.
    pub path: String,
    /// Where its contents are.
    pub place: Place,
    /// The number of its package.
    pub package: usize,
}

/// The order of the files with the same name.
#[must_use]
pub fn order(path: &str) -> (usize, &str) {
    let place = PLACES.iter().position(|place| path.starts_with(place));
    (place.unwrap_or(PLACES.len()), path)
}

/// The directory of a path and the name in it. The parts of a set have its files
/// in the order of these two.
#[must_use]
pub fn split(path: &str) -> (&str, &str) {
    path.split_at(path.rfind('/').map_or(0, |at| at + 1))
}

/// Divide files, with their paths and sizes, into parts. They must have the order
/// of [`split`]. So the files of a package stay together, and a part whose files
/// have not changed since the last set is still the same.
#[must_use]
pub fn layout(files: &[(String, usize)]) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (at, (path, more)) in files.iter().enumerate() {
        let turns = at > start && split(path).0 != split(&files[at - 1].0).0;
        if at > start && (size + more > LARGE || (turns && size >= ENOUGH)) {
            parts.push(start..at);
            (start, size) = (at, 0);
        }
        size += more;
    }
    if start < files.len() {
        parts.push(start..files.len());
    }
    parts
}

/// Write the index of these files, whose parts have these SHA-256. Of files with
/// the same name, the first one here is the one that
/// [`find`](super::Index::find) returns. There is no index if a name has more
/// than 255 bytes, if something is too large for the format, or if the files are
/// not in the parts one after the other in the order of [`split`].
#[must_use]
pub fn write(files: &[Entry], parts: &[[u8; 32]], packages: &[Package]) -> Option<Vec<u8>> {
    let mut stored: Vec<_> = files.iter().collect();
    stored.sort_by_key(|file| split(&file.path));
    let held = held(&stored, parts.len())?;
    let directories: BTreeSet<_> = files.iter().map(|file| split(&file.path).0).collect();
    let directories = Vec::from_iter(directories);
    let mut named: Vec<_> = files.iter().map(|file| split(&file.path)).collect();
    named.sort_by_key(|(_, name)| *name);

    let mut bytes = Vec::new();
    bytes.extend(MAGIC);
    bytes.extend(
        Counts {
            files: files.len(),
            parts: parts.len(),
            directories: directories.len(),
            packages: packages.len(),
        }
        .write()?,
    );
    bytes.extend(parts.as_flattened());
    bytes.extend(held.into_iter().flat_map(u32::to_le_bytes));
    let sizes = stored.iter().map(|file| {
        let size = u32::try_from(file.place.size).ok()?;
        Some(size.to_le_bytes())
    });
    let sizes = sizes.collect::<Option<Vec<_>>>()?;
    for column in 0..4 {
        bytes.extend(sizes.iter().map(|size| size[column]));
    }
    for file in stored {
        let owner = u16::try_from(file.package).ok()?;
        bytes.extend((file.package < packages.len()).then(|| owner.to_le_bytes())?);
    }
    for (directory, _) in &named {
        let home = directories.binary_search(directory).ok()?;
        bytes.extend(u16::try_from(home).ok()?.to_le_bytes());
    }
    names::write(named.iter().map(|(_, name)| *name), &mut bytes)?;
    names::write(directories.into_iter(), &mut bytes)?;
    names::write(packages.iter().map(|one| &*one.name), &mut bytes)?;
    names::write(packages.iter().map(|one| &*one.version), &mut bytes)?;
    Some(bytes)
}

/// The number of files in each part, if they are there one after the other.
fn held(stored: &[&Entry], parts: usize) -> Option<Vec<u32>> {
    let mut held = alloc::vec![0; parts];
    let mut end = Place {
        part: 0,
        start: 0,
        size: 0,
    };
    for file in stored {
        let Place { part, start, .. } = file.place;
        let is_next = part == end.part && start == end.start + end.size;
        if !is_next && (part <= end.part || start != 0) {
            return None;
        }
        *held.get_mut(part)? += 1;
        end = file.place;
    }
    Some(held)
}

#[cfg(test)]
mod tests {
    use alloc::borrow::ToOwned as _;

    use super::*;

    #[test]
    fn parts_keep_packages_together() {
        let file = |path: &str, size| (path.to_owned(), size);
        let files = [
            file("a/1", 10),
            file("a/2", 10),
            file("b/1", ENOUGH),
            file("b/2", 10),
            file("c/1", 10),
            file("c/2", 5 * LARGE),
            file("c/3", LARGE),
            file("c/4", 1),
        ];
        assert_eq!(layout(&files), [0..4, 4..5, 5..6, 6..7, 7..8]);
        assert_eq!(layout(&[]), [] as [Range<usize>; 0]);
    }

    #[test]
    fn files_for_latex_come_first() {
        let mut paths = [
            "tex/luatex/x.sty",
            "bibtex/x.sty",
            "tex/plain/x.sty",
            "tex/latex/b/x.sty",
            "tex/latex/a/x.sty",
        ];
        paths.sort_by_key(|path| order(path));
        assert_eq!(
            paths,
            [
                "tex/latex/a/x.sty",
                "tex/latex/b/x.sty",
                "tex/plain/x.sty",
                "bibtex/x.sty",
                "tex/luatex/x.sty",
            ]
        );
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let entry = |path: &str, start, package| Entry {
            path: path.to_owned(),
            place: Place {
                part: 0,
                start,
                size: 1,
            },
            package,
        };
        let package = Package {
            name: "one".to_owned(),
            version: "1".to_owned(),
        };
        let write = |files: &[Entry]| write(files, &[[0; 32]], core::slice::from_ref(&package));
        assert!(write(&[entry("b", 1, 0), entry("a", 0, 0)]).is_some());
        assert!(write(&[entry(&"a".repeat(256), 0, 0)]).is_none());
        assert!(write(&[entry("a", 0, 1)]).is_none(), "no such package");
        assert!(write(&[entry("a", 1, 0)]).is_none(), "a gap");
        assert!(write(&[entry("a", 1, 0), entry("b", 0, 0)]).is_none());
        // The files of a directory come before those of the ones below it.
        assert!(write(&[entry("a/b/c", 0, 0), entry("a/z", 1, 0)]).is_none());
    }
}
