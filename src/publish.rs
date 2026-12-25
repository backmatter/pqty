//! Build and check a published pqty registry from reviewable sources.
//!
//! The output is a directory of static files. Building appends: published
//! releases and snapshots are read back and never rewritten.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::registry::{SigningKey, sign_root};
use crate::store::{ArtifactCache, InspectedFile};
use crate::{
    Artifact, ArtifactFormat, DocumentReference, IndexPackage, OlderRelease, PackageHistory,
    PackageRegistry as _, PqtyError, REGISTRY_PACKAGE_SCHEMA, REGISTRY_ROOT_SCHEMA,
    REGISTRY_SNAPSHOT_SCHEMA, RegistryRoot, RegistrySnapshot, Release, ReleaseOrigin,
    SnapshotReference, TlpdbIndex, atomic_write, normalize_runfile, temporary_file,
};

const MAX_DOCUMENT_BYTES: u64 = 256 * 1024 * 1024;

/// `registry.toml`: the registry identity and its TeX Live base.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistrySource {
    pub(crate) id: String,
    pub(crate) texlive: TexliveSource,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TexliveSource {
    /// Dated TeX Live snapshot to import.
    pub(crate) snapshot: String,
    /// SHA-256 of its uncompressed package database.
    pub(crate) sha256: String,
}

/// `packages/<name>/*.toml`: one reviewed community release.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageSource {
    version: String,
    /// Counts republications of the same author version, starting at 1.
    #[serde(default = "first_revision")]
    revision: usize,
    /// Upstream release date, which orders versions within the package.
    released: String,
    description: String,
    homepage: Option<String>,
    license: String,
    /// Whether the license allows the registry to host a copy.
    #[serde(default)]
    redistributable: bool,
    #[serde(default)]
    dependencies: Vec<String>,
    #[serde(default)]
    actions: Vec<String>,
    /// Basenames this package ships on purpose although another package does.
    #[serde(default)]
    replaces: Vec<String>,
    /// Reason for no longer selecting this release by default.
    withdrawn: Option<String>,
    #[serde(rename = "artifact")]
    artifacts: Vec<ArtifactSource>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactSource {
    urls: Vec<String>,
    format: ArtifactFormat,
    sha256: String,
    size: u64,
    files: Vec<FileSource>,
}

/// An archive member, installed at its conventional path unless `to` is given.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum FileSource {
    Conventional(String),
    Explicit { from: String, to: String },
}

fn first_revision() -> usize {
    1
}

/// `compat/<snapshot>.json`: which test papers built with a snapshot.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Compatibility {
    pub(crate) schema: String,
    pub(crate) snapshot: String,
    /// The TeX distribution that supplied the engines.
    pub(crate) engines: String,
    pub(crate) results: Vec<BuildResult>,
}

/// One test paper built from nothing but its locked environment.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct BuildResult {
    pub(crate) paper: String,
    /// Community packages the paper selects, as `name@version`.
    pub(crate) packages: Vec<String>,
    pub(crate) engine: String,
    pub(crate) passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

impl Compatibility {
    /// Human-readable results of the papers that select `package`.
    pub(crate) fn of(&self, package: &str) -> Vec<String> {
        self.results
            .iter()
            .flat_map(|result| result.packages.iter().map(move |request| (request, result)))
            .filter(|(request, _)| {
                request
                    .split_once('@')
                    .is_some_and(|(name, _)| name == package)
            })
            .map(|(request, result)| {
                format!(
                    "{request} with {}: {}{}",
                    result.engine,
                    if result.passed { "builds" } else { "fails" },
                    result
                        .reason
                        .as_ref()
                        .map_or_else(String::new, |reason| format!(" ({reason})"))
                )
            })
            .collect()
    }
}

/// Counts reported after a build.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct BuildReport {
    pub(crate) packages: usize,
    pub(crate) community: usize,
    pub(crate) new_releases: usize,
    pub(crate) mirrored: usize,
    pub(crate) digest: String,
    pub(crate) warnings: Vec<String>,
    /// The snapshot that describes this content.
    pub(crate) snapshot: String,
    /// Whether an earlier snapshot already had this content, so that nothing
    /// was published.
    pub(crate) unchanged: bool,
}

pub(crate) fn read_source(source: &Path) -> Result<RegistrySource, PqtyError> {
    read_toml(&source.join("registry.toml"))
}

