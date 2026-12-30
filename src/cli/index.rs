//! Choose and load the package index a command resolves against.
use std::path::PathBuf;

use crate::cli::args::RemoteSelector;
use crate::registry::PublicKey;
use crate::{
    LockFile, PackageRequest, PqtyError, RegistryClient, RegistryKind, RegistryLocation,
    RegistryRequest, TlpdbIndex, load_tlpdb_index, tlpdb_identity,
};

/// Where providers come from: a TeX Live database, a pqty registry, or a
/// database with packages of a registry on top.
pub(super) enum IndexSource {
    Texlive(TexliveSource),
    Registry(RegistrySelection),
    Layered(TexliveSource, RegistrySelection),
}

/// A TeX Live package database, by default the installed one.
pub(super) struct TexliveSource {
    pub(super) tlpdb: Option<PathBuf>,
    pub(super) request: Option<RegistryRequest>,
}

impl TexliveSource {
    pub(super) fn load(&self) -> Result<TlpdbIndex, PqtyError> {
        load_tlpdb_index(self.tlpdb.clone(), self.request.as_ref(), None)
    }

    /// The database without any of its packages, by what the caller knows of it.
    pub(super) fn identity(&self, digest: &str, release: &str) -> Result<TlpdbIndex, PqtyError> {
        match &self.request {
            Some(request) => tlpdb_identity(request, digest, release),
            None => self.load(),
        }
    }
}

/// A pqty registry snapshot and the packages a project selects from it.
pub(super) struct RegistrySelection {
    pub(super) location: RegistryLocation,
    /// Keys that may sign the registry; the built-in ones when empty.
    pub(super) keys: Vec<PublicKey>,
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
            Self::Texlive(texlive) => texlive.load(),
            Self::Registry(selection) => selection
                .client()?
                .load(selection.snapshot.as_deref(), &selection.packages),
            Self::Layered(texlive, selection) => selection.client()?.load_over(
                texlive.load()?,
                selection.snapshot.as_deref(),
                &selection.packages,
            ),
        }
    }

    pub(super) fn request(&self) -> Option<&RegistryRequest> {
        match self {
            Self::Texlive(texlive) | Self::Layered(texlive, _) => texlive.request.as_ref(),
            Self::Registry(_) => None,
        }
    }
}

impl RegistrySelection {
    pub(super) fn client(&self) -> Result<RegistryClient, PqtyError> {
        RegistryClient::new(
            self.location.clone(),
            &self.keys,
            self.offline,
            self.allow_insecure,
        )
    }

    /// Whether a lock already answers this selection, so that no registry
    /// metadata has to be read. Published snapshots and releases never change.
    pub(super) fn matches(&self, lock: &LockFile) -> bool {
        let Some(registry) = lock.registries.last() else {
            return false;
        };
        registry.kind == RegistryKind::Pqty
            && self.location.url().is_ok_and(|url| url == registry.url)
            && (self.snapshot.is_none() || self.snapshot == registry.snapshot)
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
