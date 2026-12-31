use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::registry::model::{IndexPackage, PackageRegistry, basename, is_texmf_runfile};
use crate::registry::snapshot::{RegistrySnapshot, Release, ReleaseOrigin};
use crate::{
    MAX_CLOSURE_RUNFILES, MAX_CONTAINER_COMPRESSED_BYTES, MAX_PROVIDER_RUNFILES,
    MAX_TLPDB_EXPANDED_BYTES, MAX_TLPDB_LINE_BYTES, MAX_TLPDB_PACKAGES, MetadataCachePolicy,
    PqtyError, Registry, RegistryKind, Selection, digest_bytes, fetch_tlpdb, invalid_artifact_text,
    lowercase_hex, normalize_runfile, read_bounded, tlnet_base_from_tlpdb_url,
    validate_provider_identifier, validate_tds_path,
};

/// Validated, queryable index of TeX Live `texlive.tlpdb` metadata.
///
/// The index maps requested basenames and normalized TDS paths to providers,
/// retains package dependency and container metadata, and records the exact
/// metadata digest used for lock provenance.
pub struct TlpdbIndex {
    /// provider name -> metadata
    pub(crate) packages: BTreeMap<String, IndexPackage>,
    /// installed file basename (e.g. "graphicx.sty") -> provider candidates.
    by_file: BTreeMap<String, Vec<String>>,
    /// normalized TDS path -> provider candidates.
    by_path: BTreeMap<String, Vec<String>>,
    /// TEXMF root, derived from the tlpdb location (for the registry url).
    pub(crate) texmf_root: Option<PathBuf>,
    /// TeX Live release (snapshot anchor), if declared in 00texlive.config.
    release: Option<String>,
    /// Published Registry Snapshot selector supplied by the Consumer.
    pub(crate) snapshot_override: Option<String>,
    /// Exact identity of the provider metadata, including file ownership and
    /// dependency edges.
    metadata_digest: String,
    /// tlnet base URL when loaded remotely (for the registry record + fetches).
    pub(crate) origin: Option<String>,
    /// Set when this index projects a pqty registry snapshot.
    pub(crate) pinned: Option<PinnedRegistry>,
}

/// The pqty registry snapshot behind an index, and how to fetch its artifacts.
pub(crate) struct PinnedRegistry {
    pub(crate) record: Registry,
    /// Whether the index is a TeX Live database with community packages added,
    /// so that `releases` describes only those.
    pub(crate) layered: bool,
    pub(crate) offline: bool,
    pub(crate) allow_insecure: bool,
    pub(crate) releases: BTreeMap<String, Release>,
    pub(crate) selections: Vec<Selection>,
    /// Basename to the package requests that would supply it.
    suggestions: BTreeMap<String, Vec<String>>,
}

// Scan each directory once, including absent directories. This cache lives
// only for one registry load: installs and removals are observed next time.
struct InstalledFiles {
    directories: HashMap<PathBuf, Option<HashSet<OsString>>>,
    remaining_entries: usize,
}

impl Default for InstalledFiles {
    fn default() -> Self {
        Self {
            directories: HashMap::new(),
            remaining_entries: MAX_CLOSURE_RUNFILES,
        }
    }
}

impl InstalledFiles {
    fn contains(&mut self, path: &Path) -> bool {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return path.is_file();
        };
        let remaining = &mut self.remaining_entries;
        let files = self
            .directories
            .entry(parent.to_path_buf())
            .or_insert_with(|| {
                let files = installed_directory_files(parent, *remaining);
                if let Some(files) = &files {
                    *remaining -= files.len();
                }
                files
            });
        files
            .as_ref()
            .map_or_else(|| path.is_file(), |files| files.contains(name))
    }
}

fn installed_directory_files(directory: &Path, limit: usize) -> Option<HashSet<OsString>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Some(HashSet::new());
        }
        // A directory may be searchable but not listable. Preserve the
        // per-file lookup in that case, and on incomplete directory reads.
        Err(_) => return None,
    };
    let mut files = HashSet::new();
    for (number, entry) in entries.enumerate() {
        if number >= limit {
            return None;
        }
        let entry = entry.ok()?;
        let kind = entry.file_type().ok()?;
        if kind.is_file() || (kind.is_symlink() && entry.path().is_file()) {
            files.insert(entry.file_name());
        }
    }
    Some(files)
}

#[derive(Default)]
struct TlpdbRecord {
    name: Option<String>,
    revision: Option<String>,
    category: Option<String>,
    container_checksum: Option<String>,
    container_size: Option<u64>,
    depends: Vec<String>,
    font_maps: Vec<String>,
    font_map_declarations: Vec<super::font_map::FontMapDeclaration>,
    hyphenation: Vec<super::language::HyphenationDeclaration>,
    files: Vec<String>,
    in_runfiles: bool,
    saw_content: bool,
}