/// Whether `snapshot` of registry `id` may follow what `output` holds.
fn check_continuation(
    root: &RegistryRoot,
    output: &Path,
    id: &str,
    snapshot: &str,
) -> Result<(), PqtyError> {
    if root.id != id {
        return Err(usage(format!(
            "{} belongs to registry {}, not {id}",
            output.display(),
            root.id
        )));
    }
    if !root.snapshots.contains_key(snapshot) && snapshot < root.latest.as_str() {
        return Err(usage(format!(
            "snapshot {snapshot} is older than the published {}",
            root.latest
        )));
    }
    Ok(())
}

/// Publish `snapshot` into `output` from a TeX Live index and `source`.
pub(crate) fn build(
    source: &Path,
    output: &Path,
    snapshot: &str,
    texlive: &TexliveImport<'_>,
    cache: &ArtifactCache,
) -> Result<BuildReport, PqtyError> {
    let config = read_source(source)?;
    let previous = read_root(output)?;
    if let Some(root) = &previous {
        check_continuation(root, output, &config.id, snapshot)?;
    }
    let mut histories = read_histories(output)?;
    let before = histories.clone();
    let mut report = BuildReport::default();
    let imported = import_texlive(texlive, snapshot)?;
    let owners = distribution_owners(&imported);
    let distributed = imported.keys().cloned().collect::<BTreeSet<_>>();
    for (name, release) in imported {
        append_texlive(&mut histories, &name, release)?;
    }
    let (objects, newest) = add_community(
        source,
        &mut histories,
        &owners,
        snapshot,
        cache,
        &mut report,
    )?;

    // TeX Live drops packages, and moves the files of some into others. Two
    // copies of one file could then mix releases that do not fit together, so
    // a dropped package stays only in the snapshots that already have it.
    let present = histories
        .iter()
        .filter(|(name, history)| {
            distributed.contains(*name)
                || history
                    .releases
                    .last()
                    .is_some_and(|release| release.origin == ReleaseOrigin::Community)
        })
        .map(|(name, history)| (name.as_str(), history));
    let document = snapshot_document(&config.id, snapshot, present, &newest)?;
    document.validate()?;
    report.packages = document.packages.len();
    if let Some((latest, reference)) = previous
        .as_ref()
        .and_then(|root| root.snapshots.get_key_value(&root.latest))
        && latest.as_str() <= snapshot
        && same_snapshot(&document, latest, reference)?
    {
        report.snapshot.clone_from(latest);
        report.digest.clone_from(&reference.digest);
        report.unchanged = latest != snapshot;
        if report.unchanged {
            return Ok(report);
        }
    }
    let bytes = serde_json::to_vec(&document)?;
    let community_bytes = serde_json::to_vec(&document.community())?;
    let reference = SnapshotReference {
        digest: sha256(&bytes),
        size: bytes.len() as u64,
        community: DocumentReference {
            digest: sha256(&community_bytes),
            size: community_bytes.len() as u64,
        },
    };
    let published = previous
        .as_ref()
        .and_then(|root| root.snapshots.get(snapshot));
    if published.is_some_and(|published| *published != reference) {
        return Err(usage(format!(
            "snapshot {snapshot} is already published with different content; publish a new date"
        )));
    }
    let republished = published.is_some();

    // The entry point is written last, so readers never see a partial snapshot.
    for artifact in &objects {
        if mirror(output, artifact, cache)? {
            report.mirrored += 1;
        }
    }
    let mut changed = Vec::new();
    for (name, history) in &histories {
        history.validate()?;
        let known = before.get(name);
        report.new_releases += history.releases.len() - known.map_or(0, |old| old.releases.len());
        if known.is_none_or(|old| {
            old.releases.len() != history.releases.len() || old.withdrawn != history.withdrawn
        }) {
            changed.push(history);
        }
    }
    write_histories(output, &changed)?;
    if !republished {
        let snapshots = output.join("snapshots");
        write(
            &snapshots.join(format!("{snapshot}.json.gz")),
            &gzip(&bytes)?,
        )?;
        write(
            &snapshots.join(format!("{snapshot}.community.json.gz")),
            &gzip(&community_bytes)?,
        )?;
    }
    report.digest.clone_from(&reference.digest);
    report.snapshot = snapshot.to_string();
    write_root(output, previous, config.id, snapshot, reference)?;
    Ok(report)
}

