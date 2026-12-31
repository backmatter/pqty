//! Read a published pqty registry from an HTTPS host or a local directory.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use super::http::{
    HttpGetOutcome, get_with_retry, get_with_safe_redirects_classified, read_bounded,
    validate_remote_url,
};
use super::registry_cache::default_cache_dir;
use crate::registry::{
    DEFAULT_REGISTRY, PublicKey, check_current, read_local_root, read_signed_root, unix_time,
};
use crate::{
    MAX_TLPDB_COMPRESSED_BYTES, MAX_TLPDB_EXPANDED_BYTES, PackageHistory, PackageRequest,
    PqtyError, Registry, RegistryKind, RegistryRoot, RegistrySnapshot, Release, Selection,
    SnapshotReference, TlpdbIndex, progress, validate_provider_identifier, write_creating_parent,
};

/// Some packages, and the names of their files if not all are wanted.
type Beside = (TlpdbIndex, Option<BTreeSet<String>>);

/// A snapshot, its identity for locks, and the releases a project selected.
type Selected = (Registry, RegistrySnapshot, Vec<(Selection, Release)>);

const ROOT: &str = "registry.json";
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

    /// The registry to use when nothing names one. `PQTY_REGISTRY` replaces it,
    /// for example with a mirror inside an organisation.
    pub(crate) fn default_registry(allow_insecure: bool) -> Result<Self, PqtyError> {
        match std::env::var("PQTY_REGISTRY") {
            Ok(value) if !value.is_empty() => Self::parse(&value, allow_insecure),
            _ => Ok(Self::Url(DEFAULT_REGISTRY.to_string())),
        }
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
                .map_err(|()| {
                    PqtyError::usage(format!("unusable registry path {}", path.display()))
                }),
        }
    }
}

/// Fetches, verifies, and caches registry documents.
pub(crate) struct RegistryClient {
    location: RegistryLocation,
    keys: Vec<PublicKey>,
    cache: PathBuf,
    offline: bool,
    allow_insecure: bool,
    /// Seconds since 1970, fixed for the lifetime of the client.
    now: u64,
    /// Whether to try again when the host does not answer.
    retry: bool,
}

/// Hex digits of a digest that name a cached file or directory. Two complete
/// digests in one path exceed the 260 characters that Windows allows.
const CACHE_NAME_LENGTH: usize = 32;

/// Which packages of a snapshot a client needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// All of them.
    Complete,
    /// Only those from outside TeX Live.
    Community,
}

impl Scope {
    fn document(self, snapshot: &str) -> String {
        match self {
            Self::Complete => format!("snapshots/{snapshot}.json.gz"),
            Self::Community => format!("snapshots/{snapshot}.community.json.gz"),
        }
    }

    fn digest(self, reference: &SnapshotReference) -> &str {
        match self {
            Self::Complete => &reference.digest,
            Self::Community => &reference.community.digest,
        }
    }
}

impl RegistryClient {
    /// `keys` may sign the registry; without any, the built-in ones may.
    pub(crate) fn new(
        location: RegistryLocation,
        keys: &[PublicKey],
        offline: bool,
        allow_insecure: bool,
    ) -> Result<Self, PqtyError> {
        Self::with_cache(
            location,
            keys,
            &default_cache_dir(),
            offline,
            allow_insecure,
            unix_time(),
        )
    }

    pub(crate) fn with_cache(
        location: RegistryLocation,
        keys: &[PublicKey],
        cache: &Path,
        offline: bool,
        allow_insecure: bool,
        now: u64,
    ) -> Result<Self, PqtyError> {
        let key = hex::encode(Sha256::digest(location.url()?.as_bytes()));
        let key = &key[..CACHE_NAME_LENGTH];
        Ok(Self {
            location,
            keys: if keys.is_empty() {
                PublicKey::defaults()?
            } else {
                keys.to_vec()
            },
            cache: cache.join("registries").join(key),
            offline,
            allow_insecure,
            now,
            retry: true,
        })
    }

