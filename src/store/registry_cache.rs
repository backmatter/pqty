use crate::registry::Database;
use crate::store::archive::decompress_xz_bounded;
use crate::store::container::{duration_millis, read_bounded_download};
use crate::store::http::{
    HttpGetOutcome, get_with_retry, read_file_bounded, response_header, validate_remote_url,
};
use crate::store::{MetadataCachePolicy, RegistryRequest};

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    LockFile, MAX_TLPDB_COMPRESSED_BYTES, MAX_TLPDB_EXPANDED_BYTES, PqtyError, RegistryKind,
    TlpdbIndex, atomic_write, digest_bytes, json_document, locate_tlpdb, progress,
};

pub(super) fn default_cache_dir() -> PathBuf {
    default_cache_dir_from(|name| std::env::var_os(name), cfg!(target_os = "windows"))
}

fn default_cache_dir_from(
    mut variable: impl FnMut(&str) -> Option<OsString>,
    windows: bool,
) -> PathBuf {
    if let Some(cache) = variable("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(cache).join("pqty");
    }
    if windows && let Some(cache) = variable("LOCALAPPDATA").filter(|value| !value.is_empty()) {
        return PathBuf::from(cache).join("pqty");
    }
    if let Some(home) = variable("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".cache/pqty");
    }
    if windows && let Some(home) = variable("USERPROFILE").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".cache/pqty");
    }
    PathBuf::from(".pqty-cache")
}

pub(crate) fn default_store_dir() -> PathBuf {
    default_cache_dir().join("store")
}

/// Resolve which tlpdb to use: an explicit path, a fetched URL, or the local
/// TeX Live. The `PackageRegistry` abstraction means remote is just "download
/// the file, then load it as before".
///
/// With `names`, a fetched database only has to answer for files of these names.
pub(crate) fn load_tlpdb_index(
    path: Option<PathBuf>,
    request: Option<&RegistryRequest>,
    names: Option<&BTreeSet<String>>,
) -> Result<TlpdbIndex, PqtyError> {
    let (Some(request), None) = (request, &path) else {
        let installed = path.or_else(locate_tlpdb).ok_or_else(|| {
            PqtyError::Usage(
                "could not locate texlive.tlpdb; pass --tlpdb <path> or --tlpdb-url <url>"
                    .to_string(),
            )
        })?;
        return TlpdbIndex::load_installed(&installed);
    };
    let database = fetch_cached_tlpdb(request)?;
    let origin = tlnet_base_from_tlpdb_url(&request.url);
    let mut index = if origin.is_none() {
        TlpdbIndex::load_installed(&database.path)?
    } else {
        TlpdbIndex::from_database(&database, names)?
    };
    index.origin = origin;
    index.snapshot_override.clone_from(&request.snapshot);
    Ok(index)
}

/// What a lock says of a database that nothing is requested from. Its digest
/// names it exactly, so there is nothing to fetch for this.
pub(crate) fn tlpdb_identity(
    request: &RegistryRequest,
    digest: &str,
    release: &str,
) -> Result<TlpdbIndex, PqtyError> {
    let Some(origin) = tlnet_base_from_tlpdb_url(&request.url) else {
        return load_tlpdb_index(None, Some(request), None);
    };
    let mut index = TlpdbIndex::of_identity(digest, release)?;
    index.origin = Some(origin);
    index.snapshot_override.clone_from(&request.snapshot);
    Ok(index)
}

/// The cached database for a request, fetching it when necessary.
pub(crate) fn fetch_cached_tlpdb(request: &RegistryRequest) -> Result<Database, PqtyError> {
    fetch_tlpdb(
        &request.url,
        &default_cache_dir().join("tlpdb"),
        request.cache_policy,
        request.allow_insecure,
    )
}

pub(crate) fn validate_tlpdb_digest(index: &TlpdbIndex, expected: &str) -> Result<(), PqtyError> {
    let expected = expected.strip_prefix("sha256:").unwrap_or(expected);
    let actual = index
        .metadata_digest()
        .strip_prefix("sha256:")
        .unwrap_or(index.metadata_digest());
    if expected == actual {
        Ok(())
    } else {
        Err(PqtyError::Usage(format!(
            "package registry metadata checksum mismatch\n  expected: sha256:{expected}\n  got:      sha256:{actual}"
        )))
    }
}