#[derive(Default)]
struct TlpdbContents {
    packages: BTreeMap<String, IndexPackage>,
    by_file: BTreeMap<String, Vec<String>>,
    by_path: BTreeMap<String, Vec<String>>,
    release: Option<String>,
}

fn finish_tlpdb_record(
    record: &mut TlpdbRecord,
    contents: &mut TlpdbContents,
    index_files: bool,
) -> Result<(), PqtyError> {
    if !record.saw_content {
        return Ok(());
    }
    let current = record.name.take().ok_or_else(|| {
        PqtyError::Usage("tlpdb contains a non-empty record without a provider name".to_string())
    })?;
    validate_tlpdb_record(record, &current, &contents.packages)?;
    update_release(record, &current, &mut contents.release)?;
    // Reserved distribution metadata may list source-image or generated files
    // without installable package containers. It is not a runtime provider.
    if index_files && !current.starts_with("00texlive.") {
        index_runfiles(
            &record.files,
            &current,
            &mut contents.by_file,
            &mut contents.by_path,
        );
    }
    insert_package(record, current, &mut contents.packages);
    *record = TlpdbRecord::default();
    Ok(())
}

fn validate_tlpdb_record(
    record: &TlpdbRecord,
    current: &str,
    packages: &BTreeMap<String, IndexPackage>,
) -> Result<(), PqtyError> {
    validate_provider_identifier(current, "tlpdb provider")?;
    if packages.len() >= MAX_TLPDB_PACKAGES {
        return Err(PqtyError::Usage(format!(
            "tlpdb contains more than {MAX_TLPDB_PACKAGES} provider records"
        )));
    }
    if packages.contains_key(current) {
        return Err(PqtyError::Usage(format!(
            "tlpdb contains duplicate provider record {current}"
        )));
    }
    if record.files.len() > MAX_PROVIDER_RUNFILES {
        return Err(PqtyError::Usage(format!(
            "tlpdb provider {current} contains more than {MAX_PROVIDER_RUNFILES} runfiles"
        )));
    }
    if record.container_checksum.is_some() != record.container_size.is_some() {
        return Err(PqtyError::Usage(format!(
            "tlpdb provider {current} must declare container checksum and size together"
        )));
    }
    if let Some(checksum) = record.container_checksum.as_deref()
        && !lowercase_hex(checksum, 128)
    {
        return Err(PqtyError::Usage(format!(
            "tlpdb provider {current} has malformed SHA-512 container checksum"
        )));
    }
    if let Some(size) = record.container_size
        && (size == 0 || size > MAX_CONTAINER_COMPRESSED_BYTES)
    {
        return Err(PqtyError::Usage(format!(
            "tlpdb provider {current} declares unsupported container size {size}"
        )));
    }
    for (label, value) in [
        ("revision", record.revision.as_deref()),
        ("category", record.category.as_deref()),
    ] {
        if value.is_some_and(invalid_artifact_text) {
            return Err(PqtyError::Usage(format!(
                "tlpdb provider {current} has invalid {label}"
            )));
        }
    }
    for dependency in &record.depends {
        if invalid_artifact_text(dependency) || dependency.len() > 4096 {
            return Err(PqtyError::Usage(format!(
                "tlpdb provider {current} has invalid dependency"
            )));
        }
    }
    for map in &record.font_maps {
        validate_tds_path(map, "tlpdb font map")?;
    }
    let mut unique_files = BTreeSet::new();
    for file in &record.files {
        if !unique_files.insert(file.as_str()) {
            return Err(PqtyError::Usage(format!(
                "tlpdb provider {current} repeats runfile {file}"
            )));
        }
    }
    Ok(())
}

fn update_release(
    record: &TlpdbRecord,
    current: &str,
    release: &mut Option<String>,
) -> Result<(), PqtyError> {
    if current == "00texlive.config" {
        for dependency in &record.depends {
            if let Some(revision) = dependency.strip_prefix("release/") {
                if revision.is_empty() || !revision.bytes().all(|byte| byte.is_ascii_alphanumeric())
                {
                    return Err(PqtyError::Usage(format!(
                        "tlpdb declares invalid TeX Live release {revision}"
                    )));
                }
                *release = Some(revision.to_string());
            }
        }
    }
    Ok(())
}

fn index_runfiles(
    files: &[String],
    provider: &str,
    by_file: &mut BTreeMap<String, Vec<String>>,
    by_path: &mut BTreeMap<String, Vec<String>>,
) {
    for file in files {
        if !is_texmf_runfile(file) {
            continue;
        }
        by_path
            .entry(normalize_runfile(file).1)
            .or_default()
            .push(provider.to_string());
        by_file
            .entry(basename(file).to_string())
            .or_default()
            .push(provider.to_string());
    }
}