/// Add the releases described in `source` to the histories. Returns the files
/// the registry has to mirror, and the release number of each package's newest
/// version that is not withdrawn. Its author published that one last, which a
/// corrected or late entry for an older version does not change.
fn add_community(
    source: &Path,
    histories: &mut BTreeMap<String, PackageHistory>,
    owners: &BTreeMap<String, String>,
    snapshot: &str,
    cache: &ArtifactCache,
    report: &mut BuildReport,
) -> Result<(Vec<Artifact>, BTreeMap<String, u64>), PqtyError> {
    let community = read_community(source, histories)?;
    report.community = community.len();
    let mut objects = Vec::new();
    let mut newest = BTreeMap::new();
    let mut claimed = BTreeMap::new();
    for (name, versions) in community {
        for version in versions {
            let published = histories
                .get(&name)
                .and_then(|history| published_revision(history, &version));
            let (release, inspected) =
                community_release(&name, &version, snapshot, published, cache)?;
            check_filenames(&name, &version, &release, owners, &mut claimed)?;
            report
                .warnings
                .extend(missing_requests(&name, &release, &inspected, owners));
            if version.redistributable {
                objects.extend(release.artifacts.iter().cloned());
            }
            let sequence = append_community(histories, &name, &version, release)?;
            if version.withdrawn.is_none() {
                newest.insert(name.clone(), sequence);
            }
        }
    }
    Ok((objects, newest))
}

/// Add a snapshot to the entry point.
fn write_root(
    output: &Path,
    previous: Option<RegistryRoot>,
    id: String,
    snapshot: &str,
    reference: SnapshotReference,
) -> Result<(), PqtyError> {
    let mut root = previous.unwrap_or(RegistryRoot {
        schema: REGISTRY_ROOT_SCHEMA.to_string(),
        id,
        requires: Vec::new(),
        signed_at: None,
        expires_at: None,
        latest: snapshot.to_string(),
        snapshots: BTreeMap::new(),
    });
    // A signature covers the exact text, so the result has to be signed again.
    root.signed_at = None;
    root.expires_at = None;
    root.snapshots.insert(snapshot.to_string(), reference);
    root.latest = root.latest.max(snapshot.to_string());
    root.validate()?;
    let mut bytes = serde_json::to_vec_pretty(&root)?;
    bytes.push(b'\n');
    write(&output.join("registry.json"), &bytes)
}

/// Whether `document` says the same as an already published snapshot, whatever
/// their dates are.
fn same_snapshot(
    document: &RegistrySnapshot,
    published: &str,
    reference: &SnapshotReference,
) -> Result<bool, PqtyError> {
    let mut document = document.clone();
    document.snapshot = published.to_string();
    Ok(sha256(&serde_json::to_vec(&document)?) == reference.digest)
}

