//! Pack all packages and fonts of one TeX Live date into a package set.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use pqty_set::{Entry, Package, Place};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{
    container::prefetch_containers, file_export::copy_object, package::prepare_package,
    transaction::FileGuard,
};
use crate::registry::FontMapKind;
use crate::{
    IndexPackage, PackageByteSource, PackageRegistry as _, PqtyError, Registry, TlpdbIndex,
    atomic_write, publish_replaceable_file, temporary_file,
};

/// Schema of the document that names a package set.
pub const SET_SCHEMA: &str = "pqty.set/v1";

/// The package that has the files which pqty itself makes.
const OWN_PACKAGE: &str = "pqty-config";
const LANGUAGE_LIST: &str = "tex/generic/config/language.dat";
/// How `language.dat` begins in TeX Live.
const LANGUAGE_START: &str = "language.us";
const FONT_MAP: &str = "fonts/map/pdftex/updmap/pdftex.map";
/// The fonts that every PDF viewer has. updmap puts them first.
const STANDARD_FONTS: &str = "ps2pk35.map";

/// The identity of a package set. Its index fixes every byte of every file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageSet {
    /// Document schema, currently [`SET_SCHEMA`].
    pub schema: String,
    /// The TeX Live snapshot that the packages come from, and the registry
    /// snapshot of the others.
    pub registries: Vec<Registry>,
    /// SHA-256 of the index, which is also its name.
    pub index: String,
    /// The size of the index in bytes.
    pub index_size: u64,
    /// The number of files.
    pub files: usize,
    /// The number of parts that have their contents.
    pub parts: usize,
}

/// Packages for a set.
pub struct SetSource {
    /// Where they are listed.
    pub index: TlpdbIndex,
    /// Where they come from.
    pub bytes: PackageByteSource,
    /// Only the files with these names, if they are not all wanted.
    pub only: Option<BTreeSet<String>>,
}

/// Where the contents of a file come from.
enum Contents {
    Stored { digest: String, size: usize },
    Made(Vec<u8>),
}

impl Contents {
    fn size(&self) -> usize {
        match self {
            Self::Stored { size, .. } => *size,
            Self::Made(bytes) => bytes.len(),
        }
    }

    fn append_to(&self, bytes: &mut Vec<u8>, store: &Path) -> Result<(), PqtyError> {
        match self {
            Self::Stored { digest, size } => {
                let copied = copy_object(store, digest, bytes, false)?;
                if copied != *size as u64 {
                    return Err(PqtyError::usage("a stored package file has another size"));
                }
            }
            Self::Made(made) => bytes.extend_from_slice(made),
        }
        Ok(())
    }
}

/// A file of a set.
struct Found {
    contents: Contents,
    /// The number of its package.
    package: usize,
    /// The number of its source. Files of the first one go before others with
    /// the same name.
    source: usize,
}

/// The files of a set by their paths.
type Files = BTreeMap<String, Found>;

/// Write a package set to a directory.
///
/// The first source is a whole TeX Live snapshot, whose declarations also make
/// the configuration of the set. The others add packages from a registry.
///
/// `files/` gets the index and the parts, each under the SHA-256 of its
/// contents, so that a host can serve the directory as it is and several sets
/// share the parts that they have in common. `set.json` comes last: if it is
/// there, so is everything that it names. A second run continues an interrupted
/// one.
///
/// # Errors
/// Rejects missing or corrupt packages, and returns errors of the store, the
/// network and the output.
pub fn pack_set(
    sources: &[SetSource],
    store: &Path,
    output: &Path,
) -> Result<PackageSet, PqtyError> {
    let texlive = sources
        .first()
        .ok_or_else(|| PqtyError::usage("a package set needs a TeX Live snapshot"))?;
    let parts_root = output.join("files");
    for directory in [store, &parts_root] {
        fs::create_dir_all(directory).map_err(PqtyError::io(directory))?;
    }
    let _guard = FileGuard::acquire(&output.join(".pqty-set.lock"))?;
    let document = output.join("set.json");
    match fs::remove_file(&document) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(PqtyError::io(&document)(error));
        }
        _ => {}
    }

    let mut files = Files::new();
    let mut packages = Vec::new();
    let mut registries = Vec::new();
    for (number, source) in sources.iter().enumerate() {
        collect(
            source,
            number,
            store,
            &mut files,
            &mut packages,
            &mut registries,
        )?;
    }
    let own = packages.len();
    packages.push((OWN_PACKAGE.to_owned(), env!("CARGO_PKG_VERSION").to_owned()));
    let declared: Vec<_> = packages[..own]
        .iter()
        .filter_map(|(name, _)| texlive.index.package(name))
        .collect();
    let read = |path: &str| {
        let contents = &files.get(path)?.contents;
        let mut bytes = Vec::with_capacity(contents.size());
        Some(contents.append_to(&mut bytes, store).map(|()| bytes))
    };
    let names = paths_by_name(files.keys());
    let made = [
        (LANGUAGE_LIST, language_list(&declared, &names, read)?),
        (FONT_MAP, font_map(&declared, &names, read)?),
    ];
    for (path, bytes) in made {
        let made = Found {
            contents: Contents::Made(bytes),
            package: own,
            source: 0,
        };
        files.insert(path.to_owned(), made);
    }

    let (index_bytes, parts) = write_parts(&files, &packages, store, &parts_root)?;
    let sha256: [u8; 32] = Sha256::digest(&index_bytes).into();
    write_file(&parts_root, &sha256, &index_bytes)?;
    let set = PackageSet {
        schema: SET_SCHEMA.into(),
        registries,
        index: format!("sha256:{}", hex::encode(sha256)),
        index_size: index_bytes.len() as u64,
        files: files.len(),
        parts,
    };
    atomic_write(&document, &serde_json::to_vec_pretty(&set)?)?;
    Ok(set)
}

