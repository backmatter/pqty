use crate::source::{font_name, library_files};
use crate::store::install::stored_file_digest;
use crate::store::object::{
    emit_hydration_download_plan, load_store_manifest, materialize_provider,
    validate_closure_resource_limits,
};
use crate::store::{MaterializeReport, PackageByteSource};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use sha2::{Digest as _, Sha256};

use crate::{
    LockFile, LockStage, MAX_CLOSURE_EXPANDED_BYTES, PackageRegistry, ParsedCommand, PqtyError,
    beamer_theme_prefix, canonical_or_original, font_provider, resolved_from, scan_commands,
    split_names, validate_materialized_lock,
};

/// Resolve package bytes into the shared store and fill all integrity/file
/// records without creating a consumer-specific renderer tree. Remote
/// containers must contain every declared runfile; local distribution
/// snapshots record the subset actually installed.
/// Fetch or copy every provider file into the content-addressed store, attach
/// its path index and one package integrity digest to the lock, and keep the
/// per-file digest manifest in the shared store.
///
/// # Errors
///
/// Returns an error when provider bytes are unavailable, exceed configured
/// limits, fail integrity checks, or cannot be stored.
pub fn hydrate_lock(
    lock: &mut LockFile,
    index: &impl PackageRegistry,
    source: &PackageByteSource,
    store_dir: &Path,
) -> Result<MaterializeReport, PqtyError> {
    fs::create_dir_all(store_dir).map_err(|source| PqtyError::Io {
        path: store_dir.to_path_buf(),
        source,
    })?;
    let store_dir = canonical_or_original(store_dir);
    let _store_guard = super::transaction::FileGuard::store(&store_dir)?;
    let mut report = MaterializeReport::new(store_dir.clone(), None);
    let mut expanded_bytes = 0_u64;
    let mut discovery = RuntimeFileIndex::default();
    let mut repaired = BTreeSet::new();

    loop {
        validate_closure_resource_limits(lock, index)?;
        {
            let pending = lock
                .closure
                .iter()
                .filter(|entry| entry.integrity.is_none())
                .collect::<Vec<_>>();
            emit_hydration_download_plan(source, &pending)?;
        }
        for entry in lock
            .closure
            .iter_mut()
            .filter(|entry| entry.integrity.is_none())
        {
            let materialized = materialize_provider(
                index,
                &entry.provider,
                entry.source.container_checksum.as_deref(),
                entry.source.container_size,
                source,
                &store_dir,
                &mut report,
            )?;
            expanded_bytes = expanded_bytes
                .checked_add(materialized.expanded_bytes)
                .ok_or_else(|| PqtyError::Usage("closure byte count overflow".to_string()))?;
            if expanded_bytes > MAX_CLOSURE_EXPANDED_BYTES {
                return Err(PqtyError::Usage(format!(
                    "provider closure exceeds the {MAX_CLOSURE_EXPANDED_BYTES}-byte expanded-content limit"
                )));
            }
            for request in &entry.runtime_requests {
                if !materialized.files.iter().any(|file| {
                    file.tds_path == *request
                        || (!request.contains('/')
                            && Path::new(&file.tds_path)
                                .file_name()
                                .and_then(|name| name.to_str())
                                == Some(request))
                }) {
                    return Err(PqtyError::Usage(format!(
                        "provider {} is missing requested runtime file {request}",
                        entry.provider
                    )));
                }
            }
            entry.integrity = Some(materialized.integrity);
            entry.store_key = Some(materialized.store_key);
            entry.files = materialized
                .files
                .into_iter()
                .map(|file| crate::LockedFile {
                    tds_path: file.tds_path,
                    kind: file.kind,
                })
                .collect();
        }
        let discovered = match discovery.discover(lock, index, &store_dir) {
            Ok(discovered) => discovered,
            // A locked provider's content did not survive, for example after a
            // power loss. Fetch it again, once, before looking further.
            Err(DiscoveryError::Damaged { provider, reason }) => {
                if !repaired.insert(provider.clone()) {
                    return Err(reason);
                }
                repair_locked_provider(lock, &provider, index, source, &store_dir, &mut report)?;
                discovery = RuntimeFileIndex::default();
                continue;
            }
            Err(DiscoveryError::Failed(error)) => return Err(error),
        };
        if add_runtime_providers(lock, index, discovered) == 0 {
            break;
        }
    }
    if report.missing > 0 {
        return Err(PqtyError::Usage(format!(
            "cannot create an exact package environment: {} registry runfile(s) are missing",
            report.missing
        )));
    }
    reject_shadowed_files(lock, index)?;
    for (package, font) in &discovery.missing_fonts {
        eprintln!("pqty: {package} uses {}", missing_font(font));
    }
    lock.stage = LockStage::Exact;
    if let Err(error) = validate_materialized_lock(lock) {
        lock.stage = LockStage::Resolved;
        return Err(error);
    }
    Ok(report)
}