/// Sign the entry point of a published registry directory.
pub(crate) fn sign(output: &Path, key: &SigningKey, now: u64) -> Result<(), PqtyError> {
    let root = read_root(output)?
        .ok_or_else(|| usage(format!("no registry is published in {}", output.display())))?;
    let bytes = sign_root(root, std::slice::from_ref(key), now)?;
    write(&output.join("registry.json"), &bytes)
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// Build with the dated TeX Live database that `registry.toml` pins.
pub(crate) fn build_from_archive(
    source: &Path,
    output: &Path,
    snapshot: &str,
    offline: bool,
) -> Result<BuildReport, PqtyError> {
    let texlive = read_source(source)?.texlive;
    let request = crate::RegistryRequest::dated_texlive(&texlive.snapshot, offline);
    let path = crate::fetch_cached_tlpdb(&request)?;
    let index = TlpdbIndex::load(&path)?;
    crate::validate_tlpdb_digest(&index, &texlive.sha256)?;
    let text = fs::read_to_string(&path).map_err(|source| io_error(&path, source))?;
    build(
        source,
        output,
        snapshot,
        &TexliveImport {
            index: &index,
            text: &text,
            base_url: request.url.trim_end_matches("/tlpkg/texlive.tlpdb.xz"),
        },
        &ArtifactCache::new(offline),
    )
}

/// Verify every document of a published registry directory.
pub(crate) fn check(output: &Path) -> Result<BuildReport, PqtyError> {
    let root = read_root(output)?
        .ok_or_else(|| usage(format!("no registry is published in {}", output.display())))?;
    let histories = read_histories(output)?;
    let mut known = BTreeMap::new();
    for (name, history) in &histories {
        history.validate()?;
        for release in &history.releases {
            known.insert((name.as_str(), release.sequence), release.digest()?);
        }
    }
    let mut report = BuildReport::default();
    for (id, reference) in &root.snapshots {
        let read = |name: String, digest: &str, size: u64| {
            let path = output.join("snapshots").join(name);
            let file = fs::File::open(&path).map_err(|source| io_error(&path, source))?;
            let bytes = crate::read_bounded(
                flate2::read::GzDecoder::new(file),
                MAX_DOCUMENT_BYTES,
                &path.display().to_string(),
            )?;
            if sha256(&bytes) == digest && bytes.len() as u64 == size {
                Ok(bytes)
            } else {
                Err(usage(format!("snapshot {id} does not match registry.json")))
            }
        };
        let bytes = read(format!("{id}.json.gz"), &reference.digest, reference.size)?;
        let community = read(
            format!("{id}.community.json.gz"),
            &reference.community.digest,
            reference.community.size,
        )?;
        let document: RegistrySnapshot = serde_json::from_slice(&bytes)?;
        if community != serde_json::to_vec(&document.community())? {
            return Err(usage(format!(
                "the two documents of snapshot {id} disagree"
            )));
        }
        for (name, releases) in &document.older {
            for (sequence, release) in releases {
                if known.get(&(name.as_str(), *sequence)) != Some(&release.digest) {
                    return Err(usage(format!(
                        "snapshot {id} and the release history of {name} disagree"
                    )));
                }
            }
        }
        document.validate()?;
        for (name, release) in &document.packages {
            if known.get(&(name.as_str(), release.sequence)) != Some(&release.digest()?) {
                return Err(usage(format!(
                    "snapshot {id} and the release history of {name} disagree"
                )));
            }
            for url in release
                .artifacts
                .iter()
                .flat_map(|artifact| &artifact.urls)
                .filter(|url| !url.contains("://"))
            {
                if !output.join(url).is_file() {
                    return Err(usage(format!("snapshot {id} names a missing file {url}")));
                }
            }
        }
        if *id == root.latest {
            report.packages = document.packages.len();
            report.community = document
                .packages
                .values()
                .filter(|release| release.origin == ReleaseOrigin::Community)
                .count();
            report.digest.clone_from(&reference.digest);
        }
    }
    Ok(report)
}

/// A TeX Live database and where its containers are published.
pub(crate) struct TexliveImport<'a> {
    pub(crate) index: &'a TlpdbIndex,
    /// The database text, for catalogue fields the resolver does not keep.
    pub(crate) text: &'a str,
    /// tlnet base URL containing `archive/`.
    pub(crate) base_url: &'a str,
}

#[derive(Default)]
struct CatalogueFields {
    revision: String,
    version: Option<String>,
    license: Option<String>,
    description: String,
    actions: Vec<String>,
}

fn import_texlive(
    import: &TexliveImport<'_>,
    published: &str,
) -> Result<BTreeMap<String, Release>, PqtyError> {
    let mut releases = BTreeMap::new();
    for (name, fields) in catalogue_fields(import.text) {
        let Some(package) = import.index.package(name).filter(|package| {
            package.belongs_to_package_layer() && !name.starts_with("00texlive.")
        }) else {
            continue;
        };
        let files = package
            .runfiles
            .iter()
            .filter(|path| crate::registry::is_texmf_runfile(path))
            .map(|path| normalize_runfile(path).1)
            .filter(|path| path.contains('/'))
            .collect::<BTreeSet<_>>();
        let (Some(checksum), Some(size)) = (&package.container_checksum, package.container_size)
        else {
            return Err(usage(format!(
                "TeX Live package {name} has no container checksum; import a tlnet database"
            )));
        };
        releases.insert(
            name.to_string(),
            Release {
                version: fields
                    .version
                    .map(|version| version.split_whitespace().collect::<Vec<_>>().join("-"))
                    .filter(|version| !version.is_empty() && !version.contains(['#', '@']))
                    .unwrap_or_else(|| format!("r{}", fields.revision)),
                sequence: 1,
                published: published.to_string(),
                origin: ReleaseOrigin::Texlive,
                category: package.category.clone(),
                description: fields.description,
                license: fields.license.unwrap_or_else(|| "unknown".to_string()),
                homepage: None,
                dependencies: package
                    .depends
                    .iter()
                    .filter(|dependency| {
                        import
                            .index
                            .package(dependency)
                            .is_some_and(IndexPackage::belongs_to_package_layer)
                    })
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                actions: fields.actions,
                artifacts: vec![Artifact {
                    urls: vec![format!("{}/archive/{name}.tar.xz", import.base_url)],
                    format: ArtifactFormat::TarXz,
                    checksum: format!("sha512:{checksum}"),
                    size,
                    members: BTreeMap::new(),
                }],
                files: files.into_iter().collect(),
                integrity: None,
                extensions: BTreeMap::new(),
            },
        );
    }
    // The databases of some days lack these fields for every package.
    // Publishing one would record a new, nameless release of each.
    if !releases.is_empty()
        && releases
            .values()
            .all(|release: &Release| release.description.is_empty())
    {
        return Err(usage(
            "the TeX Live database has no package descriptions; import another day",
        ));
    }
    Ok(releases)
}