fn insert_package(
    record: &mut TlpdbRecord,
    current: String,
    packages: &mut BTreeMap<String, IndexPackage>,
) {
    let version = record.revision.take().map_or_else(
        || "tlrev:unknown".to_string(),
        |revision| format!("tlrev:{revision}"),
    );
    packages.insert(
        current,
        IndexPackage {
            version,
            category: record
                .category
                .take()
                .unwrap_or_else(|| "Package".to_string()),
            depends: std::mem::take(&mut record.depends),
            font_maps: std::mem::take(&mut record.font_maps),
            font_map_declarations: std::mem::take(&mut record.font_map_declarations),
            hyphenation: std::mem::take(&mut record.hyphenation),
            runfiles: std::mem::take(&mut record.files),
            container_checksum: record.container_checksum.take(),
            container_size: record.container_size.take(),
        },
    );
}

fn parse_tlpdb_contents(text: &str, index_files: bool) -> Result<TlpdbContents, PqtyError> {
    let mut contents = TlpdbContents::default();
    let mut record = TlpdbRecord::default();
    let mut total_runfiles = 0_usize;

    // A trailing empty line flushes the final block.
    for (line_index, line) in text.lines().chain(std::iter::once("")).enumerate() {
        let line_number = line_index + 1;
        if line.len() > MAX_TLPDB_LINE_BYTES {
            return Err(PqtyError::Usage(format!(
                "tlpdb line {line_number} exceeds the {MAX_TLPDB_LINE_BYTES}-byte limit"
            )));
        }
        if line.is_empty() {
            finish_tlpdb_record(&mut record, &mut contents, index_files)?;
            continue;
        }
        record.saw_content = true;
        if line.starts_with(' ') {
            parse_runfile_line(line, &mut record, &mut total_runfiles)?;
        } else {
            parse_record_field(line, line_number, &mut record)?;
        }
    }
    Ok(contents)
}

fn parse_runfile_line(
    line: &str,
    record: &mut TlpdbRecord,
    total_runfiles: &mut usize,
) -> Result<(), PqtyError> {
    if !record.in_runfiles {
        return Ok(());
    }
    let Some(file) = line.split_whitespace().next() else {
        return Ok(());
    };
    validate_tds_path(file, "tlpdb runfile")?;
    *total_runfiles += 1;
    if *total_runfiles > MAX_CLOSURE_RUNFILES {
        return Err(PqtyError::Usage(format!(
            "tlpdb contains more than {MAX_CLOSURE_RUNFILES} runfiles"
        )));
    }
    record.files.push(file.to_string());
    Ok(())
}

fn parse_record_field(
    line: &str,
    line_number: usize,
    record: &mut TlpdbRecord,
) -> Result<(), PqtyError> {
    let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
    record.in_runfiles = key == "runfiles";
    match key {
        "name" if record.name.is_some() => {
            return Err(PqtyError::Usage(format!(
                "tlpdb record has duplicate name at line {line_number}"
            )));
        }
        "name" => record.name = Some(rest.to_string()),
        "revision" => record.revision = Some(rest.to_string()),
        "category" => record.category = Some(rest.to_string()),
        "depend" => record.depends.push(rest.to_string()),
        "execute" => {
            if let Some(map) = super::font_map::parse_font_map(rest)? {
                if record.font_map_declarations.len() >= MAX_PROVIDER_RUNFILES {
                    return Err(PqtyError::Usage("too many font-map declarations".into()));
                }
                record.font_map_declarations.push(map);
            }
            if let Some(declaration) = super::language::parse_add_hyphen(rest)? {
                if record.hyphenation.len() >= MAX_PROVIDER_RUNFILES {
                    return Err(PqtyError::Usage(
                        "too many AddHyphen declarations in one provider".to_string(),
                    ));
                }
                record.hyphenation.push(declaration);
            }
            if let Some(font_map) = parse_font_map_action(rest) {
                record.font_maps.push(font_map);
            }
        }
        "containerchecksum" => record.container_checksum = Some(rest.to_string()),
        "containersize" => {
            record.container_size = Some(rest.parse::<u64>().map_err(|_| {
                PqtyError::Usage(format!(
                    "tlpdb has malformed container size at line {line_number}: {rest}"
                ))
            })?);
        }
        _ => {}
    }
    Ok(())
}

/// The text of a package database, which is only read and hashed once.
#[derive(Debug)]
pub(crate) struct Database {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) digest: String,
}

impl Database {
    /// `digest` is the one of `bytes`.
    pub(crate) fn new(path: PathBuf, bytes: Vec<u8>, digest: String) -> Result<Self, PqtyError> {
        let text = String::from_utf8(bytes).map_err(|_| {
            PqtyError::Usage(format!(
                "package registry metadata is not valid UTF-8: {}",
                path.display()
            ))
        })?;
        Ok(Self { path, text, digest })
    }

    pub(crate) fn read(path: &Path) -> Result<Self, PqtyError> {
        let file = fs::File::open(path).map_err(PqtyError::io(path))?;
        let bytes = read_bounded(file, MAX_TLPDB_EXPANDED_BYTES, &path.display().to_string())?;
        let digest = digest_bytes(&bytes);
        Self::new(path.to_path_buf(), bytes, digest)
    }
}

