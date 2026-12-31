use crate::store::container::container_cache_path;
use crate::store::http::read_file_bounded;
use crate::store::{MaterializeReport, PackageByteSource, PackageFile, visit_provider_files};

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    LockFile, MAX_CLOSURE_EXPANDED_BYTES, MAX_CLOSURE_RUNFILES, MAX_CONTAINER_EXPANDED_BYTES,
    MAX_PROVIDER_RUNFILES, PackageRegistry, PqtyError, ResolvedPackage, progress, resource_kind,
    temporary_file, unique_sibling,
};

pub(super) struct ProviderMaterialization {
    pub(super) integrity: String,
    pub(super) store_key: String,
    pub(super) files: Vec<PackageFile>,
    pub(super) expanded_bytes: u64,
}

pub(super) const STORE_PACKAGE_SCHEMA: &str = "pqty.store-package/v1";

/// The per-file integrity index belongs to the shared store, not every
/// project's lock. The lock pins this whole manifest with one package digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredPackageManifest {
    pub(super) schema: String,
    pub(super) files: Vec<StoredFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredFile {
    pub(super) tds_path: String,
    pub(super) digest: String,
}

pub(super) fn provider_manifest_digest(files: &[StoredFile]) -> Result<[u8; 32], PqtyError> {
    let mut manifest = files
        .iter()
        .map(|file| {
            let digest = file.digest.strip_prefix("sha256:").ok_or_else(|| {
                PqtyError::Usage(format!("unsupported stored file digest: {}", file.digest))
            })?;
            Ok((file.tds_path.as_str(), digest))
        })
        .collect::<Result<Vec<_>, PqtyError>>()?;
    manifest.sort_unstable();

    let mut hasher = Sha256::new();
    for (path, digest) in manifest {
        hasher.update(path.as_bytes());
        hasher.update(b":");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    Ok(hasher.finalize().into())
}

/// Integrity over the sorted path and content manifest, as recorded in locks.
pub(super) fn provider_integrity(files: &[StoredFile]) -> Result<String, PqtyError> {
    Ok(format!(
        "sha256-{}",
        BASE64.encode(provider_manifest_digest(files)?)
    ))
}

/// What identifies the content of a remote package before it is unpacked.
///
/// Its checksums fix that content, so the store already holds the result of
/// unpacking it once. The objects are rehashed again when a tree is installed
/// or a file is exported.
fn fixed_content(
    source: &PackageByteSource,
    container_checksum: Option<&str>,
    artifacts: &[crate::Artifact],
) -> Result<Option<String>, PqtyError> {
    Ok(match source {
        PackageByteSource::Remote { .. } => container_checksum.map(ToString::to_string),
        PackageByteSource::Artifacts { .. } => Some(serde_json::to_string(
            &artifacts
                .iter()
                .map(|artifact| (&artifact.checksum, &artifact.members))
                .collect::<Vec<_>>(),
        )?),
        PackageByteSource::Local { .. } | PackageByteSource::Layered { .. } => None,
    })
}

/// Fetch and verify one provider's runfiles into the content-addressable store.
pub(super) fn materialize_provider(
    index: &impl PackageRegistry,
    provider: &str,
    container_checksum: Option<&str>,
    container_size: Option<u64>,
    source: &PackageByteSource,
    store_dir: &Path,
    report: &mut MaterializeReport,
) -> Result<ProviderMaterialization, PqtyError> {
    let runfiles = index
        .package(provider)
        .map(|meta| meta.runfiles.clone())
        .unwrap_or_default();
    let release = index.release(provider);
    let source = source.of_provider(release.is_some());
    let artifacts = release.map_or(&[][..], |release| release.artifacts.as_slice());
    let record = fixed_content(source, container_checksum, artifacts)?
        .map(|content| materialization_record_path(store_dir, provider, &content, &runfiles))
        .transpose()?;
    if let Some(record) = &record
        && let Some(materialized) = reuse_materialization(store_dir, record)?
    {
        report.providers += 1;
        report.files += materialized.files.len();
        return Ok(materialized);
    }
    let files = unpack_provider(
        source,
        provider,
        container_checksum,
        container_size,
        artifacts,
        &runfiles,
        report,
    )?;
    let stored_files = stored_files(&files);
    // Provider integrity covers the sorted path/file-hash manifest.
    let provider_digest = provider_manifest_digest(&stored_files)?;
    let provider_hex = hex::encode(provider_digest);
    let integrity = format!("sha256-{}", BASE64.encode(provider_digest));
    let store_key = format!("sha256:{provider_hex}");
    if let Some(expected) = release.and_then(|release| release.integrity.as_deref())
        && expected != integrity
    {
        return Err(PqtyError::Usage(format!(
            "content of package {provider} differs from its registry release\n  expected: {expected}\n  got:      {integrity}"
        )));
    }
    write_store_manifest(
        store_dir,
        &provider_hex,
        &StoredPackageManifest {
            schema: STORE_PACKAGE_SCHEMA.to_string(),
            files: stored_files,
        },
    )?;
    report.providers += 1;
    report.files += files.len();
    if let Some(record) = &record {
        write_materialization_record(record, &provider_hex)?;
    }
    Ok(ProviderMaterialization {
        integrity,
        store_key,
        expanded_bytes: files.iter().map(|file| file.size).sum(),
        files,
    })
}

/// Stream a provider's runfiles into the report's store and describe them,
/// sorted by TDS path. No package manifest is written: the caller first checks
/// that these are the files it expects.
pub(super) fn unpack_provider(
    source: &PackageByteSource,
    provider: &str,
    container_checksum: Option<&str>,
    container_size: Option<u64>,
    artifacts: &[crate::Artifact],
    runfiles: &[String],
    report: &mut MaterializeReport,
) -> Result<Vec<PackageFile>, PqtyError> {
    let mut files = Vec::new();
    let mut expanded_bytes = 0_u64;
    visit_provider_files(
        source,
        provider,
        container_checksum,
        container_size,
        artifacts,
        runfiles,
        &mut |relative, reader| {
            let object = store_reader(&report.store, reader, None)?;
            expanded_bytes += object.size;
            if expanded_bytes > MAX_CONTAINER_EXPANDED_BYTES {
                return Err(PqtyError::Usage(format!(
                    "provider {provider} exceeds the {MAX_CONTAINER_EXPANDED_BYTES}-byte expanded-content limit"
                )));
            }
            if object.created {
                report.bytes_stored += object.size;
            }
            let tds_path = relative.strip_prefix("texmf-dist/").unwrap_or(relative);
            files.push(PackageFile {
                kind: resource_kind(tds_path),
                tds_path: tds_path.to_owned(),
                digest: format!("sha256:{}", object.digest),
                size: object.size,
            });
            Ok(())
        },
    )?;
    files.sort_by(|left, right| left.tds_path.cmp(&right.tds_path));
    Ok(files)
}

/// The part of the file metadata that provider integrity covers.
pub(super) fn stored_files(files: &[PackageFile]) -> Vec<StoredFile> {
    files
        .iter()
        .map(|file| StoredFile {
            tds_path: file.tds_path.clone(),
            digest: file.digest.clone(),
        })
        .collect()
}

/// Not synced, because reuse checks a record against its manifest and objects.
fn write_materialization_record(record: &Path, provider_hex: &str) -> Result<(), PqtyError> {
    let parent = record.parent().expect("record has a parent");
    fs::create_dir_all(parent).map_err(PqtyError::io(parent))?;
    let mut file = temporary_file(record, "record")?;
    writeln!(file, "{provider_hex}").map_err(PqtyError::io(file.path()))?;
    crate::publish_replaceable_file(file, record)
}

/// Where the store records which provider manifest one checksummed container
/// unpacked to.
fn materialization_record_path(
    store_dir: &Path,
    provider: &str,
    container_checksum: &str,
    runfiles: &[String],
) -> Result<PathBuf, PqtyError> {
    let key = Sha256::digest(serde_json::to_vec(&(
        provider,
        container_checksum,
        runfiles,
    ))?);
    Ok(store_dir
        .join("materialized")
        .join(format!("{}.txt", hex::encode(key))))
}

/// The materialization a record points to, when its manifest and every object
/// it names still match their digests. Discovery reads these objects next, and
/// a power loss may have damaged them, so their presence alone proves nothing.
fn reuse_materialization(
    store_dir: &Path,
    record: &Path,
) -> Result<Option<ProviderMaterialization>, PqtyError> {
    let Ok(text) = fs::read_to_string(record) else {
        return Ok(None);
    };
    let provider_hex = text.trim();
    if provider_hex.len() != 64 || !provider_hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let Ok(manifest) = read_store_manifest(&store_manifest_path(store_dir, provider_hex)) else {
        return Ok(None);
    };
    let provider_digest = provider_manifest_digest(&manifest.files)?;
    if hex::encode(provider_digest) != provider_hex {
        return Ok(None);
    }
    let mut files = Vec::with_capacity(manifest.files.len());
    let mut expanded_bytes = 0_u64;
    for file in manifest.files {
        let digest = crate::store::install::stored_file_digest(&file.digest)?;
        let object = store_object_path(store_dir, digest);
        let Ok((actual, size)) = super::stream::digest_file(&object) else {
            return Ok(None);
        };
        if actual != digest {
            return Ok(None);
        }
        expanded_bytes = expanded_bytes.saturating_add(size);
        files.push(PackageFile {
            kind: resource_kind(&file.tds_path),
            tds_path: file.tds_path,
            digest: file.digest,
            size,
        });
    }
    if expanded_bytes > MAX_CONTAINER_EXPANDED_BYTES {
        return Ok(None);
    }
    Ok(Some(ProviderMaterialization {
        integrity: format!("sha256-{}", BASE64.encode(provider_digest)),
        store_key: format!("sha256:{provider_hex}"),
        files,
        expanded_bytes,
    }))
}

pub(super) fn validate_closure_resource_limits(
    lock: &LockFile,
    index: &impl PackageRegistry,
) -> Result<(), PqtyError> {
    let mut runfiles = 0_usize;
    let mut compressed_bytes = 0_u64;
    for entry in &lock.closure {
        let Some(package) = index.package(&entry.provider) else {
            continue;
        };
        if package.runfiles.len() > MAX_PROVIDER_RUNFILES {
            return Err(PqtyError::Usage(format!(
                "provider {} exceeds the {MAX_PROVIDER_RUNFILES}-runfile limit",
                entry.provider
            )));
        }
        runfiles = runfiles
            .checked_add(package.runfiles.len())
            .ok_or_else(|| PqtyError::Usage("closure runfile count overflow".to_string()))?;
        if runfiles > MAX_CLOSURE_RUNFILES {
            return Err(PqtyError::Usage(format!(
                "provider closure exceeds the {MAX_CLOSURE_RUNFILES}-runfile limit"
            )));
        }
        compressed_bytes = compressed_bytes
            .checked_add(package.container_size.unwrap_or_default())
            .ok_or_else(|| PqtyError::Usage("closure container size overflow".to_string()))?;
        if compressed_bytes > MAX_CLOSURE_EXPANDED_BYTES {
            return Err(PqtyError::Usage(format!(
                "provider closure declares more than {MAX_CLOSURE_EXPANDED_BYTES} bytes of containers"
            )));
        }
    }
    Ok(())
}

pub(super) fn emit_hydration_download_plan(
    source: &PackageByteSource,
    entries: &[&ResolvedPackage],
) -> Result<(), PqtyError> {
    let cache_dir = match source {
        PackageByteSource::Local { .. } => return Ok(()),
        PackageByteSource::Artifacts { cache_dir, .. } => {
            emit_artifact_download_plan(cache_dir, entries);
            return Ok(());
        }
        PackageByteSource::Remote { cache_dir, .. } => cache_dir,
        PackageByteSource::Layered { texlive, artifacts } => {
            let (released, containers): (Vec<_>, Vec<_>) = entries
                .iter()
                .copied()
                .partition(|entry| !entry.source.artifacts.is_empty());
            emit_hydration_download_plan(texlive, &containers)?;
            return emit_hydration_download_plan(artifacts, &released);
        }
    };
    emit_container_download_plan(cache_dir, entries)
}

/// Report how much of the tlnet containers behind `entries` must be fetched.
pub(super) fn emit_container_download_plan(
    cache_dir: &Path,
    entries: &[&ResolvedPackage],
) -> Result<(), PqtyError> {
    let mut bytes_total = 0_u64;
    let mut bytes_cached = 0_u64;
    let mut items_cached = 0_usize;
    for entry in entries {
        let checksum = entry.source.container_checksum.as_deref().ok_or_else(|| {
            PqtyError::Usage(format!(
                "remote container {} has no locked SHA-512 checksum and size",
                entry.provider
            ))
        })?;
        let size = entry.source.container_size.ok_or_else(|| {
            PqtyError::Usage(format!(
                "remote container {} has no locked SHA-512 checksum and size",
                entry.provider
            ))
        })?;
        bytes_total = bytes_total
            .checked_add(size)
            .ok_or_else(|| PqtyError::Usage("download plan byte count overflow".to_string()))?;
        if container_cache_path(cache_dir, &entry.source.locator, checksum).is_file() {
            items_cached += 1;
            bytes_cached = bytes_cached
                .checked_add(size)
                .ok_or_else(|| PqtyError::Usage("download plan byte count overflow".to_string()))?;
        }
    }
    if !entries.is_empty() {
        progress::download_plan(
            progress::DownloadCategory::Packages,
            entries.len(),
            items_cached,
            Some(bytes_total),
            Some(bytes_cached),
        );
    }
    Ok(())
}

/// Report how much of the release artifacts behind `entries` must be fetched.
pub(super) fn emit_artifact_download_plan(cache_dir: &Path, entries: &[&ResolvedPackage]) {
    let artifacts = entries.iter().flat_map(|entry| {
        entry
            .source
            .artifacts
            .iter()
            .map(move |artifact| (entry.provider.as_str(), artifact))
    });
    let (mut items, mut items_cached, mut bytes, mut bytes_cached) = (0, 0, 0_u64, 0_u64);
    for (provider, artifact) in artifacts {
        items += 1;
        bytes = bytes.saturating_add(artifact.size);
        if super::artifact::artifact_cache_path(cache_dir, provider, artifact).is_file() {
            items_cached += 1;
            bytes_cached = bytes_cached.saturating_add(artifact.size);
        }
    }
    if items > 0 {
        progress::download_plan(
            progress::DownloadCategory::Packages,
            items,
            items_cached,
            Some(bytes),
            Some(bytes_cached),
        );
    }
}

pub(super) fn write_store_manifest(
    store_dir: &Path,
    package_digest: &str,
    manifest: &StoredPackageManifest,
) -> Result<(), PqtyError> {
    let path = store_manifest_path(store_dir, package_digest);
    let expected = provider_manifest_digest(&manifest.files)?;
    if hex::encode(expected) != package_digest {
        return Err(PqtyError::Usage(format!(
            "conflicting package manifest for content-addressed store: {}",
            path.display()
        )));
    }
    if path.is_file() {
        if verify_manifest_winner(&path, expected).is_ok() {
            return Ok(());
        }
        let evidence = quarantine_store_entry(store_dir, &path, "manifest")?;
        eprintln!(
            "pqty: quarantined corrupt store manifest as {}",
            evidence.display()
        );
    }
    let parent = path
        .parent()
        .ok_or_else(|| PqtyError::Usage("store manifest has no parent directory".to_string()))?;
    fs::create_dir_all(parent).map_err(PqtyError::io(parent))?;
    let mut bytes = serde_json::to_vec(manifest)?;
    bytes.push(b'\n');
    let mut file = temporary_file(&path, "manifest")?;
    file.write_all(&bytes).map_err(PqtyError::io(file.path()))?;
    if publish_if_absent(file, &path)? {
        make_read_only(&path)
    } else {
        verify_manifest_winner(&path, expected)
    }
}

fn verify_manifest_winner(path: &Path, expected: [u8; 32]) -> Result<(), PqtyError> {
    let existing = read_store_manifest(path)?;
    if provider_manifest_digest(&existing.files)? != expected {
        return Err(PqtyError::Usage(format!(
            "conflicting package manifest in content-addressed store: {}",
            path.display()
        )));
    }
    make_read_only(path)
}

/// Publish an object or manifest named by its digest, unless another writer
/// already did. These files are not synced: a package can hold thousands of
/// them, and one disk flush each dominated a first installation. After a power
/// loss they may be missing, truncated, or zeroed, so every reader must check
/// the digest and recover the content from its recorded source.
fn publish_if_absent(temp: tempfile::NamedTempFile, destination: &Path) -> Result<bool, PqtyError> {
    let created = match fs::hard_link(temp.path(), destination) {
        Ok(()) => true,
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => false,
        Err(source) => {
            return Err(PqtyError::io(destination)(source));
        }
    };
    let path = temp.path().to_owned();
    // Remove the temporary link before making the destination read-only;
    // Windows otherwise also makes the temporary link difficult to delete.
    temp.close().map_err(PqtyError::io(&path))?;
    Ok(created)
}

pub(super) fn make_read_only(path: &Path) -> Result<(), PqtyError> {
    let mut permissions = fs::metadata(path)
        .map_err(PqtyError::io(path))?
        .permissions();
    if !permissions.readonly() {
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).map_err(PqtyError::io(path))?;
    }
    Ok(())
}