fn catalogue_fields(text: &str) -> BTreeMap<&str, CatalogueFields> {
    let mut records = BTreeMap::new();
    for block in text.split("\n\n") {
        let mut name = None;
        let mut fields = CatalogueFields::default();
        for line in block.lines() {
            let Some((key, value)) = line.split_once(' ') else {
                continue;
            };
            let value = value.trim();
            match key {
                "name" => name = Some(value),
                "revision" => fields.revision = value.to_string(),
                "catalogue-version" => fields.version = Some(value.to_string()),
                "catalogue-license" => fields.license = Some(value.to_string()),
                "shortdesc" => fields.description = value.to_string(),
                // Format generation belongs to the engine, not to packages.
                "execute" if !value.starts_with("AddFormat") => {
                    fields.actions.push(value.to_string());
                }
                _ => {}
            }
        }
        if let Some(name) = name {
            records.insert(name, fields);
        }
    }
    records
}

/// Basename to the TeX Live packages that ship it.
fn distribution_owners(releases: &BTreeMap<String, Release>) -> BTreeMap<String, String> {
    let mut owners = BTreeMap::new();
    for (name, release) in releases {
        for path in &release.files {
            owners.insert(basename(path).to_string(), name.clone());
        }
    }
    owners
}

fn read_community(
    source: &Path,
    histories: &BTreeMap<String, PackageHistory>,
) -> Result<BTreeMap<String, Vec<PackageSource>>, PqtyError> {
    let reserved = reserved_names(source, histories)?;
    let root = source.join("packages");
    let mut packages = BTreeMap::new();
    for directory in sorted_entries(&root)? {
        let name = directory
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        if !valid_new_name(&name) {
            return Err(usage(format!(
                "package name {name} must use lowercase letters, digits and hyphens"
            )));
        }
        if let Some(owner) = reserved.get(&comparable_name(&name)) {
            return Err(usage(format!(
                "package name {name} is reserved for the CTAN package {owner}"
            )));
        }
        let mut versions = Vec::new();
        for path in sorted_entries(&directory)? {
            versions.push(read_toml::<PackageSource>(&path)?);
        }
        if versions.is_empty() {
            return Err(usage(format!("package {name} has no releases")));
        }
        versions.sort_by(|left, right| {
            (&left.released, &left.version, left.revision).cmp(&(
                &right.released,
                &right.version,
                right.revision,
            ))
        });
        packages.insert(name, versions);
    }
    Ok(packages)
}

/// Names that belong to existing TeX Live and CTAN maintainers.
fn reserved_names(
    source: &Path,
    histories: &BTreeMap<String, PackageHistory>,
) -> Result<BTreeMap<String, String>, PqtyError> {
    let mut reserved = histories
        .iter()
        .filter(|(_, history)| {
            history
                .releases
                .iter()
                .any(|release| release.origin == ReleaseOrigin::Texlive)
        })
        .map(|(name, _)| (comparable_name(name), name.clone()))
        .collect::<BTreeMap<_, _>>();
    let path = source.join("reserved-names.txt");
    if path.is_file() {
        let text = fs::read_to_string(&path).map_err(|source| io_error(&path, source))?;
        reserved.extend(
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(|name| (comparable_name(name), name.to_string())),
        );
    }
    Ok(reserved)
}

fn comparable_name(name: &str) -> String {
    name.to_ascii_lowercase().replace(['_', '.'], "-")
}

