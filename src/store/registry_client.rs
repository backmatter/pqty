//! Read a published pqty registry from an HTTPS host or a local directory.
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use super::http::{HttpGetOutcome, get_with_retry, read_bounded, validate_remote_url};
use super::registry_cache::default_cache_dir;
use crate::{
    MAX_TLPDB_COMPRESSED_BYTES, MAX_TLPDB_EXPANDED_BYTES, PackageHistory, PackageRequest,
    PqtyError, Registry, RegistryKind, RegistryRoot, RegistrySnapshot, Release, Selection,
    SnapshotReference, TlpdbIndex, atomic_write, progress, validate_provider_identifier,
};

const MAX_ROOT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_HISTORY_BYTES: u64 = 64 * 1024 * 1024;

/// Where a registry is published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RegistryLocation {
    Directory(PathBuf),
    Url(String),
}

impl RegistryLocation {
    /// Interpret a user-supplied URL or directory.
    pub(crate) fn parse(value: &str, allow_insecure: bool) -> Result<Self, PqtyError> {
        if value.starts_with("https://") || value.starts_with("http://") {
            validate_remote_url(value, allow_insecure)?;
            return Ok(Self::Url(value.trim_end_matches('/').to_string()));
        }
        let path = super::artifact::local_path(value).unwrap_or_else(|| PathBuf::from(value));
        fs::canonicalize(&path)
            .map(Self::Directory)
            .map_err(|source| PqtyError::Io { path, source })
    }

    pub(crate) fn from_lock_url(url: &str) -> Result<Self, PqtyError> {
        // Transport policy is applied again when the client fetches.
        Self::parse(url, true)
    }

    /// The URL recorded in locks.
    pub(crate) fn url(&self) -> Result<String, PqtyError> {
        match self {
            Self::Url(url) => Ok(url.clone()),
            Self::Directory(path) => url::Url::from_file_path(path)
                .map(|url| url.as_str().trim_end_matches('/').to_string())
                .map_err(|()| usage(format!("unusable registry path {}", path.display()))),
        }
    }
}

/// Fetches, verifies, and caches registry documents.
pub(crate) struct RegistryClient {
    location: RegistryLocation,
    cache: PathBuf,
    offline: bool,
    allow_insecure: bool,
}

/// Hex digits of a digest that name a cached file or directory. Two complete
/// digests in one path exceed the 260 characters that Windows allows.
const CACHE_NAME_LENGTH: usize = 32;

impl RegistryClient {
    pub(crate) fn new(
        location: RegistryLocation,
        offline: bool,
        allow_insecure: bool,
    ) -> Result<Self, PqtyError> {
        Self::with_cache(location, &default_cache_dir(), offline, allow_insecure)
    }

    pub(crate) fn with_cache(
        location: RegistryLocation,
        cache: &Path,
        offline: bool,
        allow_insecure: bool,
    ) -> Result<Self, PqtyError> {
        let key = hex::encode(Sha256::digest(location.url()?.as_bytes()));
        let key = &key[..CACHE_NAME_LENGTH];
        Ok(Self {
            location,
            cache: cache.join("registries").join(key),
            offline,
            allow_insecure,
        })
    }

    /// The registry entry point. A reader that already knows `snapshot` can use
    /// a cached entry point, because published snapshots never change.
    pub(crate) fn root(&self, snapshot: Option<&str>) -> Result<RegistryRoot, PqtyError> {
        let cached = self.cached::<RegistryRoot>("registry.json", MAX_ROOT_BYTES)?;
        if let Some(root) = &cached
            && snapshot.is_some_and(|id| root.snapshots.contains_key(id))
        {
            root.validate()?;
            return Ok(root.clone());
        }
        let bytes = self.fetch("registry.json", MAX_ROOT_BYTES)?;
        let root: RegistryRoot = serde_json::from_slice(&bytes)?;
        root.validate()?;
        if let Some(previous) = cached
            && let Some((id, _)) = previous.snapshots.iter().find(|(id, reference)| {
                root.snapshots
                    .get(*id)
                    .is_some_and(|current| current != *reference)
            })
        {
            return Err(usage(format!(
                "registry {} changed the published snapshot {id}; refusing to use it",
                root.id
            )));
        }
        self.store("registry.json", &bytes)?;
        Ok(root)
    }

    /// Load a snapshot, or the newest one, with the project's selections.
    pub(crate) fn load(
        &self,
        snapshot: Option<&str>,
        requests: &[PackageRequest],
    ) -> Result<TlpdbIndex, PqtyError> {
        let (root, id, document) = self.open(snapshot)?;
        let mut selected = Vec::with_capacity(requests.len());
        for request in requests {
            let release = self.release(&document, request)?;
            selected.push((release.selection(&request.name)?, release));
        }
        self.index(&root, &id, document, selected)
    }