/// Whether any package has a runtime file with one of these names.
fn ships_any(text: &str, names: &BTreeSet<String>) -> bool {
    let names: HashSet<&str> = names.iter().map(String::as_str).collect();
    if names.is_empty() {
        return false;
    }
    let mut in_runfiles = false;
    text.lines().any(|line| {
        if !line.starts_with(' ') {
            in_runfiles = line.split(' ').next() == Some("runfiles");
            return false;
        }
        let file = in_runfiles.then(|| line.split_whitespace().next());
        let file = file.flatten().map(basename);
        file.is_some_and(|file| names.contains(file))
    })
}

fn normalize_provider_indexes(
    packages: &BTreeMap<String, IndexPackage>,
    by_file: &mut BTreeMap<String, Vec<String>>,
    by_path: &mut BTreeMap<String, Vec<String>>,
) {
    let stable_providers = packages
        .iter()
        .filter(|(provider, package)| {
            !provider.ends_with("-dev")
                && !package
                    .runfiles
                    .iter()
                    .any(|path| path.contains("/latex-dev/"))
        })
        .map(|(provider, _)| provider.as_str())
        .collect::<BTreeSet<_>>();
    for providers in by_file.values_mut().chain(by_path.values_mut()) {
        providers.sort();
        providers.dedup();
        let has_stable = providers
            .iter()
            .any(|provider| stable_providers.contains(provider.as_str()));
        if has_stable {
            providers.retain(|provider| stable_providers.contains(provider.as_str()));
        }
    }
}

impl TlpdbIndex {
    /// Snapshot-bound basename and exact TDS-path ownership for runtime inputs.
    /// Hosts keep this index server-side to answer misses without loading a
    /// registry or starting a package preparer for every speculative TeX probe.
    /// Ambiguous names retain every candidate and must not select one silently.
    #[must_use]
    pub fn runtime_file_owners(&self) -> BTreeMap<String, Vec<String>> {
        self.by_file
            .iter()
            .chain(&self.by_path)
            .filter_map(|(name, owners)| {
                let owners: Vec<_> = owners
                    .iter()
                    .filter(|owner| {
                        self.packages
                            .get(*owner)
                            .is_some_and(IndexPackage::belongs_to_package_layer)
                    })
                    .cloned()
                    .collect();
                (!owners.is_empty()).then(|| (name.clone(), owners))
            })
            .collect()
    }
    /// The same registry without its packages, as a base for those of another.
    pub(crate) fn emptied(&self) -> Self {
        Self {
            packages: BTreeMap::new(),
            by_file: BTreeMap::new(),
            by_path: BTreeMap::new(),
            texmf_root: self.texmf_root.clone(),
            release: self.release.clone(),
            snapshot_override: self.snapshot_override.clone(),
            metadata_digest: self.metadata_digest.clone(),
            origin: self.origin.clone(),
            pinned: None,
        }
    }

    /// Load a TeX Live package database from disk.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be read.
    pub fn load(path: &Path) -> Result<Self, PqtyError> {
        Self::from_database(&Database::read(path)?, None)
    }

    /// With `names`, which are file names without directories, the index only
    /// has to answer for these. A database that ships none of them has the same
    /// answer as one without packages, so only its identity is read then.
    pub(crate) fn from_database(
        database: &Database,
        names: Option<&BTreeSet<String>>,
    ) -> Result<Self, PqtyError> {
        if let Some(names) = names
            && let Some(identity) = Self::identity(database)?
            && !ships_any(&database.text, names)
        {
            return Ok(identity);
        }
        Self::index(database, &database.text, true)
    }

    /// The index without packages of a database that is not here, by its digest
    /// and its TeX Live release.
    pub(crate) fn of_identity(digest: &str, release: &str) -> Result<Self, PqtyError> {
        let digest = digest.strip_prefix("sha256:").unwrap_or(digest);
        let is_digest = digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if !is_digest {
            return Err(PqtyError::Usage(format!(
                "`{digest}` is no SHA-256 of registry metadata"
            )));
        }
        let database = Database {
            path: PathBuf::new(),
            text: String::new(),
            digest: format!("sha256:{digest}"),
        };
        let record = format!("name 00texlive.config\ndepend release/{release}\n");
        let mut index = Self::index(&database, &record, false)?;
        index.packages.clear();
        Ok(index)
    }

    /// The index without packages, if the database says what release it is.
    fn identity(database: &Database) -> Result<Option<Self>, PqtyError> {
        const RECORD: &str = "name 00texlive.config\n";
        let text = &database.text;
        let start = if text.starts_with(RECORD) {
            Some(0)
        } else {
            text.find(&format!("\n\n{RECORD}")).map(|at| at + 2)
        };
        let Some(record) = start.map(|start| &text[start..]) else {
            return Ok(None);
        };
        let record = record.split("\n\n").next().unwrap_or(record);
        let mut index = Self::index(database, record, false)?;
        index.packages.clear();
        Ok(index.release.is_some().then_some(index))
    }

