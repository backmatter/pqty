//! What makes a set.
use alloc::borrow::ToOwned as _;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use super::{HEADER, MAGIC, Package, Part, Place};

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

fn split(path: &str) -> (&str, &str) {
    path.split_at(path.rfind('/').map_or(0, |at| at + 1))
}

/// Divide files, with their paths and sizes, into parts. In the order of their
/// paths, the files of a package stay together, and a part whose files have not
/// changed since the last set is still the same.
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

/// All texts, each once and with its length before it.
#[derive(Default)]
struct Texts {
    bytes: Vec<u8>,
    known: BTreeMap<String, u32>,
}

impl Texts {
    fn add(&mut self, text: &str) -> Option<u32> {
        if let Some(start) = self.known.get(text) {
            return Some(*start);
        }
        let start = u32::try_from(self.bytes.len()).ok()?;
        self.bytes.push(u8::try_from(text.len()).ok()?);
        self.bytes.extend_from_slice(text.as_bytes());
        self.known.insert(text.to_owned(), start);
        Some(start)
    }
}

/// Write the index of these files. Of files with the same name, the first one
/// here is the one that [`find`](super::Index::find) returns. There is no index
/// if a name has more than 255 bytes or something is too large for the format.
#[must_use]
pub fn write(files: &[Entry], parts: &[Part], packages: &[Package<'_>]) -> Option<Vec<u8>> {
    let mut sorted: Vec<_> = files.iter().collect();
    sorted.sort_by_key(|file| split(&file.path).1);
    let mut texts = Texts::default();
    // The names come first and together: a search only looks at them.
    let names = sorted.iter().map(|file| texts.add(split(&file.path).1));
    let names = names.collect::<Option<Vec<_>>>()?;
    let directories = sorted.iter().map(|file| texts.add(split(&file.path).0));
    let directories = directories.collect::<Option<Vec<_>>>()?;
    let origins = packages.iter();
    let origins = origins.map(|one| Some([texts.add(one.name)?, texts.add(one.version)?]));
    let origins = origins.collect::<Option<Vec<_>>>()?;

    let mut bytes = Vec::with_capacity(HEADER + files.len() * 22 + texts.bytes.len());
    bytes.extend(MAGIC);
    let mut add = |number: usize| {
        bytes.extend(u32::try_from(number).ok()?.to_le_bytes());
        Some(())
    };
    for count in [files.len(), parts.len(), packages.len()] {
        add(count)?;
    }
    for (name, directory) in names.into_iter().zip(directories) {
        add(name as usize)?;
        add(directory as usize)?;
    }
    for file in &sorted {
        let Place { part, start, size } = file.place;
        for number in [part, start, size] {
            add(number)?;
        }
    }
    for part in parts {
        bytes.extend(u32::try_from(part.size).ok()?.to_le_bytes());
        bytes.extend(part.sha256);
    }
    bytes.extend(origins.into_iter().flatten().flat_map(u32::to_le_bytes));
    for file in sorted {
        bytes.extend(u16::try_from(file.package).ok()?.to_le_bytes());
    }
    bytes.extend(texts.bytes);
    Some(bytes)
}

#[cfg(test)]
mod tests {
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
        let place = Place {
            part: 0,
            start: 0,
            size: 0,
        };
        let entry = |path: String, package| Entry {
            path,
            place,
            package,
        };
        assert!(write(&[entry("a".repeat(256), 0)], &[], &[]).is_none());
        assert!(write(&[entry("a".to_owned(), 70_000)], &[], &[]).is_none());
    }
}
