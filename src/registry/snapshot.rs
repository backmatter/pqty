//! Published pqty registry documents and their projection into a package index.
//!
//! The format is specified in `docs/registry-format.md`. Published documents
//! are read forward-compatibly: unknown fields are ignored, and a document that
//! a reader must understand completely names the feature in `requires`.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::model::basename;
use crate::{
    Artifact, ArtifactFormat, MAX_CLOSURE_RUNFILES, MAX_CONTAINER_COMPRESSED_BYTES,
    MAX_PROVIDER_RUNFILES, MAX_TLPDB_PACKAGES, PqtyError, Selection, digest_bytes,
    invalid_artifact_text, lowercase_hex, validate_provider_identifier, validate_sha256_colon,
    validate_tds_path,
};

/// Schema of the registry entry point, `registry.json`.
pub const REGISTRY_ROOT_SCHEMA: &str = "pqty.registry-root/v1";
/// Schema of one immutable registry snapshot.
pub const REGISTRY_SNAPSHOT_SCHEMA: &str = "pqty.registry-snapshot/v1";
/// Schema of one package's append-only release history.
pub const REGISTRY_PACKAGE_SCHEMA: &str = "pqty.registry-package/v1";

const MAX_ARTIFACTS: usize = 64;
const MAX_ARTIFACT_URLS: usize = 16;

/// Entry point of a registry: which snapshots exist and which is newest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryRoot {
    /// Document schema, [`REGISTRY_ROOT_SCHEMA`].
    pub schema: String,
    /// Stable registry identifier, recorded in locks.
    pub id: String,
    /// Features a reader must support to use this registry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// When this document was signed, in seconds since 1970. Absent while a
    /// registry is not signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_at: Option<u64>,
    /// When readers stop choosing packages from this document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Newest snapshot.
    pub latest: String,
    /// Every published snapshot by identifier.
    pub snapshots: BTreeMap<String, SnapshotReference>,
}

/// Immutable identity of one snapshot, which is published twice: complete, and
/// with only the packages from outside TeX Live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotReference {
    /// SHA-256 of the uncompressed complete document.
    pub digest: String,
    /// Uncompressed size of the complete document in bytes.
    pub size: u64,
    /// The document without TeX Live packages, for clients that take those
    /// from a TeX Live database.
    pub community: DocumentReference,
}

/// Immutable identity of one document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentReference {
    /// SHA-256 of the uncompressed document.
    pub digest: String,
    /// Uncompressed size in bytes.
    pub size: u64,
}

/// Every package at one point in time. Published snapshots never change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrySnapshot {
    /// Document schema, [`REGISTRY_SNAPSHOT_SCHEMA`].
    pub schema: String,
    /// Identifier of the publishing registry.
    pub registry: String,
    /// Snapshot identifier, normally a UTC date.
    pub snapshot: String,
    /// Features a reader must support to use this snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Current release of every package.
    pub packages: BTreeMap<String, Release>,
    /// Files shipped only by older community releases, with the
    /// `name@version` requests that supply them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub superseded: BTreeMap<String, Vec<String>>,
    /// Releases that are not current, by package and release number. Their
    /// records are in the package histories, which nothing else authenticates.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub older: BTreeMap<String, BTreeMap<u64, OlderRelease>>,
}

/// Identity of a release that is no longer current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OlderRelease {
    /// The author's version text.
    pub version: String,
    /// [Digest](Release::digest) of the release record.
    pub digest: String,
    /// Why the release should no longer be selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<String>,
}

/// Append-only release history of one package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageHistory {
    /// Document schema, [`REGISTRY_PACKAGE_SCHEMA`].
    pub schema: String,
    /// Package name.
    pub name: String,
    /// Features a reader must support to use this package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Releases in publication order. Published records never change.
    pub releases: Vec<Release>,
    /// Release numbers that should no longer be selected, with the reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub withdrawn: BTreeMap<u64, String>,
}

/// Where a release came from, which decides whether a project must select it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReleaseOrigin {
    /// Imported from a TeX Live snapshot; available without selection.
    Texlive,
    /// Added to the registry itself; used only after explicit selection.
    Community,
}