    pub(crate) fn load_installed(path: &Path) -> Result<Self, PqtyError> {
        // The installed subset replaces the ownership indexes. Avoid building
        // and discarding indexes for the entire upstream distribution first.
        let database = Database::read(path)?;
        let mut index = Self::index(&database, &database.text, false)?;
        index.retain_installed_runfiles();
        Ok(index)
    }

    /// Fetch and cache a tlnet package database, preserving its remote origin
    /// in the registry record emitted into locks.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsupported URL, a failed or oversized
    /// response, decompression failure, or a cache write failure.
    pub fn load_url(url: &str, cache_dir: &Path) -> Result<Self, PqtyError> {
        let database = fetch_tlpdb(url, cache_dir, MetadataCachePolicy::Revalidate, false)?;
        let mut index = Self::from_database(&database, None)?;
        index.origin = tlnet_base_from_tlpdb_url(url);
        if index.origin.is_none() {
            return Err(PqtyError::Usage(format!(
                "unsupported tlnet package database URL: {url}"
            )));
        }
        Ok(index)
    }

    #[cfg(test)]
    pub(crate) fn parse(text: &str, source: &Path) -> Self {
        Self::try_parse(text, source).expect("valid tlpdb fixture")
    }

    #[cfg(test)]
    pub(crate) fn try_parse(text: &str, source: &Path) -> Result<Self, PqtyError> {
        let database = Database {
            path: source.to_path_buf(),
            text: text.to_string(),
            digest: digest_bytes(text.as_bytes()),
        };
        Self::from_database(&database, None)
    }

    /// Index the records in `text`, which is all of the database or a part.
    fn index(database: &Database, text: &str, index_files: bool) -> Result<Self, PqtyError> {
        let mut contents = parse_tlpdb_contents(text, index_files)?;
        normalize_provider_indexes(
            &contents.packages,
            &mut contents.by_file,
            &mut contents.by_path,
        );
        let texmf_root = database
            .path
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        Ok(Self {
            packages: contents.packages,
            by_file: contents.by_file,
            by_path: contents.by_path,
            texmf_root,
            release: contents.release,
            snapshot_override: None,
            metadata_digest: database.digest.clone(),
            origin: None,
            pinned: None,
        })
    }

    /// Project a pqty registry snapshot into an index.
    ///
    /// Packages imported from TeX Live are always available. Community
    /// packages take part in filename lookup only when the project selected
    /// them, directly or as a dependency of a selected package; everything else
    /// is kept as a suggestion. A selected package owns its filenames even when
    /// the distribution ships the same name.
    pub(crate) fn from_snapshot(
        snapshot: RegistrySnapshot,
        record: Registry,
        selected: Vec<(Selection, Release)>,
        offline: bool,
        allow_insecure: bool,
    ) -> Result<Self, PqtyError> {
        let mut releases = snapshot.packages;
        let mut suggestions = snapshot.superseded;
        let (selections, chosen) = apply_selections(selected, &mut releases);
        let admitted = admitted_community_packages(&chosen, &releases)?;

        let mut packages = BTreeMap::new();
        let mut by_file = BTreeMap::<String, Vec<String>>::new();
        let mut by_path = BTreeMap::<String, Vec<String>>::new();
        for (name, release) in &releases {
            packages.insert(name.clone(), index_package(release)?);
            let available = release.origin == ReleaseOrigin::Texlive || admitted.contains(name);
            for path in &release.files {
                let file = basename(path).to_string();
                if available {
                    by_file.entry(file).or_default().push(name.clone());
                    by_path.entry(path.clone()).or_default().push(name.clone());
                } else {
                    suggestions.entry(file).or_default().push(name.clone());
                }
            }
        }
        normalize_provider_indexes(&packages, &mut by_file, &mut by_path);
        for owners in by_file.values_mut().chain(by_path.values_mut()) {
            // Prefer the project's explicit choice, then the distribution.
            if owners.iter().any(|owner| chosen.contains(owner)) {
                owners.retain(|owner| chosen.contains(owner));
            } else if owners.iter().any(|owner| !admitted.contains(owner)) {
                owners.retain(|owner| !admitted.contains(owner));
            }
        }
        for requests in suggestions.values_mut() {
            requests.sort();
            requests.dedup();
        }
        Ok(Self {
            packages,
            by_file,
            by_path,
            texmf_root: None,
            release: None,
            snapshot_override: None,
            metadata_digest: record.metadata_digest.clone().unwrap_or_default(),
            origin: None,
            pinned: Some(PinnedRegistry {
                record,
                layered: false,
                offline,
                allow_insecure,
                releases,
                selections,
                suggestions,
            }),
        })
    }