fn valid_new_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn community_release(
    name: &str,
    source: &PackageSource,
    date: &str,
    published: Option<&Release>,
    cache: &ArtifactCache,
) -> Result<(Release, Vec<InspectedFile>), PqtyError> {
    if source.redistributable && source.license == "unknown" {
        return Err(usage(format!(
            "{name} {} cannot be `redistributable` while its license is unknown",
            source.version
        )));
    }
    let mut artifacts = Vec::with_capacity(source.artifacts.len());
    let mut files = BTreeSet::new();
    for artifact in &source.artifacts {
        let mut members = BTreeMap::new();
        for file in &artifact.files {
            let (from, to) = match file {
                FileSource::Conventional(from) => (from, conventional_path(name, from)?),
                FileSource::Explicit { from, to } => (from, to.clone()),
            };
            if !files.insert(to.clone()) || members.insert(to.clone(), from.clone()).is_some() {
                return Err(usage(format!("package {name} installs {to} twice")));
            }
        }
        if let Some(url) = artifact
            .urls
            .iter()
            .find(|url| !url.starts_with("https://"))
        {
            return Err(usage(format!("package {name} must use HTTPS, not {url}")));
        }
        artifacts.push(Artifact {
            urls: artifact.urls.clone(),
            format: artifact.format,
            checksum: format!("sha256:{}", artifact.sha256),
            size: artifact.size,
            members,
        });
    }
    let files = files.into_iter().collect::<Vec<_>>();
    let mut release = Release {
        version: source.version.clone(),
        sequence: 1,
        published: date.to_string(),
        origin: ReleaseOrigin::Community,
        category: "Package".to_string(),
        description: source.description.clone(),
        license: source.license.clone(),
        homepage: source.homepage.clone(),
        dependencies: source.dependencies.clone(),
        actions: source.actions.clone(),
        artifacts,
        files,
        integrity: None,
        extensions: BTreeMap::new(),
    };
    release.validate(name)?;
    // Checksums fix the content, so a release needs its download only once. The
    // registry thus stays publishable when an author removes an old file.
    release.integrity = published.and_then(|published| published.integrity.clone());
    let inspected = if published.is_some_and(|published| same_content(published, &release)) {
        Vec::new()
    } else {
        let (integrity, inspected) = cache.inspect(name, &release.artifacts, &release.files)?;
        release.integrity = Some(integrity);
        inspected
    };
    if source.redistributable {
        for artifact in &mut release.artifacts {
            artifact.urls.push(object_path(artifact));
        }
    }
    Ok((release, inspected))
}

/// Where TeX expects a file of this kind, in a directory of its own.
fn conventional_path(name: &str, member: &str) -> Result<String, PqtyError> {
    let file = basename(member);
    let directory = match Path::new(file).extension().and_then(|ext| ext.to_str()) {
        Some(
            "sty" | "cls" | "def" | "clo" | "cfg" | "tex" | "ldf" | "fd" | "pdf" | "png" | "jpg",
        ) => "tex/latex",
        Some("bst") => "bibtex/bst",
        Some("bib") => "bibtex/bib",
        _ => {
            return Err(usage(format!(
                "package {name} must say where {member} is installed, with `from` and `to`"
            )));
        }
    };
    Ok(format!("{directory}/{name}/{file}"))
}

/// Refuse filenames another package owns, unless the release says so.
fn check_filenames(
    name: &str,
    source: &PackageSource,
    release: &Release,
    owners: &BTreeMap<String, String>,
    claimed: &mut BTreeMap<String, String>,
) -> Result<(), PqtyError> {
    for path in &release.files {
        let file = basename(path);
        let owner = owners
            .get(file)
            .or_else(|| claimed.get(file).filter(|owner| *owner != name));
        if let Some(owner) = owner
            && !source.replaces.iter().any(|replaced| replaced == file)
        {
            return Err(usage(format!(
                "{name} {} ships {file}, which belongs to {owner}; leave it out, or list it in `replaces` if it is a deliberate fork",
                source.version
            )));
        }
        claimed
            .entry(file.to_string())
            .or_insert_with(|| name.to_string());
    }
    Ok(())
}

/// Literal package and class requests that neither the release nor TeX Live
/// satisfies. They may be conditional, so they are reported and not refused.
fn missing_requests(
    name: &str,
    release: &Release,
    inspected: &[InspectedFile],
    owners: &BTreeMap<String, String>,
) -> Vec<String> {
    let own = release
        .files
        .iter()
        .map(|path| basename(path))
        .collect::<BTreeSet<_>>();
    let mut missing = BTreeSet::new();
    for file in inspected {
        for candidates in &file.requests {
            if !candidates
                .iter()
                .any(|file| own.contains(file.as_str()) || owners.contains_key(file))
            {
                missing.insert(format!(
                    "{name} {}: {} loads {}, which no package provides",
                    release.version,
                    basename(&file.path),
                    candidates.last().map_or("a file", String::as_str)
                ));
            }
        }
    }
    missing.into_iter().collect()
}