/// Reload the exact registry declared by a lock. Explicit CLI locations are
/// useful when the recorded local installation moved; absent overrides, the
/// lock remains the source of truth rather than `pqty.toml` or a rolling
/// default. For `names`, see [`load_tlpdb_index`].
pub(crate) fn load_convergence_index(
    lock: &LockFile,
    path: Option<PathBuf>,
    url: Option<String>,
    names: Option<&BTreeSet<String>>,
    offline: bool,
    allow_insecure: bool,
) -> Result<(TlpdbIndex, Option<RegistryRequest>), PqtyError> {
    let Some((registry, texlive)) = lock
        .registries
        .split_last()
        .filter(|(registry, _)| registry.kind == RegistryKind::Pqty)
    else {
        return load_texlive_of_lock(&lock.registries, path, url, names, offline, allow_insecure);
    };
    let (base, request) = if texlive.is_empty() {
        if path.is_some() || url.is_some() {
            return Err(PqtyError::Usage(
                "this lock pins a pqty registry; --tlpdb and --tlpdb-url do not apply".to_string(),
            ));
        }
        (None, None)
    } else {
        let (base, request) =
            load_texlive_of_lock(texlive, path, url, None, offline, allow_insecure)?;
        (Some(base), request)
    };
    // The lock identifies every document by digest, so no key is needed.
    let location = super::RegistryLocation::from_lock_url(&registry.url)?;
    let index = super::RegistryClient::new(location, &[], offline, allow_insecure)?.load_locked(
        base,
        registry,
        &lock.selections,
    )?;
    Ok((index, request))
}

fn load_texlive_of_lock(
    registries: &[crate::Registry],
    path: Option<PathBuf>,
    url: Option<String>,
    names: Option<&BTreeSet<String>>,
    offline: bool,
    allow_insecure: bool,
) -> Result<(TlpdbIndex, Option<RegistryRequest>), PqtyError> {
    let cache_policy = if offline {
        MetadataCachePolicy::Offline
    } else {
        MetadataCachePolicy::Immutable
    };
    let tlpdb_url = |registry: &crate::Registry| {
        format!(
            "{}/tlpkg/texlive.tlpdb.xz",
            registry.url.trim_end_matches('/')
        )
    };
    let request_for = |url: String| RegistryRequest {
        url,
        snapshot: registries
            .first()
            .and_then(|registry| registry.snapshot.clone()),
        cache_policy,
        allow_insecure,
    };
    if let Some(path) = path {
        let mut index = load_tlpdb_index(Some(path), None, None)?;
        if let [registry] = registries
            && registry.kind == RegistryKind::Tlnet
            && registry.url.contains("://")
            && !registry.url.starts_with("file://")
        {
            index.origin = Some(registry.url.clone());
            index.snapshot_override.clone_from(&registry.snapshot);
            return Ok((index, Some(request_for(tlpdb_url(registry)))));
        }
        return Ok((index, None));
    }
    let url = if let Some(url) = url {
        url
    } else {
        let [registry] = registries else {
            return Err(PqtyError::Usage(
                "automatic convergence currently requires exactly one registry in the lock; pass --tlpdb or --tlpdb-url"
                    .to_string(),
            ));
        };
        if let Some(root) = registry.url.strip_prefix("file://") {
            let path = Path::new(root).join("tlpkg/texlive.tlpdb");
            return Ok((load_tlpdb_index(Some(path), None, None)?, None));
        }
        if !registry.url.contains("://") {
            return Err(PqtyError::Usage(format!(
                "cannot reload registry location {}; pass --tlpdb or --tlpdb-url",
                registry.url
            )));
        }
        tlpdb_url(registry)
    };
    let request = request_for(url);
    request.validate()?;
    let index = load_tlpdb_index(None, Some(&request), names)?;
    Ok((index, Some(request)))
}

/// Derive the tlnet base (containers live at `<base>/archive/<pkg>.tar.xz`) from
/// a tlpdb URL like `<base>/tlpkg/texlive.tlpdb[.xz]`.
pub(crate) fn tlnet_base_from_tlpdb_url(url: &str) -> Option<String> {
    for suffix in ["/tlpkg/texlive.tlpdb.xz", "/tlpkg/texlive.tlpdb"] {
        if let Some(base) = url.strip_suffix(suffix) {
            return Some(base.to_string());
        }
    }
    None
}

const REGISTRY_CACHE_SCHEMA: &str = "pqty.registry-cache/v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CachedRegistryMetadata {
    pub(super) schema: String,
    pub(super) url: String,
    pub(super) metadata_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_modified: Option<String>,
}

pub(super) fn registry_cache_paths(url: &str, cache_dir: &Path) -> (PathBuf, PathBuf) {
    let key = hex::encode(Sha256::digest(url.as_bytes()));
    (
        cache_dir.join(format!("{key}.tlpdb")),
        cache_dir.join(format!("{key}.json")),
    )
}