/// Add the runtime files of the packages of a source. They are verified and in
/// the store then.
fn collect(
    source: &SetSource,
    number: usize,
    store: &Path,
    files: &mut Files,
    packages: &mut Vec<(String, String)>,
    registries: &mut Vec<Registry>,
) -> Result<(), PqtyError> {
    let is_wanted = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        source.only.as_ref().is_none_or(|only| only.contains(name))
    };
    let owners = source.index.runtime_file_owners();
    let owners = owners.iter().filter(|(name, _)| is_wanted(name));
    let providers: BTreeSet<_> = owners.flat_map(|(_, owners)| owners).collect();
    let containers = providers.iter().filter_map(|provider| {
        let package = source.index.packages.get(*provider)?;
        let checksum = package.container_checksum.as_deref()?;
        Some((provider.as_str(), checksum, package.container_size?))
    });
    prefetch_containers(&source.bytes, &containers.collect::<Vec<_>>())?;
    for provider in providers {
        let package = prepare_package(&source.index, provider, &source.bytes, store)?;
        if !registries.contains(&package.registry) {
            registries.push(package.registry);
        }
        for file in package.files {
            if !is_wanted(&file.tds_path) {
                continue;
            }
            let size = usize::try_from(file.size)
                .map_err(|_| PqtyError::usage("a package file is too large"))?;
            let digest = file.digest;
            // A few files are in two packages, and TeX Live installs one of them.
            files.entry(file.tds_path).or_insert(Found {
                contents: Contents::Stored { digest, size },
                package: packages.len(),
                source: number,
            });
        }
        packages.push((provider.clone(), package.version));
    }
    Ok(())
}

fn paths_by_name<'a>(paths: impl Iterator<Item = &'a String>) -> BTreeMap<&'a str, Vec<&'a str>> {
    let mut names = BTreeMap::<_, Vec<_>>::new();
    for path in paths {
        let name = path.rsplit('/').next().unwrap_or(path);
        names.entry(name).or_default().push(path.as_str());
    }
    names
}

/// The languages with hyphenation patterns, as TeX Live lists them for a full
/// installation.
fn language_list(
    packages: &[&IndexPackage],
    names: &BTreeMap<&str, Vec<&str>>,
    read: impl Fn(&str) -> Option<Result<Vec<u8>, PqtyError>>,
) -> Result<Vec<u8>, PqtyError> {
    let start = names.get(LANGUAGE_START).and_then(|paths| read(paths[0]));
    let mut list = start.transpose()?.unwrap_or_default();
    list.truncate(list.trim_ascii_end().len());
    list.push(b'\n');
    for language in packages.iter().flat_map(|package| &package.hyphenation) {
        let databases = language.attributes.iter();
        let mut databases = databases.filter(|attribute| attribute.name == "databases");
        // Some patterns are only for LuaTeX.
        if databases.any(|one| !one.value.split(',').any(|name| name == "dat")) {
            continue;
        }
        list.extend(format!("{} {}\n", language.name, language.loader).into_bytes());
        for synonym in &language.synonyms {
            list.extend(format!("={synonym}\n").into_bytes());
        }
    }
    Ok(list)
}