pub(super) fn store_object_path(store_dir: &Path, digest_hex: &str) -> PathBuf {
    store_dir.join(&digest_hex[..2]).join(digest_hex)
}

pub(super) fn store_manifest_path(store_dir: &Path, package_digest: &str) -> PathBuf {
    store_dir
        .join("manifests")
        .join(format!("{package_digest}.json"))
}

pub(super) fn read_store_manifest(path: &Path) -> Result<StoredPackageManifest, PqtyError> {
    let bytes = read_file_bounded(path, 64 * 1024 * 1024)?;
    let manifest: StoredPackageManifest = serde_json::from_slice(&bytes)?;
    if manifest.schema != STORE_PACKAGE_SCHEMA {
        return Err(PqtyError::Usage(format!(
            "unsupported package store manifest {} in {}",
            manifest.schema,
            path.display()
        )));
    }
    Ok(manifest)
}

pub(super) fn package_digest(entry: &ResolvedPackage) -> Result<String, PqtyError> {
    let integrity = entry
        .integrity
        .as_deref()
        .ok_or_else(|| PqtyError::Usage(format!("provider {} has no integrity", entry.provider)))?;
    let encoded = integrity.strip_prefix("sha256-").ok_or_else(|| {
        PqtyError::Usage(format!(
            "provider {} has unsupported integrity {integrity}",
            entry.provider
        ))
    })?;
    let digest = BASE64.decode(encoded).map_err(|_| {
        PqtyError::Usage(format!(
            "provider {} has invalid integrity {integrity}",
            entry.provider
        ))
    })?;
    if digest.len() != 32 {
        return Err(PqtyError::Usage(format!(
            "provider {} has invalid integrity {integrity}",
            entry.provider
        )));
    }
    Ok(hex::encode(digest))
}