/// How to say that a font has to come from the computer.
pub(crate) fn missing_font(name: &str) -> String {
    format!(
        "the font \"{name}\", which no package ships under this name; the document needs it installed on the computer"
    )
}

fn is_community(index: &impl PackageRegistry, provider: &str) -> bool {
    index
        .release(provider)
        .is_some_and(|release| release.origin == crate::ReleaseOrigin::Community)
}

/// Unpack a provider the lock already pins into the store again.
fn repair_locked_provider(
    lock: &LockFile,
    provider: &str,
    index: &impl PackageRegistry,
    source: &PackageByteSource,
    store_dir: &Path,
    report: &mut MaterializeReport,
) -> Result<(), PqtyError> {
    let entry = lock
        .closure
        .iter()
        .find(|entry| entry.provider == provider)
        .ok_or_else(|| PqtyError::Usage(format!("provider {provider} is not locked")))?;
    let materialized = materialize_provider(
        index,
        provider,
        entry.source.container_checksum.as_deref(),
        entry.source.container_size,
        source,
        store_dir,
        report,
    )?;
    if entry.integrity.as_ref() != Some(&materialized.integrity) {
        return Err(PqtyError::Usage(format!(
            "package checksum mismatch for {provider}"
        )));
    }
    Ok(())
}

/// TeX searches a tree by basename, so a community package and another provider
/// shipping the same source filename would leave the winner to directory order.
/// TeX Live's own duplicates keep the behaviour they have there.
fn reject_shadowed_files(lock: &LockFile, index: &impl PackageRegistry) -> Result<(), PqtyError> {
    let community = |provider: &str| is_community(index, provider);
    let mut owners = BTreeMap::<&str, &str>::new();
    let mut entries = lock.closure.iter().collect::<Vec<_>>();
    entries.sort_by_key(|entry| !community(&entry.provider));
    for entry in entries {
        for file in entry.files.iter().filter(|file| {
            matches!(
                file.kind,
                crate::ResourceKind::Tex | crate::ResourceKind::Bibliography
            )
        }) {
            let name = file.tds_path.rsplit('/').next().unwrap_or_default();
            match owners.get(name) {
                Some(owner) if community(owner) && *owner != entry.provider => {
                    return Err(PqtyError::Usage(format!(
                        "packages {owner} and {} both ship {name}; a document cannot use both, so remove one with `pqty remove`",
                        entry.provider
                    )));
                }
                Some(_) => {}
                None => {
                    owners.insert(name, &entry.provider);
                }
            }
        }
    }
    Ok(())
}

enum DiscoveryError {
    /// The store content of a locked provider is missing or corrupt.
    Damaged {
        provider: String,
        reason: PqtyError,
    },
    Failed(PqtyError),
}

impl From<PqtyError> for DiscoveryError {
    fn from(error: PqtyError) -> Self {
        Self::Failed(error)
    }
}

// A hydration operation only grows its immutable provider set. Keep verified
// manifest indexes and compact parsed requests for that operation, never source
// text, a process-wide cache, or a time-based cache policy.
#[derive(Default)]
struct RuntimeFileIndex {
    closure: BTreeMap<String, String>,
    by_name: BTreeMap<String, Vec<(String, String)>>,
    by_path: BTreeMap<String, (String, String)>,
    requests: BTreeMap<String, RuntimeRequests>,
    /// Fonts that registry packages name and no provider ships, by package.
    missing_fonts: BTreeSet<(String, String)>,
}

/// What one runtime file asks for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct RuntimeRequests {
    /// Alternative filenames per request.
    files: Vec<Vec<String>>,
    /// Font names.
    fonts: BTreeSet<String>,
}

impl RuntimeFileIndex {
    fn discover(
        &mut self,
        lock: &LockFile,
        index: &impl PackageRegistry,
        store: &Path,
    ) -> Result<BTreeMap<String, RuntimeProviderDiscovery>, DiscoveryError> {
        self.extend(lock, store)?;
        let queue = initial_runtime_queue(lock, self);
        discover_from_runtime_queue(index, store, self, queue)
    }