/// The font maps of all packages in one file, as updmap writes it.
fn font_map(
    packages: &[&IndexPackage],
    names: &BTreeMap<&str, Vec<&str>>,
    read: impl Fn(&str) -> Option<Result<Vec<u8>, PqtyError>>,
) -> Result<Vec<u8>, PqtyError> {
    let declared = packages
        .iter()
        .flat_map(|package| &package.font_map_declarations)
        .filter(|map| map.kind != FontMapKind::KanjiMap && map.parameters.is_empty())
        .map(|map| map.name.as_str());
    let mut known = BTreeSet::new();
    let mut lines = Vec::new();
    for name in std::iter::once(STANDARD_FONTS).chain(declared) {
        let mut paths = names.get(name).into_iter().flatten();
        let path = paths.find(|path| path.starts_with("fonts/map/"));
        if let Some(path) = path.filter(|_| known.insert(name))
            && let Some(map) = read(path)
        {
            let map = map?;
            lines.extend_from_slice(map.trim_ascii_end());
            lines.push(b'\n');
        }
    }
    Ok(lines)
}

/// Write the parts, and return the index of the set and their number.
fn write_parts(
    files: &Files,
    packages: &[(String, String)],
    store: &Path,
    directory: &Path,
) -> Result<(Vec<u8>, usize), PqtyError> {
    let mut files: Vec<_> = files.iter().collect();
    files.sort_by_key(|(path, _)| pqty_set::split(path));
    let sizes: Vec<_> = files
        .iter()
        .map(|(path, file)| ((*path).clone(), file.contents.size()))
        .collect();
    let layout = pqty_set::layout(&sizes);
    let write_part = |range: &Range<usize>| {
        let mut bytes = Vec::new();
        for (_, file) in &files[range.clone()] {
            file.contents.append_to(&mut bytes, store)?;
        }
        let sha256: [u8; 32] = Sha256::digest(&bytes).into();
        write_file(directory, &sha256, &bytes)?;
        Ok(sha256)
    };
    let parts = together(&layout, write_part)?;
    let mut entries = Vec::with_capacity(files.len());
    for (part, range) in layout.into_iter().enumerate() {
        let mut start = 0;
        for at in range {
            let (path, size) = &sizes[at];
            let (_, file) = files[at];
            let entry = Entry {
                path: path.clone(),
                place: Place {
                    part,
                    start,
                    size: *size,
                },
                package: file.package,
            };
            entries.push((file.source, entry));
            start += size;
        }
    }
    entries.sort_by(|(one, a), (other, b)| {
        let order = pqty_set::order(&a.path).cmp(&pqty_set::order(&b.path));
        one.cmp(other).then(order)
    });
    let entries: Vec<_> = entries.into_iter().map(|(_, entry)| entry).collect();
    let packages: Vec<_> = packages
        .iter()
        .map(|(name, version)| Package {
            name: name.clone(),
            version: version.clone(),
        })
        .collect();
    let index = pqty_set::write(&entries, &parts, &packages)
        .ok_or_else(|| PqtyError::usage("the packages do not fit into a set"))?;
    Ok((index, parts.len()))
}

/// Do something with each entry of a list, in several threads. After an error,
/// nobody begins with another entry.
fn together<T: Sync, U: Send>(
    list: &[T],
    work: impl Fn(&T) -> Result<U, PqtyError> + Sync,
) -> Result<Vec<U>, PqtyError> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(entry) = list.get(at) else {
                return Ok(done);
            };
            let result = work(entry);
            if result.is_err() {
                next.store(list.len(), Ordering::Relaxed);
            }
            done.push((at, result?));
        }
    };
    let threads = thread::available_parallelism().map_or(1, |count| count.get().div_ceil(2));
    let done = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(worker)).collect();
        let ended = || PqtyError::usage("a thread ended without a result");
        let done = workers.into_iter().map(thread::ScopedJoinHandle::join);
        let done = done.map(|done| done.unwrap_or_else(|_| Err(ended())));
        done.collect::<Result<Vec<_>, _>>()
    });
    let mut done: Vec<_> = done?.into_iter().flatten().collect();
    done.sort_unstable_by_key(|(at, _)| *at);
    Ok(done.into_iter().map(|(_, result)| result).collect())
}