fn append_texlive(
    histories: &mut BTreeMap<String, PackageHistory>,
    name: &str,
    release: Release,
) -> Result<(), PqtyError> {
    let history = histories
        .entry(name.to_string())
        .or_insert_with(|| empty_history(name));
    match history.releases.last() {
        Some(last) if last.origin != ReleaseOrigin::Texlive => {
            return Err(usage(format!(
                "TeX Live now ships {name}, which this registry already publishes"
            )));
        }
        Some(last) if same_content(last, &release) => return Ok(()),
        _ => {}
    }
    push(history, release);
    Ok(())
}

/// The release that a source file already led to.
fn published_revision<'a>(
    history: &'a PackageHistory,
    source: &PackageSource,
) -> Option<&'a Release> {
    history
        .releases
        .iter()
        .filter(|published| published.version == source.version)
        .nth(source.revision.checked_sub(1)?)
}

fn append_community(
    histories: &mut BTreeMap<String, PackageHistory>,
    name: &str,
    source: &PackageSource,
    release: Release,
) -> Result<u64, PqtyError> {
    let history = histories
        .entry(name.to_string())
        .or_insert_with(|| empty_history(name));
    let published = history
        .releases
        .iter()
        .filter(|published| published.version == source.version)
        .count();
    let sequence = match published_revision(history, source) {
        Some(existing) if same_content(existing, &release) => existing.sequence,
        Some(_) => {
            return Err(usage(format!(
                "{name} {} is already published with different content; add a file with `revision = {}`",
                source.version,
                published + 1
            )));
        }
        None if source.revision == published + 1 => {
            push(history, release);
            history.releases.len() as u64
        }
        None => {
            return Err(usage(format!(
                "{name} {} must use `revision = {}`",
                source.version,
                published + 1
            )));
        }
    };
    match &source.withdrawn {
        Some(reason) => history.withdrawn.insert(sequence, reason.clone()),
        None => history.withdrawn.remove(&sequence),
    };
    Ok(sequence)
}

fn empty_history(name: &str) -> PackageHistory {
    PackageHistory {
        schema: REGISTRY_PACKAGE_SCHEMA.to_string(),
        name: name.to_string(),
        requires: Vec::new(),
        releases: Vec::new(),
        withdrawn: BTreeMap::new(),
    }
}

fn push(history: &mut PackageHistory, mut release: Release) {
    release.sequence = history.releases.len() as u64 + 1;
    history.releases.push(release);
}

/// Whether two releases install the same package. Numbering, dates, and
/// download locations may differ without making a new release.
fn same_content(left: &Release, right: &Release) -> bool {
    let normalized = |release: &Release| {
        let mut release = release.clone();
        release.sequence = 0;
        release.published.clear();
        for artifact in &mut release.artifacts {
            artifact.urls.clear();
        }
        release
    };
    normalized(left) == normalized(right)
}