pub(super) fn matches_package_digest(
    files: &[StoredFile],
    entry: &ResolvedPackage,
) -> Result<bool, PqtyError> {
    Ok(hex::encode(provider_manifest_digest(files)?) == package_digest(entry)?)
}

/// Whether `files` are exactly the paths the lock lists for its provider.
pub(super) fn matches_file_index(files: &[StoredFile], entry: &ResolvedPackage) -> bool {
    let stored = files
        .iter()
        .map(|file| file.tds_path.as_str())
        .collect::<BTreeSet<_>>();
    let locked = entry
        .files
        .iter()
        .map(|file| file.tds_path.as_str())
        .collect::<BTreeSet<_>>();
    stored.len() == files.len() && locked.len() == entry.files.len() && stored == locked
}

pub(super) fn load_store_manifest(
    store_dir: &Path,
    entry: &ResolvedPackage,
) -> Result<StoredPackageManifest, PqtyError> {
    let manifest = load_undamaged_manifest(store_dir, entry)?;
    require_locked_files(&manifest, entry)?;
    Ok(manifest)
}

/// Read a manifest that has the locked digest. Its paths can still differ from
/// a lock whose own file list is wrong; see [`require_locked_files`].
pub(super) fn load_undamaged_manifest(
    store_dir: &Path,
    entry: &ResolvedPackage,
) -> Result<StoredPackageManifest, PqtyError> {
    let expected = package_digest(entry)?;
    let path = store_manifest_path(store_dir, &expected);
    let manifest = read_store_manifest(&path)?;
    let actual = hex::encode(provider_manifest_digest(&manifest.files)?);
    if actual != expected {
        return Err(PqtyError::Usage(format!(
            "package manifest checksum mismatch for {} in {}\n  expected: {expected}\n  got:      {actual}",
            entry.provider,
            path.display()
        )));
    }
    Ok(manifest)
}

