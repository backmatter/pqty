//! Choose and load the package index a command resolves against.
use std::path::PathBuf;

use crate::cli::args::RemoteSelector;
use crate::{
    LockFile, PackageRequest, PqtyError, RegistryClient, RegistryKind, RegistryLocation,
    RegistryRequest, TlpdbIndex, load_tlpdb_index,
};

/// Where providers come from: a TeX Live database or a pqty registry.
pub(super) enum IndexSource {
    Texlive {
        tlpdb: Option<PathBuf>,
        request: Option<RegistryRequest>,
    },
    Registry(RegistrySelection),
}

/// A pqty registry snapshot and the packages a project selects from it.
pub(super) struct RegistrySelection {
    pub(super) location: RegistryLocation,
    /// Exact snapshot, or the newest one.
    pub(super) snapshot: Option<String>,
    /// One request per package name, sorted.
    pub(super) packages: Vec<PackageRequest>,
    pub(super) offline: bool,
    pub(super) allow_insecure: bool,
}

impl IndexSource {
    pub(super) fn load(&self) -> Result<TlpdbIndex, PqtyError> {
        match self {
            Self::Texlive { tlpdb, request } => load_tlpdb_index(tlpdb.clone(), request.as_ref()),
            Self::Registry(selection) => selection
                .client()?
                .load(selection.snapshot.as_deref(), &selection.packages),
        }
    }

    pub(super) fn request(&self) -> Option<&RegistryRequest> {
        match self {
            Self::Texlive { request, .. } => request.as_ref(),
            Self::Registry(_) => None,
        }
    }
}

impl RegistrySelection {
    pub(super) fn client(&self) -> Result<RegistryClient, PqtyError> {
        RegistryClient::new(self.location.clone(), self.offline, self.allow_insecure)
    }

    /// Whether a lock already answers this selection, so that no registry
    /// metadata has to be read. Published snapshots and releases never change.
    pub(super) fn matches(&self, lock: &LockFile, expected_digest: Option<&str>) -> bool {
        let [registry] = lock.registries.as_slice() else {
            return false;
        };
        registry.kind == RegistryKind::Pqty
            && self.location.url().is_ok_and(|url| url == registry.url)
            && (self.snapshot.is_none() || self.snapshot == registry.snapshot)
            && expected_digest.is_none_or(|expected| {
                let expected = expected.strip_prefix("sha256:").unwrap_or(expected);
                registry
                    .metadata_digest
                    .as_deref()
                    .and_then(|digest| digest.strip_prefix("sha256:"))
                    == Some(expected)
            })
            && self.packages.len() == lock.selections.len()
            && self.packages.iter().all(|request| {
                lock.selections.iter().any(|selection| {
                    selection.package == request.name
                        && request
                            .version
                            .as_ref()
                            .is_none_or(|version| *version == selection.version)
                })
            })
    }
}

/// Merge requests by package name; later requests replace earlier ones.
pub(super) fn merge_requests(
    requests: impl IntoIterator<Item = PackageRequest>,
) -> Vec<PackageRequest> {
    requests
        .into_iter()
        .map(|request| (request.name.clone(), request))
        .collect::<std::collections::BTreeMap<_, _>>()
        .into_values()
        .collect()
}

impl RemoteSelector {
    /// The exact snapshot identifier, unless the newest one is wanted.
    pub(super) fn snapshot(&self) -> Option<String> {
        match self {
            Self::Latest => None,
            Self::Dated(date) => Some(date.clone()),
        }
    }
}