pub(super) fn read_registry_cache_metadata(
    path: &Path,
) -> Result<Option<CachedRegistryMetadata>, PqtyError> {
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = read_file_bounded(path, 64 * 1024)?;
    let metadata: CachedRegistryMetadata = serde_json::from_slice(&bytes)?;
    if metadata.schema != REGISTRY_CACHE_SCHEMA {
        return Err(PqtyError::Usage(format!(
            "unsupported registry cache metadata {} in {}",
            metadata.schema,
            path.display()
        )));
    }
    Ok(Some(metadata))
}

fn verify_cached_tlpdb(
    url: &str,
    cache_path: &Path,
    metadata_path: &Path,
) -> Result<Database, PqtyError> {
    let bytes = read_file_bounded(cache_path, MAX_TLPDB_EXPANDED_BYTES)?;
    let actual = digest_bytes(&bytes);
    if let Some(metadata) = read_registry_cache_metadata(metadata_path)? {
        if metadata.url != url || metadata.metadata_digest != actual {
            return Err(PqtyError::Usage(format!(
                "cached Registry Snapshot metadata is inconsistent at {}\n  recorded: {}\n  actual:   {actual}",
                cache_path.display(),
                metadata.metadata_digest
            )));
        }
        return Database::new(cache_path.to_path_buf(), bytes, actual);
    }

    let metadata = CachedRegistryMetadata {
        schema: REGISTRY_CACHE_SCHEMA.to_string(),
        url: url.to_string(),
        metadata_digest: actual.clone(),
        etag: None,
        last_modified: None,
    };
    atomic_write(metadata_path, &json_document(&metadata)?)?;
    Database::new(cache_path.to_path_buf(), bytes, actual)
}

/// Keep a downloaded tlpdb for later commands, and return its digest.
pub(super) fn publish_tlpdb_cache(
    url: &str,
    cache_path: &Path,
    metadata_path: &Path,
    bytes: &[u8],
    etag: Option<String>,
    last_modified: Option<String>,
) -> Result<String, PqtyError> {
    atomic_write(cache_path, bytes)?;
    let metadata = CachedRegistryMetadata {
        schema: REGISTRY_CACHE_SCHEMA.to_string(),
        url: url.to_string(),
        metadata_digest: digest_bytes(bytes),
        etag,
        last_modified,
    };
    atomic_write(metadata_path, &json_document(&metadata)?)?;
    Ok(metadata.metadata_digest)
}