/// Write a file under its SHA-256, unless a sound one is there.
fn write_file(directory: &Path, sha256: &[u8; 32], bytes: &[u8]) -> Result<(), PqtyError> {
    let path = directory.join(hex::encode(sha256));
    if fs::read(&path).is_ok_and(|there| there == bytes) {
        return Ok(());
    }
    let mut pending = temporary_file(&path, "set-part")?;
    std::io::Write::write_all(&mut pending, bytes).map_err(PqtyError::io(&path))?;
    publish_replaceable_file(pending, &path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pqty_set::Index;

    const DATABASE: &str = "\
name demo
category Package
revision 12
execute addMap demo.map
execute addKanjiMap ptex-@jaEmbed@.map
runfiles size=1
 RELOC/tex/latex/demo/a.sty
 RELOC/tex/latex/demo/b.sty
 RELOC/fonts/map/dvips/demo/demo.map

name hyphen-base
category TLCore
revision 34
runfiles size=1
 RELOC/tex/generic/config/language.us

name hyphen-polish
category Package
revision 56
execute AddHyphen name=polish synonyms=pl lefthyphenmin=2 righthyphenmin=2 file=loadhyph-pl.tex
execute AddHyphen name=lua lefthyphenmin=2 righthyphenmin=2 file=loadhyph-lua.tex databases=lua
runfiles size=1
 RELOC/tex/generic/hyph-utf8/loadhyph-pl.tex
";

    const OTHER: &str = "\
name conference
category Package
revision 1
runfiles size=1
 RELOC/tex/latex/conference/a.sty
 RELOC/tex/latex/conference/old.sty
 RELOC/tex/latex/conference/new.sty
";

    fn read(output: &Path, index: &Index<'_>, name: &str) -> (String, String) {
        let file = index.find(name.as_bytes(), &["tex/", "fonts/"]).unwrap();
        let Place { part, start, size } = index.place(file);
        let part = hex::encode(index.part(part).unwrap().sha256);
        let bytes = fs::read(output.join("files").join(part)).unwrap();
        let text = String::from_utf8(bytes[start..][..size].to_vec()).unwrap();
        (text, index.package(file).name)
    }

    #[test]
    fn a_set_has_all_files_and_the_configuration() {
        let root = tempfile::tempdir().unwrap();
        let distribution = root.path().join("distribution");
        let tree = distribution.join("texmf-dist");
        for (path, text) in [
            ("tex/latex/demo/a.sty", "same bytes"),
            ("tex/latex/demo/b.sty", "same bytes"),
            ("fonts/map/dvips/demo/demo.map", "demo Demo <demo.pfb\n\n"),
            ("tex/generic/config/language.us", "english hyphen.tex\n"),
        ] {
            let path = tree.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let database = root.path().join("texlive.tlpdb");
        fs::write(&database, DATABASE).unwrap();
        let more = root.path().join("more");
        let styles = more.join("texmf-dist/tex/latex/conference");
        fs::create_dir_all(&styles).unwrap();
        for name in ["a.sty", "old.sty", "new.sty"] {
            fs::write(styles.join(name), "conference").unwrap();
        }
        let other = root.path().join("other.tlpdb");
        fs::write(&other, OTHER).unwrap();
        let source = |database: &Path, place: &Path| SetSource {
            index: TlpdbIndex::load(database).unwrap(),
            bytes: PackageByteSource::local_texlive(place),
            only: None,
        };
        let mut sources = [source(&database, &distribution), source(&other, &more)];
        sources[1].only = Some(["a.sty", "old.sty"].map(String::from).into());
        let store = root.path().join("store");
        let output = root.path().join("set");
        assert!(pack_set(&sources, &store, &output).is_err());
        assert!(!output.join("set.json").exists(), "a file is missing");

        let patterns = tree.join("tex/generic/hyph-utf8");
        fs::create_dir_all(&patterns).unwrap();
        fs::write(patterns.join("loadhyph-pl.tex"), "patterns").unwrap();
        let set = pack_set(&sources, &store, &output).unwrap();
        let written = fs::read(output.join("set.json")).unwrap();
        assert_eq!(serde_json::from_slice::<PackageSet>(&written).unwrap(), set);
        let name = set.index.strip_prefix("sha256:").unwrap();
        let place = output.join("files").join(name);
        let bytes = fs::read(&place).unwrap();
        let read_index = Index::new(&bytes).unwrap();
        assert!(read_index.is_sound());
        assert_eq!(read_index.len(), set.files);
        let file = |name| read(&output, &read_index, name);
        assert_eq!(file("a.sty"), ("same bytes".into(), "demo".into()));
        assert_eq!(file("old.sty"), ("conference".into(), "conference".into()));
        assert_eq!(read_index.find(b"new.sty", &["tex/"]), None);
        assert_eq!(
            file("pdftex.map"),
            ("demo Demo <demo.pfb\n".into(), OWN_PACKAGE.into())
        );
        let languages = "english hyphen.tex\npolish loadhyph-pl.tex\n=pl\n";
        assert_eq!(file("language.dat"), (languages.into(), OWN_PACKAGE.into()));

        // Another run repairs what is damaged, and makes the same set.
        fs::write(&place, b"bad").unwrap();
        assert_eq!(pack_set(&sources, &store, &output).unwrap(), set);
        assert_eq!(fs::read(&place).unwrap(), bytes);
    }
}