    fn extend(&mut self, lock: &LockFile, store: &Path) -> Result<(), DiscoveryError> {
        for entry in &lock.closure {
            if let Some(identity) = self.closure.get(&entry.provider) {
                if entry.integrity.as_ref() != Some(identity) {
                    return Err(PqtyError::Usage(
                        "provider identity changed within hydration".into(),
                    )
                    .into());
                }
                continue;
            }
            let manifest =
                load_store_manifest(store, entry).map_err(|reason| DiscoveryError::Damaged {
                    provider: entry.provider.clone(),
                    reason,
                })?;
            for file in manifest.files {
                if let Some(name) = Path::new(&file.tds_path)
                    .file_name()
                    .and_then(|name| name.to_str())
                {
                    self.by_name
                        .entry(name.to_owned())
                        .or_default()
                        .push((entry.provider.clone(), file.tds_path.clone()));
                }
                self.by_path
                    .insert(file.tds_path, (entry.provider.clone(), file.digest));
            }
            self.closure.insert(
                entry.provider.clone(),
                entry
                    .integrity
                    .clone()
                    .ok_or_else(|| PqtyError::Usage("provider is not hydrated".into()))?,
            );
        }
        Ok(())
    }

    fn parsed_requests(
        &mut self,
        digest: &str,
        store: &Path,
    ) -> Result<&RuntimeRequests, PqtyError> {
        if !self.requests.contains_key(digest) {
            let digest_hex = stored_file_digest(digest)?;
            let path = store.join(&digest_hex[..2]).join(digest_hex);
            let bytes = super::http::read_file_bounded(&path, crate::MAX_ARCHIVE_ENTRY_BYTES)?;
            // Requests read from damaged bytes would lock the wrong packages.
            if hex::encode(Sha256::digest(&bytes)) != digest_hex {
                return Err(PqtyError::Usage(format!(
                    "corrupt content-addressed store object {}",
                    path.display()
                )));
            }
            // Cache only normalized, deduplicated request candidates; source
            // bytes and parser structures are released before processing more files.
            let requests = parse_runtime_requests(&String::from_utf8_lossy(&bytes));
            self.requests.insert(digest.to_owned(), requests);
        }
        Ok(&self.requests[digest])
    }
}

/// Literal package, class, and input requests of one runtime file, as
/// alternative filenames. Files hydration does not scan have none.
pub(super) fn literal_requests(path: &str, bytes: &[u8]) -> Vec<Vec<String>> {
    if !is_scannable_runtime_path(path) {
        return Vec::new();
    }
    parse_runtime_requests(&String::from_utf8_lossy(bytes)).files
}