/// Download and cache a Registry Snapshot's tlpdb.
///
/// Rolling metadata is conditionally revalidated, dated metadata is immutable,
/// and offline access requires an existing verified cache entry.
pub(crate) fn fetch_tlpdb(
    url: &str,
    cache_dir: &Path,
    policy: MetadataCachePolicy,
    allow_insecure: bool,
) -> Result<Database, PqtyError> {
    validate_remote_url(url, allow_insecure)?;
    let (cache_path, metadata_path) = registry_cache_paths(url, cache_dir);
    let cached = cache_path.is_file();
    if cached && policy != MetadataCachePolicy::Revalidate {
        return verify_cached_tlpdb(url, &cache_path, &metadata_path);
    }
    if policy == MetadataCachePolicy::Offline {
        return Err(PqtyError::Usage(format!(
            "offline mode requires cached Registry Snapshot metadata for {url}"
        )));
    }
    fs::create_dir_all(cache_dir).map_err(PqtyError::io(cache_dir))?;

    let validators = if cached {
        read_registry_cache_metadata(&metadata_path)?
    } else {
        None
    };
    let etag = validators
        .as_ref()
        .and_then(|cached| cached.etag.as_deref());
    let last_modified = validators
        .as_ref()
        .and_then(|cached| cached.last_modified.as_deref());
    // The size is known only once the host answers, so report the wait first.
    let response = match get_with_retry(url, allow_insecure, etag, last_modified, |attempt| {
        progress::download_start(
            progress::DownloadCategory::Registry,
            "texlive.tlpdb",
            url,
            attempt,
            None,
        );
    })? {
        HttpGetOutcome::NotModified => {
            return verify_cached_tlpdb(url, &cache_path, &metadata_path);
        }
        HttpGetOutcome::Response(response) => *response,
    };
    let content_length = response_header(&response, &ureq::http::header::CONTENT_LENGTH)
        .and_then(|length| length.parse::<u64>().ok());
    if let Some(length) = content_length
        && length > MAX_TLPDB_COMPRESSED_BYTES
    {
        return Err(PqtyError::Usage(format!(
            "registry response declares {length} bytes; limit is {MAX_TLPDB_COMPRESSED_BYTES}"
        )));
    }
    progress::download_plan(
        progress::DownloadCategory::Registry,
        1,
        0,
        content_length,
        content_length.map(|_| 0),
    );
    let etag = response_header(&response, &ureq::http::header::ETAG).map(ToString::to_string);
    let last_modified =
        response_header(&response, &ureq::http::header::LAST_MODIFIED).map(ToString::to_string);
    let started = Instant::now();
    let compressed = read_bounded_download(
        response.into_body().into_reader(),
        MAX_TLPDB_COMPRESSED_BYTES,
        url,
        progress::DownloadCategory::Registry,
        "texlive.tlpdb",
        content_length,
        started,
    )?;
    progress::download_complete(
        progress::DownloadCategory::Registry,
        "texlive.tlpdb",
        compressed.len() as u64,
        content_length,
        duration_millis(started.elapsed()),
    );

    let bytes = if Path::new(url)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xz"))
    {
        decompress_xz_bounded(&compressed, MAX_TLPDB_EXPANDED_BYTES, url)?
    } else {
        compressed
    };

    let digest = publish_tlpdb_cache(
        url,
        &cache_path,
        &metadata_path,
        &bytes,
        etag,
        last_modified,
    )?;
    Database::new(cache_path, bytes, digest)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::default_cache_dir_from;
    use crate::store::MetadataCachePolicy;
    use crate::tests::{http_response, serve};

    fn serve_metadata(responses: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<()>) {
        let connections = responses.len();
        let mut responses = responses.into_iter();
        let (url, task) = serve(connections, move |_| responses.next().unwrap());
        (format!("{url}/tlnet/tlpkg/texlive.tlpdb"), task)
    }

    #[test]
    fn registry_metadata_retries_a_transient_failure_of_the_package_host() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("cache");
        let (url, task) = serve_metadata(vec![
            http_response("503 Service Unavailable", b""),
            http_response("200 OK", b"name cm\n\n"),
        ]);
        let cached =
            super::fetch_tlpdb(&url, &root, MetadataCachePolicy::Revalidate, true).unwrap();
        task.join().unwrap();
        assert_eq!(std::fs::read(cached.path).unwrap(), b"name cm\n\n");
    }

    #[test]
    fn registry_metadata_that_did_not_change_is_read_from_the_cache() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("cache");
        let (url, task) = serve_metadata(vec![
            http_response("200 OK\r\nETag: \"a\"", b"name cm\n\n"),
            http_response("304 Not Modified", b""),
        ]);
        for _ in 0..2 {
            let cached =
                super::fetch_tlpdb(&url, &root, MetadataCachePolicy::Revalidate, true).unwrap();
            assert_eq!(std::fs::read(cached.path).unwrap(), b"name cm\n\n");
        }
        task.join().unwrap();
    }

    #[test]
    fn a_leftover_validator_file_does_not_stop_a_fresh_download() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let (url, task) = serve_metadata(vec![http_response("200 OK", b"name cm\n\n")]);
        std::fs::write(super::registry_cache_paths(&url, root).1, b"{").unwrap();
        let cached = super::fetch_tlpdb(&url, root, MetadataCachePolicy::Immutable, true).unwrap();
        task.join().unwrap();
        assert_eq!(std::fs::read(cached.path).unwrap(), b"name cm\n\n");
    }

    #[test]
    fn registry_metadata_gives_up_after_three_attempts_and_names_the_url() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let unavailable = http_response("503 Service Unavailable", b"");
        let (url, task) = serve_metadata(vec![unavailable; 3]);
        let error = super::fetch_tlpdb(&url, root, MetadataCachePolicy::Revalidate, true)
            .unwrap_err()
            .to_string();
        task.join().unwrap();
        assert!(error.contains("after 3 attempt(s)"), "{error}");
        assert!(
            error.contains(&format!("fetch {url}: HTTP status 503")),
            "{error}"
        );
    }

    #[test]
    fn registry_metadata_does_not_retry_a_permanent_failure() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let (url, task) = serve_metadata(vec![http_response("404 Not Found", b"")]);
        let error = super::fetch_tlpdb(&url, root, MetadataCachePolicy::Revalidate, true)
            .unwrap_err()
            .to_string();
        task.join().unwrap();
        assert_eq!(error, format!("fetch {url}: HTTP status 404"));
    }

    #[test]
    fn windows_cache_uses_local_app_data_without_home() {
        let variables = BTreeMap::from([(
            "LOCALAPPDATA",
            OsString::from(r"C:\Users\Ada\AppData\Local"),
        )]);

        assert_eq!(
            default_cache_dir_from(|name| variables.get(name).cloned(), true),
            PathBuf::from(r"C:\Users\Ada\AppData\Local").join("pqty")
        );
    }

    #[test]
    fn explicit_xdg_cache_wins_on_every_platform() {
        let variables = BTreeMap::from([("XDG_CACHE_HOME", OsString::from("/managed/texe"))]);

        assert_eq!(
            default_cache_dir_from(|name| variables.get(name).cloned(), true),
            PathBuf::from("/managed/texe/pqty")
        );
    }
}