    /// The registry entry point, chosen snapshot identifier, and its document.
    pub(crate) fn open(
        &self,
        snapshot: Option<&str>,
    ) -> Result<(RegistryRoot, String, RegistrySnapshot), PqtyError> {
        let snapshot = snapshot.filter(|id| *id != "latest");
        let root = self.root(snapshot)?;
        let id = snapshot.unwrap_or(&root.latest).to_string();
        let reference = root.snapshots.get(&id).ok_or_else(|| {
            usage(format!(
                "registry {} has no snapshot {id}; the newest is {}",
                root.id, root.latest
            ))
        })?;
        let document = self.snapshot(&id, reference)?;
        Ok((root, id, document))
    }

    /// Reload exactly what a lock records.
    pub(crate) fn load_locked(
        &self,
        registry: &Registry,
        selections: &[Selection],
    ) -> Result<TlpdbIndex, PqtyError> {
        let snapshot = registry
            .snapshot
            .as_deref()
            .ok_or_else(|| usage("the lock does not name a registry snapshot"))?;
        let (root, id, document) = self.open(Some(snapshot))?;
        let reference = &root.snapshots[&id];
        if Some(reference.digest.as_str()) != registry.metadata_digest.as_deref() {
            return Err(usage(format!(
                "registry snapshot {id} does not match the lock\n  locked:   {}\n  registry: {}",
                registry.metadata_digest.as_deref().unwrap_or("none"),
                reference.digest
            )));
        }
        let mut selected = Vec::with_capacity(selections.len());
        for selection in selections {
            let release = match document.packages.get(&selection.package) {
                Some(release) if release.sequence == selection.sequence => release.clone(),
                _ => self
                    .history(&selection.package)?
                    .releases
                    .into_iter()
                    .find(|release| release.sequence == selection.sequence)
                    .ok_or_else(|| {
                        usage(format!(
                            "registry no longer has {} release {}",
                            selection.package, selection.sequence
                        ))
                    })?,
            };
            if release.digest()? != selection.digest {
                return Err(usage(format!(
                    "registry changed the published release {}@{}; refusing to use it",
                    selection.package, selection.version
                )));
            }
            selected.push((selection.clone(), release));
        }
        self.index(&root, &id, document, selected)
    }

    /// The release a request selects: the snapshot's own unless another exact
    /// version is asked for.
    pub(crate) fn release(
        &self,
        snapshot: &RegistrySnapshot,
        request: &PackageRequest,
    ) -> Result<Release, PqtyError> {
        let current = snapshot.packages.get(&request.name).ok_or_else(|| {
            usage(format!(
                "registry {} has no package {}; try `pqty search`",
                snapshot.registry, request.name
            ))
        })?;
        let Some(version) = request.version.as_deref() else {
            return Ok(current.clone());
        };
        if current.version == version {
            return Ok(current.clone());
        }
        let history = self.history(&request.name)?;
        history.version(version).cloned().ok_or_else(|| {
            let mut known = history
                .releases
                .iter()
                .rev()
                .map(|release| release.version.as_str())
                .collect::<Vec<_>>();
            known.dedup();
            known.truncate(10);
            usage(format!(
                "package {} has no version {version}; available: {}",
                request.name,
                known.join(", ")
            ))
        })
    }

    /// The append-only release history of one package.
    pub(crate) fn history(&self, name: &str) -> Result<PackageHistory, PqtyError> {
        validate_provider_identifier(name, "registry package")?;
        let relative = format!("packages/{name}.json");
        let history: PackageHistory = if self.offline && self.is_remote() {
            self.cached(&relative, MAX_HISTORY_BYTES)?
                .ok_or_else(|| usage(format!("offline mode requires cached releases of {name}")))?
        } else {
            let bytes = self.fetch(&relative, MAX_HISTORY_BYTES)?;
            let history = serde_json::from_slice(&bytes)?;
            self.store(&relative, &bytes)?;
            history
        };
        history.validate()?;
        if history.name != name {
            return Err(usage(format!(
                "registry returned the wrong package for {name}"
            )));
        }
        Ok(history)
    }