fn parse_runtime_requests(text: &str) -> RuntimeRequests {
    let commands = scan_commands(text);
    let fonts = commands
        .iter()
        .filter_map(|(_, command)| font_name(command).map(ToString::to_string))
        .collect();
    let files = commands
        .into_iter()
        .flat_map(|(_, command)| {
            runtime_file_requests(&command)
                .into_iter()
                .filter_map(|(request, extensions)| {
                    let name = Path::new(request.trim()).file_name()?.to_str()?;
                    if name.contains(['\\', '#', '{', '}']) {
                        return None;
                    }
                    // A dot does not make an extension: LaTeX loads
                    // `\usepackage{tikzfill.image}` as `tikzfill.image.sty`.
                    let mut candidates = vec![name.to_owned()];
                    candidates.extend(
                        extensions
                            .iter()
                            .map(|extension| format!("{name}.{extension}")),
                    );
                    Some(candidates)
                })
                .collect::<Vec<_>>()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    RuntimeRequests { files, fonts }
}

fn initial_runtime_queue(lock: &LockFile, files: &RuntimeFileIndex) -> VecDeque<String> {
    let mut queue = VecDeque::new();
    for entry in &lock.closure {
        if !entry.runtime_requests.is_empty() {
            for request in &entry.runtime_requests {
                if request.contains('/') {
                    if files
                        .by_path
                        .get(request)
                        .is_some_and(|(owner, _)| owner == &entry.provider)
                    {
                        queue.push_back(request.clone());
                    }
                } else if let Some(paths) = files.by_name.get(request) {
                    queue.extend(
                        paths
                            .iter()
                            .filter(|(owner, _)| owner == &entry.provider)
                            .map(|(_, path)| path.clone()),
                    );
                }
            }
        }
        if entry.direct {
            for request in &entry.satisfies {
                for extension in ["sty", "cls", "bst"] {
                    let name = format!("{request}.{extension}");
                    if let Some(paths) = files.by_name.get(&name) {
                        queue.extend(
                            paths
                                .iter()
                                .filter(|(owner, _)| owner == &entry.provider)
                                .map(|(_, path)| path.clone()),
                        );
                    }
                }
            }
        } else if entry.runtime_requests.is_empty() {
            queue.extend(
                entry
                    .files
                    .iter()
                    .filter(|file| is_scannable_runtime_path(&file.tds_path))
                    .map(|file| file.tds_path.clone()),
            );
        }
    }
    queue
}

fn discover_from_runtime_queue(
    index: &impl PackageRegistry,
    store_dir: &Path,
    files: &mut RuntimeFileIndex,
    mut queue: VecDeque<String>,
) -> Result<BTreeMap<String, RuntimeProviderDiscovery>, DiscoveryError> {
    let mut visited = BTreeSet::new();
    let mut discovered: BTreeMap<String, RuntimeProviderDiscovery> = BTreeMap::new();
    while let Some(path) = queue.pop_front() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let Some((owner, digest)) = files.by_path.get(&path).cloned() else {
            continue;
        };
        if !is_scannable_runtime_path(&path) {
            continue;
        }
        // Re-evaluate requests against the current file index on every round;
        // only reading and parsing immutable bytes is cached.
        files
            .parsed_requests(&digest, store_dir)
            .map_err(|reason| DiscoveryError::Damaged {
                provider: owner.clone(),
                reason,
            })?;
        let requests = &files.requests[&digest];
        for candidates in &requests.files {
            let mut found_locked = false;
            for candidate in candidates {
                if let Some(paths) = files.by_name.get(candidate) {
                    queue.extend(paths.iter().map(|(_, path)| path.clone()));
                    found_locked = true;
                }
            }
            if found_locked {
                continue;
            }
            if let Some((runtime_request, provider)) = candidates.iter().find_map(|candidate| {
                index
                    .provider_of_file(candidate)
                    .map(|provider| (candidate, provider))
            }) && !files.closure.contains_key(provider)
            {
                let discovery = discovered.entry(provider.to_string()).or_default();
                discovery.parents.insert(owner.clone());
                discovery.files.insert(runtime_request.clone());
            }
        }
        // TeX Live packages name fonts for systems they adapt to. A package
        // from outside it names what its documents are set in.
        if !is_community(index, &owner) {
            continue;
        }
        for font in &requests.fonts {
            match font_provider(index, font, |provider| files.closure.contains_key(provider)) {
                Some((provider, file)) if !files.closure.contains_key(&provider) => {
                    let discovery = discovered.entry(provider).or_default();
                    discovery.parents.insert(owner.clone());
                    discovery.files.insert(file);
                }
                Some(_) => {}
                None => {
                    files.missing_fonts.insert((owner.clone(), font.clone()));
                }
            }
        }
    }
    Ok(discovered)
}

#[derive(Default)]
struct RuntimeProviderDiscovery {
    parents: BTreeSet<String>,
    files: BTreeSet<String>,
}

fn runtime_file_requests(command: &ParsedCommand) -> Vec<(String, &'static [&'static str])> {
    let mut requests = named_file_requests(command);
    requests.extend(
        library_files(command)
            .into_iter()
            .map(|file| (file, &[][..])),
    );
    requests
}

fn named_file_requests(command: &ParsedCommand) -> Vec<(String, &'static [&'static str])> {
    match command.name.as_str() {
        "input" => command
            .required
            .iter()
            .flat_map(|value| split_names(value))
            .filter(|name| {
                !name.contains(['/', '\\', '#', '{', '}'])
                    && crate::validate_tds_path(name, "literal runtime input").is_ok()
            })
            .map(|name| (name, &["tex"][..]))
            .collect(),
        "usepackage" | "RequirePackage" => command
            .required
            .iter()
            .flat_map(|value| split_names(value))
            .map(|name| (name, &["sty"][..]))
            .collect(),
        "documentclass" | "LoadClass" => command
            .required
            .iter()
            .flat_map(|value| split_names(value))
            .map(|name| (name, &["cls"][..]))
            .collect(),
        "IfFileExists" | "InputIfFileExists" => command
            .required
            .first()
            .map(|name| vec![(name.clone(), &[][..])])
            .unwrap_or_default(),
        name => beamer_theme_prefix(name).map_or_else(Vec::new, |prefix| {
            command
                .required
                .iter()
                .flat_map(|value| split_names(value))
                .map(|theme| (format!("{prefix}{theme}"), &["sty"][..]))
                .collect()
        }),
    }
}

fn is_scannable_runtime_path(path: &str) -> bool {
    matches!(
        Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str()),
        Some("tex" | "sty" | "cls" | "def" | "cfg" | "clo" | "ltx" | "mkii")
    )
}