    /// Add the community packages of a pqty registry to a TeX Live database.
    ///
    /// The database keeps its identity, its files, and its version of every
    /// package. The rules of [`Self::from_snapshot`] decide which community
    /// packages take part in filename lookup.
    pub(crate) fn with_community(
        mut self,
        snapshot: RegistrySnapshot,
        record: Registry,
        selected: Vec<(Selection, Release)>,
        offline: bool,
        allow_insecure: bool,
    ) -> Result<Self, PqtyError> {
        let mut releases = snapshot.packages;
        releases.retain(|_, release| release.origin == ReleaseOrigin::Community);
        for (selection, release) in &selected {
            if release.origin == ReleaseOrigin::Texlive {
                return Err(PqtyError::Usage(format!(
                    "{} belongs to TeX Live, whose database already decides its version; remove it from [packages], or do not name a database",
                    selection.package
                )));
            }
        }
        let (selections, chosen) = apply_selections(selected, &mut releases);
        let admitted = admitted_community_packages(&chosen, &releases)?;
        let mut suggestions = snapshot.superseded;
        for (name, release) in &releases {
            let available = admitted.contains(name);
            if self.packages.contains_key(name) {
                if available {
                    return Err(PqtyError::Usage(format!(
                        "TeX Live now ships its own {name}; remove it from the selected packages"
                    )));
                }
                continue;
            }
            if available {
                self.packages.insert(name.clone(), index_package(release)?);
            }
            for path in &release.files {
                let file = basename(path).to_string();
                if !available {
                    suggestions.entry(file).or_default().push(name.clone());
                    continue;
                }
                for (owners, key) in [(&mut self.by_file, file), (&mut self.by_path, path.clone())]
                {
                    let owners = owners.entry(key).or_default();
                    if chosen.contains(name) {
                        owners.retain(|owner| chosen.contains(owner));
                    }
                    // A dependency gives way to the project's own choice and
                    // to the distribution, but never hides another one.
                    if chosen.contains(name)
                        || owners
                            .iter()
                            .all(|owner| releases.contains_key(owner) && !chosen.contains(owner))
                    {
                        owners.push(name.clone());
                    }
                    owners.sort();
                    owners.dedup();
                }
            }
        }
        for requests in suggestions.values_mut() {
            requests.sort();
            requests.dedup();
        }
        // What is left names the packages that come from this registry.
        releases.retain(|name, _| admitted.contains(name));
        self.pinned = Some(PinnedRegistry {
            record,
            layered: true,
            offline,
            allow_insecure,
            releases,
            selections,
            suggestions,
        });
        Ok(self)
    }

    /// Registry packages that ship `file` but were not selected by the project,
    /// as `name` or `name@version` requests. Empty when the file is available.
    pub(crate) fn suggestions(&self, file: &str) -> &[String] {
        self.pinned
            .as_ref()
            .filter(|_| !self.by_file.contains_key(file))
            .and_then(|pinned| pinned.suggestions.get(file))
            .map_or(&[], Vec::as_slice)
    }

    /// Providers that ship a file by its exact basename.
    pub fn providers_of_file(&self, filename: &str) -> Vec<&str> {
        self.by_file
            .get(filename)
            .into_iter()
            .flatten()
            .filter(|provider| {
                self.packages
                    .get(provider.as_str())
                    .is_some_and(IndexPackage::belongs_to_package_layer)
            })
            .map(String::as_str)
            .collect()
    }

    /// Installed distribution databases can describe a larger upstream
    /// collection than the OS package actually placed on disk. Restrict a
    /// local index to its observable files so resolution never selects an
    /// absent provider and the registry identity records that installed
    /// ownership subset.
    pub(crate) fn retain_installed_runfiles(&mut self) {
        let Some(texmf_root) = self.texmf_root.as_ref() else {
            return;
        };
        let mut installed = InstalledFiles::default();
        for package in self.packages.values_mut() {
            package.runfiles.retain(|runfile| {
                let (placement, _) = normalize_runfile(runfile);
                installed.contains(&texmf_root.join(placement))
            });
            package.font_maps.retain(|map_name| {
                package
                    .runfiles
                    .iter()
                    .any(|runfile| basename(runfile) == map_name)
            });
        }

        self.by_file.clear();
        self.by_path.clear();
        let mut digest = Sha256::new();
        digest.update(self.metadata_digest.as_bytes());
        for (provider, package) in &self.packages {
            digest.update(provider.as_bytes());
            for runfile in &package.runfiles {
                digest.update(normalize_runfile(runfile).1.as_bytes());
            }
            index_runfiles(
                &package.runfiles,
                provider,
                &mut self.by_file,
                &mut self.by_path,
            );
        }
        normalize_provider_indexes(&self.packages, &mut self.by_file, &mut self.by_path);
        self.metadata_digest = format!("sha256:{}", hex::encode(digest.finalize()));
    }