pub(super) fn require_locked_files(
    manifest: &StoredPackageManifest,
    entry: &ResolvedPackage,
) -> Result<(), PqtyError> {
    if matches_file_index(&manifest.files, entry) {
        return Ok(());
    }
    Err(PqtyError::Usage(format!(
        "package store manifest for {} does not match the locked file index",
        entry.provider
    )))
}

/// Identity and publication result of one streamed immutable object.
pub(super) struct StoredObject {
    pub(super) digest: String,
    pub(super) size: u64,
    pub(super) created: bool,
}

/// Publish immutable, content-addressed bytes using standard-library-managed buffering.
/// Provider manifests are published separately after complete validation.
pub(super) fn store_reader(
    store_dir: &Path,
    reader: &mut dyn std::io::Read,
    expected: Option<&str>,
) -> Result<StoredObject, PqtyError> {
    fs::create_dir_all(store_dir).map_err(PqtyError::io(store_dir))?;
    let mut file = temporary_file(&store_dir.join("incoming"), "object")?;
    let (digest, size) = super::stream::copy_hashed(
        reader,
        &mut file,
        crate::MAX_ARCHIVE_ENTRY_BYTES,
        &store_dir.join("incoming"),
    )?;
    if expected.is_some_and(|expected| expected != digest) {
        return Err(PqtyError::Usage(
            "refusing to publish store object with mismatched key".into(),
        ));
    }
    let path = store_object_path(store_dir, &digest);
    if path.exists() {
        if super::stream::digest_file(&path)?.0 == digest {
            make_read_only(&path)?;
            return Ok(StoredObject {
                digest,
                size,
                created: false,
            });
        }
        let evidence = quarantine_store_entry(store_dir, &path, "object")?;
        eprintln!(
            "pqty: quarantined corrupt store object as {}",
            evidence.display()
        );
    }
    let parent = path.parent().expect("object path has parent");
    fs::create_dir_all(parent).map_err(PqtyError::io(parent))?;
    let created = publish_if_absent(file, &path)?;
    if !created && super::stream::digest_file(&path)?.0 != digest {
        return Err(PqtyError::Usage(format!(
            "conflicting content-addressed store object {}",
            path.display()
        )));
    }
    make_read_only(&path)?;
    Ok(StoredObject {
        digest,
        size,
        created,
    })
}

pub(super) fn quarantine_store_entry(
    store_dir: &Path,
    path: &Path,
    label: &str,
) -> Result<PathBuf, PqtyError> {
    let quarantine = store_dir.join("quarantine");
    fs::create_dir_all(&quarantine).map_err(PqtyError::io(&quarantine))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| PqtyError::Usage("store entry has no portable filename".to_string()))?;
    let destination = unique_sibling(&quarantine.join(name), label)?;
    fs::rename(path, &destination).map_err(PqtyError::io(path))?;
    Ok(destination)
}