/// One immutable package release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// The author's version text, never interpreted for ordering.
    pub version: String,
    /// Registry release number, increasing by one per release of a package.
    pub sequence: u64,
    /// UTC date on which the registry first published this release.
    pub published: String,
    /// Provenance and trust class.
    pub origin: ReleaseOrigin,
    /// TeX Live category that decides package-layer membership.
    #[serde(default = "package_category", skip_serializing_if = "is_package")]
    pub category: String,
    /// One-line description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// License identifier, or `unknown` when upstream states none.
    pub license: String,
    /// Upstream project page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// Packages required in addition to those found by scanning the files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    /// TeX Live `execute` actions such as `addMap` and `AddHyphen`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    /// Verified downloads that together supply `files`.
    pub artifacts: Vec<Artifact>,
    /// Canonical TDS path of every runtime file, sorted.
    pub files: Vec<String>,
    /// Digest over the sorted path and content manifest, when the registry
    /// has unpacked the artifacts itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    /// Fields added by later registry versions. They stay part of the digest.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

fn package_category() -> String {
    "Package".to_string()
}

fn is_package(category: &str) -> bool {
    category == "Package"
}

impl RegistryRoot {
    pub(crate) fn validate(&self) -> Result<(), PqtyError> {
        validate_document(&self.schema, REGISTRY_ROOT_SCHEMA, &self.requires)?;
        validate_provider_identifier(&self.id, "registry id")?;
        for (id, reference) in &self.snapshots {
            validate_provider_identifier(id, "registry snapshot")?;
            validate_sha256_colon(&reference.digest, "registry snapshot digest")?;
            validate_sha256_colon(&reference.community.digest, "registry snapshot digest")?;
        }
        if self.snapshots.contains_key(&self.latest) {
            Ok(())
        } else {
            Err(PqtyError::usage(format!(
                "registry {} names an unpublished latest snapshot {}",
                self.id, self.latest
            )))
        }
    }
}

impl RegistrySnapshot {
    /// Validate identities, limits, and every contained release.
    ///
    /// # Errors
    /// Rejects unsupported schemas or features and malformed releases.
    pub fn validate(&self) -> Result<(), PqtyError> {
        validate_document(&self.schema, REGISTRY_SNAPSHOT_SCHEMA, &self.requires)?;
        validate_provider_identifier(&self.registry, "registry id")?;
        validate_provider_identifier(&self.snapshot, "registry snapshot")?;
        if self.packages.len() > MAX_TLPDB_PACKAGES {
            return Err(PqtyError::usage("registry snapshot has too many packages"));
        }
        let mut files = 0_usize;
        for (name, release) in &self.packages {
            release.validate(name)?;
            files += release.files.len();
            if files > MAX_CLOSURE_RUNFILES {
                return Err(PqtyError::usage("registry snapshot has too many files"));
            }
        }
        for (file, requests) in &self.superseded {
            validate_tds_path(file, "superseded file")?;
            if requests
                .iter()
                .any(|request| PackageRequest::parse(request).is_err())
            {
                return Err(PqtyError::usage(format!(
                    "invalid superseded request for {file}"
                )));
            }
        }
        for (name, releases) in &self.older {
            validate_provider_identifier(name, "registry package")?;
            for release in releases.values() {
                validate_sha256_colon(&release.digest, "older release digest")?;
                if !valid_version(&release.version) {
                    return Err(PqtyError::usage(format!("invalid older version of {name}")));
                }
            }
        }
        Ok(())
    }

    /// Newest release of `name` with an exact author version, preferring one
    /// that has not been withdrawn. The current release is not considered.
    pub(crate) fn older_version(&self, name: &str, version: &str) -> Option<(u64, &OlderRelease)> {
        let mut matches = self
            .older
            .get(name)?
            .iter()
            .rev()
            .filter(|(_, release)| release.version == version)
            .map(|(sequence, release)| (*sequence, release));
        let newest = matches.clone().next();
        matches
            .find(|(_, release)| release.withdrawn.is_none())
            .or(newest)
    }

    /// Requests for the community packages that ship a file with this name:
    /// `name`, or `name@version` when only an older release has it.
    pub(crate) fn suppliers(&self, file: &str) -> Vec<String> {
        let mut requests = self
            .packages
            .iter()
            .filter(|(_, release)| release.origin == ReleaseOrigin::Community)
            .filter(|(_, release)| release.files.iter().any(|path| basename(path) == file))
            .map(|(name, _)| name.clone())
            .chain(self.superseded.get(file).into_iter().flatten().cloned())
            .collect::<Vec<_>>();
        requests.sort();
        requests
    }