fn snapshot_document<'a>(
    registry: &str,
    snapshot: &str,
    histories: impl Iterator<Item = (&'a str, &'a PackageHistory)>,
    newest: &BTreeMap<String, u64>,
) -> Result<RegistrySnapshot, PqtyError> {
    let mut packages = BTreeMap::new();
    let mut superseded = BTreeMap::<String, Vec<String>>::new();
    let mut older = BTreeMap::new();
    for (name, history) in histories {
        let newest = newest.get(name).and_then(|sequence| {
            history
                .releases
                .iter()
                .find(|release| release.sequence == *sequence)
        });
        let Some(current) = newest.or_else(|| history.current()) else {
            continue;
        };
        packages.insert(name.to_string(), current.clone());
        let others = history
            .releases
            .iter()
            .filter(|release| release.sequence != current.sequence)
            .map(|release| {
                Ok((
                    release.sequence,
                    OlderRelease {
                        version: release.version.clone(),
                        digest: release.digest()?,
                        withdrawn: history.withdrawn.get(&release.sequence).cloned(),
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>, PqtyError>>()?;
        if !others.is_empty() {
            older.insert(name.to_string(), others);
        }
        if current.origin != ReleaseOrigin::Community {
            continue;
        }
        let shipped = current
            .files
            .iter()
            .map(|path| basename(path))
            .collect::<BTreeSet<_>>();
        for release in history.releases.iter().filter(|release| {
            release.version != current.version && !history.withdrawn.contains_key(&release.sequence)
        }) {
            for file in release.files.iter().map(|path| basename(path)) {
                let request = format!("{name}@{}", release.version);
                let requests = superseded.entry(file.to_string()).or_default();
                if !shipped.contains(file) && !requests.contains(&request) {
                    requests.push(request);
                }
            }
        }
    }
    superseded.retain(|_, requests| !requests.is_empty());
    Ok(RegistrySnapshot {
        schema: REGISTRY_SNAPSHOT_SCHEMA.to_string(),
        registry: registry.to_string(),
        snapshot: snapshot.to_string(),
        requires: Vec::new(),
        packages,
        superseded,
        older,
    })
}

fn object_path(artifact: &Artifact) -> String {
    format!(
        "objects/{}",
        artifact.checksum.trim_start_matches("sha256:")
    )
}

fn mirror(output: &Path, artifact: &Artifact, cache: &ArtifactCache) -> Result<bool, PqtyError> {
    let path = output.join(object_path(artifact));
    if path.is_file() {
        return Ok(false);
    }
    create_parent(&path)?;
    cache.copy_to(artifact, &path)?;
    Ok(true)
}

fn read_root(output: &Path) -> Result<Option<RegistryRoot>, PqtyError> {
    let path = output.join("registry.json");
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).map_err(|source| io_error(&path, source))?;
    crate::registry::read_local_root(&bytes).map(Some)
}

fn read_histories(output: &Path) -> Result<BTreeMap<String, PackageHistory>, PqtyError> {
    let root = output.join("packages");
    if !root.is_dir() {
        return Ok(BTreeMap::new());
    }
    sorted_entries(&root)?
        .into_iter()
        // An interrupted build can leave temporary files behind.
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| {
            let history: PackageHistory = read_json(&path)?;
            if path.file_stem().and_then(|stem| stem.to_str()) != Some(history.name.as_str()) {
                return Err(usage(format!(
                    "{} describes package {}",
                    path.display(),
                    history.name
                )));
            }
            Ok((history.name.clone(), history))
        })
        .collect()
}

/// Replace each history without waiting for the disk: a TeX Live import has
/// thousands of them. The snapshot and entry point, written afterwards, do wait,
/// and `check` detects a history that a power failure damaged.
fn write_histories(output: &Path, histories: &[&PackageHistory]) -> Result<(), PqtyError> {
    let directory = output.join("packages");
    fs::create_dir_all(&directory).map_err(|source| io_error(&directory, source))?;
    for history in histories {
        let path = directory.join(format!("{}.json", history.name));
        let mut file = temporary_file(&path, "publish")?;
        file.write_all(&serde_json::to_vec(history)?)
            .map_err(|source| io_error(&path, source))?;
        file.persist(&path)
            .map_err(|error| io_error(&path, error.error))?;
    }
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, PqtyError> {
    let file = fs::File::open(path).map_err(|source| io_error(path, source))?;
    let bytes = crate::read_bounded(file, MAX_DOCUMENT_BYTES, &path.display().to_string())?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, PqtyError> {
    let text = fs::read_to_string(path).map_err(|source| io_error(path, source))?;
    toml::from_str(&text).map_err(|source| PqtyError::Toml {
        path: path.to_path_buf(),
        source: Box::new(source),
    })
}

fn sorted_entries(directory: &Path) -> Result<Vec<PathBuf>, PqtyError> {
    let mut entries = fs::read_dir(directory)
        .and_then(|entries| {
            entries
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| io_error(directory, source))?;
    entries.sort();
    Ok(entries)
}

fn gzip(bytes: &[u8]) -> Result<Vec<u8>, PqtyError> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder
        .write_all(bytes)
        .and_then(|()| encoder.finish())
        .map_err(|source| io_error(Path::new("<snapshot>"), source))
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), PqtyError> {
    create_parent(path)?;
    atomic_write(path, bytes)
}

fn create_parent(path: &Path) -> Result<(), PqtyError> {
    let parent = crate::usable_parent(path);
    fs::create_dir_all(parent).map_err(|source| io_error(parent, source))
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn io_error(path: &Path, source: std::io::Error) -> PqtyError {
    PqtyError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn usage(message: impl Into<String>) -> PqtyError {
    PqtyError::Usage(message.into())
}