    /// Published build results for one snapshot, when the registry has them.
    pub(crate) fn compatibility(&self, snapshot: &str) -> Option<serde_json::Value> {
        let bytes = self
            .fetch(&format!("compat/{snapshot}.json"), MAX_ROOT_BYTES)
            .ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn index(
        &self,
        root: &RegistryRoot,
        id: &str,
        mut document: RegistrySnapshot,
        mut selected: Vec<(Selection, Release)>,
    ) -> Result<TlpdbIndex, PqtyError> {
        let base = self.location.url()?;
        for release in document
            .packages
            .values_mut()
            .chain(selected.iter_mut().map(|(_, release)| release))
        {
            for url in release
                .artifacts
                .iter_mut()
                .flat_map(|artifact| &mut artifact.urls)
            {
                *url = artifact_url(&base, url)?;
            }
        }
        TlpdbIndex::from_snapshot(
            document,
            Registry {
                id: root.id.clone(),
                kind: RegistryKind::Pqty,
                url: base,
                snapshot: Some(id.to_string()),
                metadata_digest: Some(root.snapshots[id].digest.clone()),
            },
            selected,
            self.offline,
            self.allow_insecure,
        )
    }

    fn snapshot(
        &self,
        id: &str,
        reference: &SnapshotReference,
    ) -> Result<RegistrySnapshot, PqtyError> {
        validate_provider_identifier(id, "registry snapshot")?;
        let hex = reference.digest.trim_start_matches("sha256:");
        // The name only finds the document: its full digest is checked below.
        let name = &hex[..CACHE_NAME_LENGTH.min(hex.len())];
        let cached = self.cache.join("snapshots").join(format!("{name}.json"));
        let bytes = match super::http::read_file_bounded(&cached, MAX_TLPDB_EXPANDED_BYTES) {
            Ok(bytes) if hex::encode(Sha256::digest(&bytes)) == hex => bytes,
            _ => {
                let relative = format!("snapshots/{id}.json.gz");
                let compressed = self.fetch(&relative, MAX_TLPDB_COMPRESSED_BYTES)?;
                let bytes = read_bounded(
                    flate2::read::GzDecoder::new(compressed.as_slice()),
                    MAX_TLPDB_EXPANDED_BYTES,
                    &relative,
                )?;
                let actual = hex::encode(Sha256::digest(&bytes));
                if actual != hex {
                    return Err(usage(format!(
                        "registry snapshot {id} checksum mismatch\n  expected: {}\n  got:      sha256:{actual}",
                        reference.digest
                    )));
                }
                if self.is_remote() {
                    write_cache(&cached, &bytes)?;
                }
                bytes
            }
        };
        let document: RegistrySnapshot = serde_json::from_slice(&bytes)?;
        document.validate()?;
        if document.snapshot != id {
            return Err(usage(format!(
                "registry returned snapshot {} for {id}",
                document.snapshot
            )));
        }
        Ok(document)
    }

    fn is_remote(&self) -> bool {
        matches!(self.location, RegistryLocation::Url(_))
    }

    fn fetch(&self, relative: &str, limit: u64) -> Result<Vec<u8>, PqtyError> {
        let base = match &self.location {
            RegistryLocation::Directory(root) => {
                return super::http::read_file_bounded(&root.join(relative), limit);
            }
            RegistryLocation::Url(base) => base,
        };
        if self.offline {
            return Err(usage(format!(
                "offline mode requires cached registry metadata: {relative}"
            )));
        }
        let url = format!("{base}/{relative}");
        let outcome = get_with_retry(&url, self.allow_insecure, None, None, |attempt| {
            progress::download_start(
                progress::DownloadCategory::Registry,
                relative,
                &url,
                attempt,
                None,
            );
        })?;
        match outcome {
            HttpGetOutcome::Response(response) => {
                read_bounded(response.into_body().into_reader().by_ref(), limit, &url)
            }
            HttpGetOutcome::NotModified => Err(usage(format!("fetch {url}: unexpected HTTP 304"))),
        }
    }

    /// A previously fetched document. Local registries are always read afresh.
    fn cached<T: serde::de::DeserializeOwned>(
        &self,
        relative: &str,
        limit: u64,
    ) -> Result<Option<T>, PqtyError> {
        let path = self.cache.join(relative);
        if !self.is_remote() || !path.is_file() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(
            &super::http::read_file_bounded(&path, limit)?,
        )?))
    }

    fn store(&self, relative: &str, bytes: &[u8]) -> Result<(), PqtyError> {
        if self.is_remote() {
            write_cache(&self.cache.join(relative), bytes)
        } else {
            Ok(())
        }
    }
}

fn write_cache(path: &Path, bytes: &[u8]) -> Result<(), PqtyError> {
    let parent = crate::usable_parent(path);
    fs::create_dir_all(parent).map_err(|source| PqtyError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    atomic_write(path, bytes)
}

fn usage(message: impl Into<String>) -> PqtyError {
    PqtyError::Usage(message.into())
}

/// Resolve a URL relative to the registry. Only a registry that is itself a
/// local directory may point at local files, and only below its root.
fn artifact_url(base: &str, url: &str) -> Result<String, PqtyError> {
    if url.starts_with("https://") || url.starts_with("http://") {
        return Ok(url.to_string());
    }
    if url.contains(':') || url.starts_with('/') || url.split('/').any(|part| part == "..") {
        return Err(usage(format!("unsupported artifact location {url}")));
    }
    Ok(format!("{base}/{url}"))
}