    /// The same snapshot without the packages imported from TeX Live.
    pub(crate) fn community(&self) -> Self {
        let mut document = self.clone();
        document
            .packages
            .retain(|_, release| release.origin == ReleaseOrigin::Community);
        let packages = &document.packages;
        document.older.retain(|name, _| packages.contains_key(name));
        document
    }
}

impl PackageHistory {
    /// Validate the release order and every contained release.
    ///
    /// # Errors
    /// Rejects unsupported schemas, malformed releases, and broken numbering.
    pub fn validate(&self) -> Result<(), PqtyError> {
        validate_document(&self.schema, REGISTRY_PACKAGE_SCHEMA, &self.requires)?;
        let mut expected = 0;
        for release in &self.releases {
            release.validate(&self.name)?;
            expected += 1;
            if release.sequence != expected {
                return Err(PqtyError::usage(format!(
                    "package {} has release number {} where {expected} was expected",
                    self.name, release.sequence
                )));
            }
        }
        if self
            .withdrawn
            .keys()
            .any(|sequence| *sequence == 0 || *sequence > expected)
        {
            return Err(PqtyError::usage(format!(
                "package {} withdraws an unpublished release",
                self.name
            )));
        }
        Ok(())
    }

    /// Newest release that has not been withdrawn.
    #[must_use]
    pub fn current(&self) -> Option<&Release> {
        self.releases
            .iter()
            .rev()
            .find(|release| !self.withdrawn.contains_key(&release.sequence))
    }
}

impl Release {
    /// Whether the license allows everybody to pass on all files. The registry
    /// has a copy of each such download at an address of its own.
    pub(crate) fn is_redistributable(&self) -> bool {
        let has_copy = |artifact: &Artifact| {
            let mut urls = artifact.urls.iter();
            urls.any(|url| url.starts_with("objects/"))
        };
        !self.artifacts.is_empty() && self.artifacts.iter().all(has_copy)
    }

    /// SHA-256 over compact JSON with sorted object keys.
    ///
    /// # Errors
    /// Returns an error if the release cannot be serialized.
    pub fn digest(&self) -> Result<String, PqtyError> {
        // `serde_json::Value` objects are ordered maps, so this sorts keys.
        let canonical = serde_json::to_vec(&serde_json::to_value(self)?)?;
        Ok(digest_bytes(&canonical))
    }

    /// Version text and release number as shown in locks, such as `2.17z#3`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}#{}", self.version, self.sequence)
    }

    pub(crate) fn selection(&self, package: &str) -> Result<Selection, PqtyError> {
        Ok(Selection {
            package: package.to_string(),
            version: self.version.clone(),
            sequence: self.sequence,
            digest: self.digest()?,
        })
    }

    /// Validate one release independently of its registry.
    ///
    /// # Errors
    /// Rejects unsafe names, paths, checksums, sizes, and incomplete artifacts.
    pub fn validate(&self, name: &str) -> Result<(), PqtyError> {
        validate_provider_identifier(name, "registry package")?;
        let context = |message: &str| PqtyError::usage(format!("package {name} {message}"));
        if !valid_version(&self.version) || self.sequence == 0 {
            return Err(context("has an invalid version or release number"));
        }
        if !matches!(self.category.as_str(), "Package" | "TLCore" | "ConTeXt")
            || invalid_artifact_text(&self.license)
            || self.published.len() != 10
            || invalid_artifact_text(&self.published)
        {
            return Err(context("has invalid release metadata"));
        }
        for dependency in &self.dependencies {
            validate_provider_identifier(dependency, "package dependency")?;
        }
        if self.files.is_empty() || self.files.len() > MAX_PROVIDER_RUNFILES {
            return Err(context("must list between 1 and 100000 files"));
        }
        if !self.files.is_sorted_by(|left, right| left < right) {
            return Err(context("must list unique files in sorted order"));
        }
        for file in &self.files {
            validate_canonical_path(file)?;
        }
        validate_artifacts(name, &self.artifacts, self.files.iter().map(String::as_str))
    }
}

/// A package name with an optional exact author version.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PackageRequest {
    pub(crate) name: String,
    pub(crate) version: Option<String>,
}

impl PackageRequest {
    /// Parse `name` or `name@version`.
    pub(crate) fn parse(text: &str) -> Result<Self, PqtyError> {
        let (name, version) = match text.split_once('@') {
            Some((name, version)) => (name, Some(version)),
            None => (text, None),
        };
        Self::new(name, version)
    }