    /// Unique provider that ships a file by its exact basename.
    #[must_use]
    pub fn provider_of_file(&self, filename: &str) -> Option<&str> {
        let providers = self.providers_of_file(filename);
        (providers.len() == 1)
            .then(|| providers.first().copied())
            .flatten()
    }

    /// Providers that ship an exact normalized TDS path.
    pub fn providers_of_path(&self, path: &str) -> Vec<&str> {
        let path = path
            .strip_prefix("RELOC/")
            .or_else(|| path.strip_prefix("texmf-dist/"))
            .unwrap_or(path);
        self.by_path
            .get(path)
            .into_iter()
            .flatten()
            .filter(|provider| {
                self.packages
                    .get(provider.as_str())
                    .is_some_and(IndexPackage::belongs_to_package_layer)
            })
            .map(String::as_str)
            .collect()
    }

    /// Unique provider that ships an exact normalized TDS path.
    #[must_use]
    pub fn provider_of_path(&self, path: &str) -> Option<&str> {
        let providers = self.providers_of_path(path);
        (providers.len() == 1)
            .then(|| providers.first().copied())
            .flatten()
    }

    /// SHA-256 identity of the parsed package database.
    #[must_use]
    pub fn metadata_digest(&self) -> &str {
        &self.metadata_digest
    }
}

impl PackageRegistry for TlpdbIndex {
    fn providers_of(&self, stem: &str, extensions: &[&str]) -> Vec<&str> {
        let mut providers = BTreeSet::new();
        for extension in extensions {
            if let Some(candidates) = self.by_file.get(&format!("{stem}.{extension}")) {
                providers.extend(candidates.iter().filter_map(|provider| {
                    self.packages
                        .get(provider)
                        .is_some_and(IndexPackage::belongs_to_package_layer)
                        .then_some(provider.as_str())
                }));
            }
        }
        providers.into_iter().collect()
    }

    fn providers_of_file(&self, filename: &str) -> Vec<&str> {
        TlpdbIndex::providers_of_file(self, filename)
    }

    fn font_file_candidates<'a>(&'a self, stem: &str) -> Vec<(&'a str, &'a str)> {
        let mut candidates = Vec::new();
        for (filename, providers) in &self.by_file {
            let path = Path::new(filename);
            let Some(candidate_stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if candidate_stem.eq_ignore_ascii_case(stem)
                && matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "otf" | "ttf" | "ttc"
                )
            {
                candidates.extend(
                    providers
                        .iter()
                        .filter(|provider| {
                            self.packages
                                .get(provider.as_str())
                                .is_some_and(IndexPackage::belongs_to_package_layer)
                        })
                        .map(|provider| (filename.as_str(), provider.as_str())),
                );
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates
    }

    fn providers_of_path(&self, path: &str) -> Vec<&str> {
        TlpdbIndex::providers_of_path(self, path)
    }

    fn package(&self, provider: &str) -> Option<&IndexPackage> {
        self.packages.get(provider)
    }

    fn release(&self, provider: &str) -> Option<&Release> {
        self.pinned.as_ref()?.releases.get(provider)
    }

    fn selections(&self) -> &[Selection] {
        self.pinned
            .as_ref()
            .map_or(&[], |pinned| pinned.selections.as_slice())
    }

    fn providers_of_font(&self, name: &str) -> Vec<(String, String)> {
        let key = crate::source::font_key(name);
        self.by_file
            .iter()
            .filter(|(file, _)| crate::source::is_font_file(file, &key))
            .flat_map(|(file, owners)| {
                owners
                    .iter()
                    .map(move |owner| (owner.clone(), file.clone()))
            })
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect()
    }

    fn registries(&self) -> Vec<Registry> {
        let mut registries = vec![self.registry()];
        if let Some(pinned) = self.pinned.as_ref().filter(|pinned| pinned.layered) {
            registries.push(pinned.record.clone());
        }
        registries
    }

    fn registry_of(&self, provider: &str) -> Registry {
        match &self.pinned {
            Some(pinned) if pinned.releases.contains_key(provider) => pinned.record.clone(),
            _ => self.registry(),
        }
    }

    fn registry(&self) -> Registry {
        if let Some(pinned) = self.pinned.as_ref().filter(|pinned| !pinned.layered) {
            return pinned.record.clone();
        }
        match &self.origin {
            Some(base) => Registry {
                id: "tlnet".to_string(),
                kind: RegistryKind::Tlnet,
                url: base.clone(),
                snapshot: self
                    .snapshot_override
                    .clone()
                    .or_else(|| self.release.clone()),
                metadata_digest: Some(self.metadata_digest.clone()),
            },
            None => Registry {
                id: "texlive-local".to_string(),
                kind: RegistryKind::Tlnet,
                url: self.texmf_root.as_ref().map_or_else(
                    || "texlive-local".to_string(),
                    |root| format!("file://{}", root.display()),
                ),
                snapshot: self
                    .snapshot_override
                    .clone()
                    .or_else(|| self.release.clone()),
                metadata_digest: Some(self.metadata_digest.clone()),
            },
        }
    }
}

/// Put the selected releases into `releases`, and return the sorted selections
/// with the names of their packages.
fn apply_selections(
    selected: Vec<(Selection, Release)>,
    releases: &mut BTreeMap<String, Release>,
) -> (Vec<Selection>, BTreeSet<String>) {
    let mut selections = Vec::with_capacity(selected.len());
    let mut chosen = BTreeSet::new();
    for (selection, release) in selected {
        releases.insert(selection.package.clone(), release);
        chosen.insert(selection.package.clone());
        selections.push(selection);
    }
    selections.sort();
    (selections, chosen)
}

/// Selected community packages and the community packages they depend on.
fn admitted_community_packages(
    chosen: &BTreeSet<String>,
    releases: &BTreeMap<String, Release>,
) -> Result<BTreeSet<String>, PqtyError> {
    let mut admitted = BTreeSet::new();
    let mut queue = chosen.iter().cloned().collect::<Vec<_>>();
    while let Some(name) = queue.pop() {
        let release = releases.get(&name).ok_or_else(|| {
            PqtyError::Usage(format!("package {name} is absent from the registry"))
        })?;
        if release.origin == ReleaseOrigin::Community && admitted.insert(name) {
            queue.extend(release.dependencies.iter().cloned());
        }
    }
    Ok(admitted)
}

fn index_package(release: &Release) -> Result<IndexPackage, PqtyError> {
    let mut package = IndexPackage {
        version: release.label(),
        category: release.category.clone(),
        depends: release.dependencies.clone(),
        font_maps: Vec::new(),
        font_map_declarations: Vec::new(),
        hyphenation: Vec::new(),
        // The prefix marks a TEXMF file regardless of its first directory.
        runfiles: release
            .files
            .iter()
            .map(|file| format!("texmf-dist/{file}"))
            .collect(),
        container_checksum: None,
        container_size: None,
    };
    for action in &release.actions {
        package
            .font_map_declarations
            .extend(super::font_map::parse_font_map(action)?);
        package
            .hyphenation
            .extend(super::language::parse_add_hyphen(action)?);
        package.font_maps.extend(parse_font_map_action(action));
    }
    Ok(package)
}

fn parse_font_map_action(action: &str) -> Option<String> {
    let mut fields = action.split_whitespace();
    let command = fields.next()?;
    if !matches!(command, "addMap" | "addMixedMap") {
        return None;
    }
    let map = fields.next()?;
    (Path::new(map)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("map")))
    .then(|| map.to_string())
}