fn add_runtime_providers(
    lock: &mut LockFile,
    index: &impl PackageRegistry,
    discovered: BTreeMap<String, RuntimeProviderDiscovery>,
) -> usize {
    let mut closure = std::mem::take(&mut lock.closure)
        .into_iter()
        .map(|entry| (entry.provider.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let before = closure.len();
    let mut queue = VecDeque::new();

    for (provider, discovery) in discovered {
        if let Some(entry) = closure.get_mut(&provider) {
            for parent in discovery.parents {
                if !entry.requested_by.contains(&parent) {
                    entry.requested_by.push(parent);
                }
            }
            for file in discovery.files {
                if !entry.runtime_requests.contains(&file) {
                    entry.runtime_requests.push(file);
                }
            }
        } else if index.package(&provider).is_some() {
            let mut entry = resolved_from(index, &provider);
            entry.requested_by.extend(discovery.parents);
            entry.runtime_requests.extend(discovery.files);
            eprintln!(
                "pqty: adding {} for runtime file {}",
                provider,
                entry.runtime_requests.join(", ")
            );
            closure.insert(provider.clone(), entry);
            queue.push_back(provider);
        }
    }

    while let Some(provider) = queue.pop_front() {
        let dependencies = closure
            .get(&provider)
            .map(|entry| entry.dependencies.clone())
            .unwrap_or_default();
        for dependency in dependencies {
            if index
                .package(&dependency)
                .is_none_or(|package| !package.belongs_to_package_layer())
            {
                continue;
            }
            if let Some(entry) = closure.get_mut(&dependency) {
                if !entry.requested_by.contains(&provider) {
                    entry.requested_by.push(provider.clone());
                }
            } else {
                let mut entry = resolved_from(index, &dependency);
                entry.requested_by.push(provider.clone());
                closure.insert(dependency.clone(), entry);
                queue.push_back(dependency);
            }
        }
    }

    let added = closure.len() - before;
    lock.closure = closure.into_values().collect();
    if added > 0 {
        lock.stage = LockStage::Resolved;
    }
    added
}

pub(crate) fn add_trace_providers(
    lock: &mut LockFile,
    index: &impl PackageRegistry,
    providers: BTreeMap<String, BTreeSet<String>>,
) {
    let mut closure = std::mem::take(&mut lock.closure)
        .into_iter()
        .map(|entry| (entry.provider.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut queue = VecDeque::new();

    for (provider, requests) in providers {
        let mut entry = resolved_from(index, &provider);
        entry.direct = true;
        entry.runtime_requests.extend(requests);
        closure.insert(provider.clone(), entry);
        queue.push_back(provider);
    }

    while let Some(provider) = queue.pop_front() {
        let dependencies = closure
            .get(&provider)
            .map(|entry| entry.dependencies.clone())
            .unwrap_or_default();
        for dependency in dependencies {
            if index
                .package(&dependency)
                .is_none_or(|package| !package.belongs_to_package_layer())
            {
                continue;
            }
            if let Some(entry) = closure.get_mut(&dependency) {
                if !entry.requested_by.contains(&provider) {
                    entry.requested_by.push(provider.clone());
                    entry.requested_by.sort();
                }
            } else {
                let mut entry = resolved_from(index, &dependency);
                entry.requested_by.push(provider.clone());
                closure.insert(dependency.clone(), entry);
                queue.push_back(dependency);
            }
        }
    }

    lock.closure = closure.into_values().collect();
    lock.stage = LockStage::Resolved;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn request_cache_reuses_content_only_inside_its_operation() {
        let store = tempfile::tempdir().unwrap();
        let bytes = br"\RequirePackage{alpha,alpha}\input plain";
        let digest = format!(
            "sha256:{}",
            super::super::object::store_reader(store.path(), &mut &bytes[..], None)
                .unwrap()
                .digest
        );
        let mut cache = RuntimeFileIndex::default();
        let requests = cache
            .parsed_requests(&digest, store.path())
            .unwrap()
            .clone();
        assert_eq!(requests.files.len(), 2);
        let hex = stored_file_digest(&digest).unwrap();
        let path = store.path().join(&hex[..2]).join(hex);
        // Hits need no second read. Fresh operations still consult the store.
        crate::tests::make_test_tree_writable(store.path());
        fs::remove_file(path).unwrap();
        assert_eq!(
            cache.parsed_requests(&digest, store.path()).unwrap(),
            &requests
        );
        assert!(
            RuntimeFileIndex::default()
                .parsed_requests(&digest, store.path())
                .is_err()
        );
    }
}