    /// Build a request; `*` accepts whichever release the snapshot holds.
    pub(crate) fn new(name: &str, version: Option<&str>) -> Result<Self, PqtyError> {
        validate_provider_identifier(name, "package name")?;
        let version = version.filter(|version| *version != "*");
        if version.is_some_and(|version| !valid_version(version)) {
            return Err(PqtyError::usage(format!(
                "invalid version for package {name}"
            )));
        }
        Ok(Self {
            name: name.to_string(),
            version: version.map(ToString::to_string),
        })
    }
}

impl std::fmt::Display for PackageRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.version {
            Some(version) => write!(formatter, "{}@{version}", self.name),
            None => formatter.write_str(&self.name),
        }
    }
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version != "*"
        && !version
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '#' || c == '@')
}

/// Validate the downloads of one package and that they supply exactly `files`.
/// An empty file list, as in a lock that is not hydrated yet, skips that check.
pub(crate) fn validate_artifacts<'a>(
    provider: &str,
    artifacts: &[Artifact],
    files: impl Iterator<Item = &'a str>,
) -> Result<(), PqtyError> {
    let context = |message: &str| PqtyError::usage(format!("package {provider} {message}"));
    if artifacts.is_empty() || artifacts.len() > MAX_ARTIFACTS {
        return Err(context("must have between 1 and 64 artifacts"));
    }
    let mut members = BTreeSet::new();
    for artifact in artifacts {
        if artifact.urls.is_empty()
            || artifact.urls.len() > MAX_ARTIFACT_URLS
            || artifact.urls.iter().any(|url| invalid_artifact_text(url))
        {
            return Err(context("has an artifact without a usable URL"));
        }
        if artifact.size == 0 || artifact.size > MAX_CONTAINER_COMPRESSED_BYTES {
            return Err(context("has an artifact of unsupported size"));
        }
        validate_checksum(&artifact.checksum)?;
        if artifact.format == ArtifactFormat::File && artifact.members.len() != 1 {
            return Err(context("must name one member for a single-file artifact"));
        }
        if artifact.members.is_empty() {
            if artifacts.len() > 1 || artifact.format != ArtifactFormat::TarXz {
                return Err(context("must list the members of each artifact"));
            }
            return Ok(());
        }
        for (path, member) in &artifact.members {
            validate_canonical_path(path)?;
            if invalid_artifact_text(member)
                || member.starts_with('/')
                || member.split('/').any(|part| part == "..")
            {
                return Err(context("has an unsafe archive member path"));
            }
            if !members.insert(&**path) {
                return Err(context("supplies the same file from two artifacts"));
            }
        }
    }
    let files = files.collect::<BTreeSet<_>>();
    if files.is_empty() || files == members {
        Ok(())
    } else {
        Err(context("has artifacts that do not match its file list"))
    }
}

fn validate_canonical_path(path: &str) -> Result<(), PqtyError> {
    validate_tds_path(path, "registry file")?;
    if path.starts_with("texmf-dist/")
        || path.starts_with("RELOC/")
        || !path.contains('/')
        || Path::new(path).starts_with("tlpkg")
        || Path::new(path).starts_with("bin")
    {
        return Err(PqtyError::usage(format!(
            "not a canonical TDS path: {path}"
        )));
    }
    Ok(())
}

fn validate_checksum(checksum: &str) -> Result<(), PqtyError> {
    let valid = checksum
        .split_once(':')
        .is_some_and(|(algorithm, hex)| match algorithm {
            "sha256" => lowercase_hex(hex, 64),
            "sha512" => lowercase_hex(hex, 128),
            _ => false,
        });
    if valid {
        Ok(())
    } else {
        Err(PqtyError::usage(format!(
            "invalid artifact checksum: {checksum}"
        )))
    }
}