    /// Give up after one attempt, for lookups that nothing depends on.
    pub(crate) fn without_retries(mut self) -> Self {
        self.retry = false;
        self
    }

    /// The registry entry point. A reader that already knows `snapshot` can use
    /// a cached entry point, because published snapshots never change.
    pub(crate) fn root(&self, snapshot: Option<&str>) -> Result<RegistryRoot, PqtyError> {
        let RegistryLocation::Url(url) = &self.location else {
            return read_local_root(&self.fetch(ROOT, MAX_ROOT_BYTES)?);
        };
        // A cached index is checked like a fetched one: other programs can
        // write to the cache directory.
        let cached = self
            .cached_bytes(ROOT, MAX_ROOT_BYTES)?
            .and_then(|bytes| read_signed_root(&bytes, &self.keys, url).ok());
        if let Some(root) = &cached
            && (self.offline || snapshot.is_some_and(|id| root.snapshots.contains_key(id)))
        {
            return Ok(root.clone());
        }
        let bytes = match self.fetch(ROOT, MAX_ROOT_BYTES) {
            Ok(bytes) => bytes,
            Err(error) => {
                if let Some(root) = cached
                    && check_current(&root, url, self.now).is_ok()
                {
                    eprintln!("pqty: {error}; using the cached registry index");
                    return Ok(root);
                }
                return Err(error);
            }
        };
        let root = read_signed_root(&bytes, &self.keys, url)?;
        if let Some(previous) = cached {
            if let Some(id) = previous
                .snapshots
                .iter()
                .find(|(id, reference)| {
                    root.snapshots
                        .get(*id)
                        .is_some_and(|current| current != *reference)
                })
                .map(|(id, _)| id)
            {
                return Err(PqtyError::usage(format!(
                    "registry {} changed the published snapshot {id}; refusing to use it",
                    root.id
                )));
            }
            // A cache on the way may lag behind. Never go back to its copy.
            if root.signed_at < previous.signed_at {
                check_current(&previous, url, self.now)?;
                eprintln!(
                    "pqty: {url} answered with an older registry index than before; keeping the newer one"
                );
                return Ok(previous);
            }
        }
        check_current(&root, url, self.now)?;
        self.store(ROOT, &bytes)?;
        Ok(root)
    }

    /// Load a snapshot, or the newest one, with the project's selections.
    pub(crate) fn load(
        &self,
        snapshot: Option<&str>,
        requests: &[PackageRequest],
    ) -> Result<TlpdbIndex, PqtyError> {
        let (record, document, selected) = self.select(snapshot, requests, Scope::Complete)?;
        TlpdbIndex::from_snapshot(
            document,
            record,
            selected,
            self.offline,
            self.allow_insecure,
        )
    }

    /// Add the project's selections to a TeX Live database.
    pub(crate) fn load_over(
        &self,
        texlive: TlpdbIndex,
        snapshot: Option<&str>,
        requests: &[PackageRequest],
    ) -> Result<TlpdbIndex, PqtyError> {
        let (record, document, selected) = self.select(snapshot, requests, Scope::Community)?;
        texlive.with_community(
            document,
            record,
            selected,
            self.offline,
            self.allow_insecure,
        )
    }