pub(crate) fn locate_tlpdb() -> Option<PathBuf> {
    if let Ok(output) = std::process::Command::new("kpsewhich")
        .arg("-var-value=TEXMFROOT")
        .output()
        && output.status.success()
    {
        let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !root.is_empty() {
            let candidate = Path::new(&root).join("tlpkg/texlive.tlpdb");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for candidate in [
        "/usr/share/tlpkg/texlive.tlpdb",
        "/usr/share/texlive/tlpkg/texlive.tlpdb",
    ] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

#[cfg(all(test, unix))]
mod installed_files_tests {
    use super::InstalledFiles;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn directory_snapshot_matches_file_lookup_for_links_and_special_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs::create_dir_all(root.join("directory.sty")).unwrap();
        fs::write(root.join("file.sty"), "package").unwrap();
        symlink("file.sty", root.join("link.sty")).unwrap();
        symlink("absent", root.join("broken.sty")).unwrap();
        symlink("directory.sty", root.join("directory-link.sty")).unwrap();
        symlink(".", root.join("alias")).unwrap();
        let mut installed = InstalledFiles::default();
        for relative in [
            "file.sty",
            "link.sty",
            "broken.sty",
            "directory.sty",
            "directory-link.sty",
            "absent.sty",
            "missing/absent.sty",
            "alias/file.sty",
            "file.sty/not-a-directory.sty",
        ] {
            let path = root.join(relative);
            assert_eq!(installed.contains(&path), path.is_file(), "{relative}");
        }
    }

    #[test]
    fn exhausted_directory_budget_falls_back_to_file_lookup() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let path = root.join("package.sty");
        fs::write(&path, "package").unwrap();
        let mut installed = InstalledFiles {
            remaining_entries: 0,
            ..InstalledFiles::default()
        };
        assert!(installed.contains(&path));
        assert!(!installed.contains(&root.join("missing.sty")));
    }

    #[test]
    fn searchable_unlistable_directory_falls_back_to_file_lookup() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let path = root.join("package.sty");
        fs::write(&path, "package").unwrap();
        fs::set_permissions(root, fs::Permissions::from_mode(0o111)).unwrap();
        let expected = path.is_file();
        let actual = InstalledFiles::default().contains(&path);
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(actual, expected);
    }
}