fn validate_document(schema: &str, expected: &str, requires: &[String]) -> Result<(), PqtyError> {
    if schema != expected {
        return Err(PqtyError::usage(format!(
            "unsupported registry document {schema}; expected {expected}"
        )));
    }
    if let Some(feature) = requires.first() {
        return Err(PqtyError::usage(format!(
            "this registry requires `{feature}`, which this pqty does not support; update pqty"
        )));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn community_release(version: &str, sequence: u64, file: &str) -> Release {
        let member = basename(file).to_string();
        Release {
            version: version.into(),
            sequence,
            published: "2026-12-25".into(),
            origin: ReleaseOrigin::Community,
            category: "Package".into(),
            description: String::new(),
            license: "unknown".into(),
            homepage: None,
            dependencies: Vec::new(),
            actions: Vec::new(),
            artifacts: vec![Artifact {
                urls: vec![format!("https://example.test/{member}")],
                format: ArtifactFormat::File,
                checksum: format!("sha256:{}", "a".repeat(64)),
                size: 1,
                members: BTreeMap::from([(file.to_string(), member)]),
            }],
            files: vec![file.into()],
            integrity: None,
            extensions: BTreeMap::new(),
        }
    }

    #[test]
    fn release_digest_sorts_keys_and_covers_unknown_fields() {
        let release = community_release("1.2c", 1, "tex/latex/x/x.sty");
        let digest = release.digest().unwrap();
        // The documented canonical form, computed independently of serde order.
        let value = serde_json::to_value(&release).unwrap();
        let keys = value.as_object().unwrap().keys().collect::<Vec<_>>();
        assert!(keys.is_sorted(), "serde_json must not preserve order");

        let mut text = value;
        text["signature-of-the-future"] = "abc".into();
        let read: Release = serde_json::from_value(text).unwrap();
        assert_ne!(read.digest().unwrap(), digest);
        assert_eq!(read.version, "1.2c");
    }

    #[test]
    fn history_prefers_releases_that_are_not_withdrawn() {
        let mut history = PackageHistory {
            schema: REGISTRY_PACKAGE_SCHEMA.into(),
            name: "x".into(),
            requires: Vec::new(),
            releases: vec![
                community_release("1", 1, "tex/latex/x/x.sty"),
                community_release("2", 2, "tex/latex/x/x.sty"),
                community_release("2", 3, "tex/latex/x/x.sty"),
            ],
            withdrawn: BTreeMap::from([(3, "broken".into())]),
        };
        history.validate().unwrap();
        assert_eq!(history.current().unwrap().sequence, 2);
        history.withdrawn.insert(2, "also broken".into());
        assert_eq!(history.current().unwrap().sequence, 1);
        history.releases.remove(0);
        assert!(history.validate().is_err(), "numbers must be contiguous");
    }

    #[test]
    fn unsupported_required_features_are_refused() {
        let error = validate_document("a", "a", &["signed".into()])
            .unwrap_err()
            .to_string();
        assert!(error.contains("`signed`"), "{error}");
    }

    #[test]
    fn unsafe_or_incomplete_releases_are_rejected() {
        let good = community_release("1", 1, "tex/latex/x/x.sty");
        good.validate("x").unwrap();
        let reject = |change: fn(&mut Release)| {
            let mut release = good.clone();
            change(&mut release);
            assert!(release.validate("x").is_err());
        };
        reject(|release| release.version = "1 beta".into());
        reject(|release| release.version = "1#2".into());
        reject(|release| release.sequence = 0);
        reject(|release| release.files.clear());
        reject(|release| release.files = vec!["../x.sty".into()]);
        reject(|release| release.files = vec!["tlpkg/x.pl".into()]);
        reject(|release| release.files.push("tex/latex/x/y.sty".into()));
        reject(|release| release.artifacts.clear());
        reject(|release| release.artifacts[0].checksum = "md5:00".into());
        reject(|release| release.artifacts[0].size = 0);
        reject(|release| release.artifacts[0].urls.clear());
        reject(|release| release.artifacts[0].members.clear());
        reject(|release| {
            release.artifacts[0]
                .members
                .values_mut()
                .for_each(|member| *member = "a/../../x.sty".into());
        });
        reject(|release| {
            let twice = release.artifacts[0].clone();
            release.artifacts.push(twice);
        });
        assert!(good.validate("../x").is_err());
    }

    #[test]
    fn package_requests_parse_names_and_exact_versions() {
        let request = PackageRequest::parse("neurips@2026").unwrap();
        assert_eq!(request.version.as_deref(), Some("2026"));
        assert_eq!(request.to_string(), "neurips@2026");
        assert_eq!(PackageRequest::parse("neurips").unwrap().version, None);
        assert_eq!(PackageRequest::parse("neurips@*").unwrap().version, None);
        for bad in ["", "@1", "x@", "x@1@2", "x@1 2", "../x"] {
            assert!(PackageRequest::parse(bad).is_err(), "{bad}");
        }
    }
}