    /// Every package that `texlive` lacks and that everybody may pass on: the
    /// current releases, and then the older ones with files that no current one
    /// has, and these files.
    pub(crate) fn beside(
        &self,
        texlive: &TlpdbIndex,
        snapshot: Option<&str>,
    ) -> Result<Vec<Beside>, PqtyError> {
        let (_, document) = self.open_scope(snapshot, Scope::Community)?;
        let is_wanted = |request: &PackageRequest| -> Result<bool, PqtyError> {
            let is_new = !texlive.packages.contains_key(&request.name);
            Ok(is_new && self.release(&document, request)?.is_redistributable())
        };
        let mut current = Vec::new();
        for name in document.packages.keys() {
            let request = PackageRequest::parse(name)?;
            if is_wanted(&request)? {
                current.push(request);
            }
        }
        let mut older = BTreeMap::<&str, BTreeSet<String>>::new();
        for (file, requests) in &document.superseded {
            if let Some(request) = requests.last() {
                older.entry(request).or_default().insert(file.clone());
            }
        }
        let mut found = vec![(current, None)];
        for (request, files) in older {
            let request = PackageRequest::parse(request)?;
            if is_wanted(&request)? {
                found.push((vec![request], Some(files)));
            }
        }
        let load = |(requests, files): (Vec<_>, _)| {
            let index = self.load_over(texlive.emptied(), snapshot, &requests)?;
            Ok((index, files))
        };
        found.into_iter().map(load).collect()
    }

    fn select(
        &self,
        snapshot: Option<&str>,
        requests: &[PackageRequest],
        scope: Scope,
    ) -> Result<Selected, PqtyError> {
        let (record, document) = self.open_scope(snapshot, scope)?;
        let mut selected = Vec::with_capacity(requests.len());
        for request in requests {
            let release = self.release(&document, request)?;
            selected.push((release.selection(&request.name)?, release));
        }
        self.locate(record, document, selected)
    }

    /// The chosen snapshot, or the newest one.
    pub(crate) fn open(&self, snapshot: Option<&str>) -> Result<RegistrySnapshot, PqtyError> {
        Ok(self.open_scope(snapshot, Scope::Complete)?.1)
    }

    /// The same without the packages imported from TeX Live.
    pub(crate) fn open_community(&self) -> Result<RegistrySnapshot, PqtyError> {
        Ok(self.open_scope(None, Scope::Community)?.1)
    }

    fn open_scope(
        &self,
        snapshot: Option<&str>,
        scope: Scope,
    ) -> Result<(Registry, RegistrySnapshot), PqtyError> {
        let snapshot = snapshot.filter(|id| *id != "latest");
        let root = self.root(snapshot)?;
        let id = snapshot.unwrap_or(&root.latest);
        let reference = root.snapshots.get(id).ok_or_else(|| {
            PqtyError::usage(format!(
                "registry {} has no snapshot {id}; the newest is {}",
                root.id, root.latest
            ))
        })?;
        let digest = scope.digest(reference);
        let document = self.snapshot(id, digest, scope)?;
        let record = Registry {
            id: root.id.clone(),
            kind: RegistryKind::Pqty,
            url: self.location.url()?,
            snapshot: Some(id.to_string()),
            metadata_digest: Some(digest.to_string()),
        };
        Ok((record, document))
    }

    /// Reload exactly what a lock records, on top of the TeX Live database it
    /// names if it has one. The lock identifies every document by digest, so
    /// this needs no index and works after its signature expired.
    pub(crate) fn load_locked(
        &self,
        texlive: Option<TlpdbIndex>,
        registry: &Registry,
        selections: &[Selection],
    ) -> Result<TlpdbIndex, PqtyError> {
        let (Some(snapshot), Some(digest)) = (&registry.snapshot, &registry.metadata_digest) else {
            return Err(PqtyError::usage(
                "the lock does not identify a registry snapshot",
            ));
        };
        let scope = if texlive.is_some() {
            Scope::Community
        } else {
            Scope::Complete
        };
        let document = self.snapshot(snapshot, digest, scope)?;
        let mut selected = Vec::with_capacity(selections.len());
        for selection in selections {
            let release = match document.packages.get(&selection.package) {
                Some(release) if release.sequence == selection.sequence => release.clone(),
                _ => self.recorded(
                    &selection.package,
                    &selection.version,
                    selection.sequence,
                    &selection.digest,
                )?,
            };
            if release.digest()? != selection.digest {
                return Err(changed_release(&selection.package, &selection.version));
            }
            selected.push((selection.clone(), release));
        }
        let (record, document, selected) = self.locate(registry.clone(), document, selected)?;
        match texlive {
            Some(texlive) => texlive.with_community(
                document,
                record,
                selected,
                self.offline,
                self.allow_insecure,
            ),
            None => TlpdbIndex::from_snapshot(
                document,
                record,
                selected,
                self.offline,
                self.allow_insecure,
            ),
        }
    }

    /// The release a request selects: the snapshot's own unless another exact
    /// version is asked for.
    pub(crate) fn release(
        &self,
        snapshot: &RegistrySnapshot,
        request: &PackageRequest,
    ) -> Result<Release, PqtyError> {
        let current = snapshot.packages.get(&request.name).ok_or_else(|| {
            PqtyError::usage(format!(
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
        let Some((sequence, older)) = snapshot.older_version(&request.name, version) else {
            let mut known = vec![current.version.as_str()];
            known.extend(
                snapshot
                    .older
                    .get(&request.name)
                    .into_iter()
                    .flat_map(|releases| releases.values().rev())
                    .map(|release| release.version.as_str()),
            );
            known.dedup();
            known.truncate(10);
            return Err(PqtyError::usage(format!(
                "package {} has no version {version}; available: {}",
                request.name,
                known.join(", ")
            )));
        };
        self.recorded(&request.name, version, sequence, &older.digest)
    }

    /// The release that a snapshot or a lock identifies by its digest. A cached
    /// history is as good as a new one when it has that very record.
    fn recorded(
        &self,
        name: &str,
        version: &str,
        sequence: u64,
        digest: &str,
    ) -> Result<Release, PqtyError> {
        let find = |history: PackageHistory| {
            history
                .releases
                .into_iter()
                .find(|release| release.sequence == sequence)
        };
        let genuine = |release: &Release| release.digest().is_ok_and(|actual| actual == digest);
        let cached = self
            .cached_bytes(&history_path(name), MAX_HISTORY_BYTES)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .and_then(find)
            .filter(genuine);
        if let Some(release) = cached {
            return Ok(release);
        }
        let release = find(self.history(name)?).ok_or_else(|| {
            PqtyError::usage(format!("registry no longer has {name} release {sequence}"))
        })?;
        if genuine(&release) {
            Ok(release)
        } else {
            Err(changed_release(name, version))
        }
    }

    /// The release history of one package. It is not signed: compare a record
    /// with the digest that a snapshot or a lock gives before using it.
    pub(crate) fn history(&self, name: &str) -> Result<PackageHistory, PqtyError> {
        validate_provider_identifier(name, "registry package")?;
        let relative = history_path(name);
        let history: PackageHistory = if self.offline && self.is_remote() {
            let bytes = self
                .cached_bytes(&relative, MAX_HISTORY_BYTES)?
                .ok_or_else(|| {
                    PqtyError::usage(format!("offline mode requires cached releases of {name}"))
                })?;
            serde_json::from_slice(&bytes)?
        } else {
            let bytes = self.fetch(&relative, MAX_HISTORY_BYTES)?;
            let history = serde_json::from_slice(&bytes)?;
            self.store(&relative, &bytes)?;
            history
        };
        history.validate()?;
        if history.name != name {
            return Err(PqtyError::usage(format!(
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

    /// Make every download location absolute.
    fn locate(
        &self,
        record: Registry,
        mut document: RegistrySnapshot,
        mut selected: Vec<(Selection, Release)>,
    ) -> Result<Selected, PqtyError> {
        let base = self.location.url()?;
        for url in document
            .packages
            .values_mut()
            .chain(selected.iter_mut().map(|(_, release)| release))
            .flat_map(|release| &mut release.artifacts)
            .flat_map(|artifact| &mut artifact.urls)
        {
            *url = artifact_url(&base, url)?;
        }
        Ok((record, document, selected))
    }

    fn snapshot(
        &self,
        id: &str,
        digest: &str,
        scope: Scope,
    ) -> Result<RegistrySnapshot, PqtyError> {
        validate_provider_identifier(id, "registry snapshot")?;
        let hex = digest.trim_start_matches("sha256:");
        // The name only finds the document: its full digest is checked below.
        let name = &hex[..CACHE_NAME_LENGTH.min(hex.len())];
        let cached = self.cache.join("snapshots").join(format!("{name}.json"));
        let bytes = match super::http::read_file_bounded(&cached, MAX_TLPDB_EXPANDED_BYTES) {
            Ok(bytes) if hex::encode(Sha256::digest(&bytes)) == hex => bytes,
            _ => {
                let relative = scope.document(id);
                let compressed = self.fetch(&relative, MAX_TLPDB_COMPRESSED_BYTES)?;
                let bytes = read_bounded(
                    flate2::read::GzDecoder::new(compressed.as_slice()),
                    MAX_TLPDB_EXPANDED_BYTES,
                    &relative,
                )?;
                let actual = hex::encode(Sha256::digest(&bytes));
                if actual != hex {
                    return Err(PqtyError::usage(format!(
                        "registry snapshot {id} checksum mismatch\n  expected: {digest}\n  got:      sha256:{actual}"
                    )));
                }
                if self.is_remote() {
                    write_creating_parent(&cached, &bytes)?;
                }
                bytes
            }
        };
        let document: RegistrySnapshot = serde_json::from_slice(&bytes)?;
        document.validate()?;
        if document.snapshot != id {
            return Err(PqtyError::usage(format!(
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
            return Err(PqtyError::usage(format!(
                "offline mode requires cached registry metadata: {relative}"
            )));
        }
        let url = format!("{base}/{relative}");
        let started = |attempt| {
            progress::download_start(
                progress::DownloadCategory::Registry,
                relative,
                &url,
                attempt,
                None,
            );
        };
        let outcome = if self.retry {
            get_with_retry(&url, self.allow_insecure, None, None, started)?
        } else {
            started(1);
            get_with_safe_redirects_classified(&url, self.allow_insecure, None, None)
                .map_err(|failure| failure.error)?
        };
        match outcome {
            HttpGetOutcome::Response(response) => {
                read_bounded(response.into_body().into_reader(), limit, &url)
            }
            HttpGetOutcome::NotModified => Err(PqtyError::usage(format!(
                "fetch {url}: unexpected HTTP 304"
            ))),
        }
    }

    /// A previously fetched document. Local registries are always read afresh.
    fn cached_bytes(&self, relative: &str, limit: u64) -> Result<Option<Vec<u8>>, PqtyError> {
        let path = self.cache.join(relative);
        if !self.is_remote() || !path.is_file() {
            return Ok(None);
        }
        super::http::read_file_bounded(&path, limit).map(Some)
    }

    fn store(&self, relative: &str, bytes: &[u8]) -> Result<(), PqtyError> {
        if self.is_remote() {
            write_creating_parent(&self.cache.join(relative), bytes)
        } else {
            Ok(())
        }
    }
}

fn history_path(name: &str) -> String {
    format!("packages/{name}.json")
}

fn changed_release(package: &str, version: &str) -> PqtyError {
    PqtyError::usage(format!(
        "registry changed the published release {package}@{version}; refusing to use it"
    ))
}

/// Resolve a URL relative to the registry. Only a registry that is itself a
/// local directory may point at local files, and only below its root.
fn artifact_url(base: &str, url: &str) -> Result<String, PqtyError> {
    if url.starts_with("https://") || url.starts_with("http://") {
        return Ok(url.to_string());
    }
    if url.contains(':') || url.starts_with('/') || url.split('/').any(|part| part == "..") {
        return Err(PqtyError::usage(format!(
            "unsupported artifact location {url}"
        )));
    }
    Ok(format!("{base}/{url}"))
}
