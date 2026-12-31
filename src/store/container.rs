use crate::store::DOWNLOAD_PROGRESS_INTERVAL;
use crate::store::archive::{container_expanded_limit, extract_required_container};
use crate::store::http::{
    DEFAULT_TLNET_CONTAINER_FALLBACKS, FetchFailure, HttpGetOutcome, RETRY_BACKOFF,
    get_with_safe_redirects_classified, response_header, transient_io, validate_remote_url,
};

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256, Sha512};

use crate::{
    DEFAULT_TLNET, MAX_CONTAINER_COMPRESSED_BYTES, PackageByteSource, PqtyError, lowercase_hex,
    progress, publish_replaceable_file, temporary_file, validate_provider_identifier,
};

pub(super) struct ContainerRequest<'a> {
    pub(super) base_url: &'a str,
    pub(super) cache_dir: &'a Path,
    pub(super) provider: &'a str,
    pub(super) expected_sha512: Option<&'a str>,
    pub(super) expected_size: Option<u64>,
    pub(super) offline: bool,
    pub(super) allow_insecure: bool,
    pub(super) runfiles: &'a [String],
}

/// How many containers come at the same time. One host serves them all.
const DOWNLOADS: usize = 6;

pub(super) fn fetch_container_runfiles(
    request: &ContainerRequest<'_>,
    visitor: &mut super::FileVisitor<'_>,
) -> Result<(), PqtyError> {
    let &ContainerRequest {
        base_url,
        cache_dir,
        provider,
        expected_sha512,
        expected_size,
        offline,
        allow_insecure,
        runfiles,
    } = request;
    validate_provider_identifier(provider, "container provider")?;
    validate_remote_url(base_url, allow_insecure)?;
    let (Some(checksum), Some(size)) = (expected_sha512, expected_size) else {
        return Err(PqtyError::Usage(format!(
            "remote container {provider} has no locked SHA-512 checksum and size"
        )));
    };
    if !lowercase_hex(checksum, 128) {
        return Err(PqtyError::Usage(format!(
            "container {provider} has a malformed SHA-512 checksum"
        )));
    }
    if size > MAX_CONTAINER_COMPRESSED_BYTES {
        return Err(PqtyError::Usage(format!(
            "container {provider} declares {size} bytes; maximum supported size is {MAX_CONTAINER_COMPRESSED_BYTES}"
        )));
    }
    let urls = container_urls(base_url, provider);
    let cache_path = container_cache_path(cache_dir, provider, checksum);
    if offline && !cache_path.is_file() {
        return Err(PqtyError::Usage(format!(
            "offline mode requires cached container content for provider {provider}"
        )));
    }
    let compressed = open_cached_container(&cache_path, provider, checksum, size, offline, || {
        fs::create_dir_all(cache_dir).map_err(PqtyError::io(cache_dir))?;
        fetch_container_from_candidates(
            &urls,
            provider,
            checksum,
            size,
            allow_insecure,
            &cache_path,
        )
    })?;
    extract_required_container(
        std::io::BufReader::new(compressed),
        &cache_path,
        provider,
        runfiles,
        container_expanded_limit(size),
        visitor,
    )
}

/// Open a cached download whose complete content matches its checksum, calling
/// `fetch` when it is absent. Cached downloads are not synced, so one that a
/// power loss damaged is replaced as well, unless the caller is offline.
pub(super) fn open_cached_container(
    cache_path: &Path,
    provider: &str,
    checksum: &str,
    size: u64,
    offline: bool,
    fetch: impl FnOnce() -> Result<(), PqtyError>,
) -> Result<fs::File, PqtyError> {
    // Verify the open handle before decompression, including cached containers.
    let open = || {
        let mut file = fs::File::open(cache_path).map_err(PqtyError::io(cache_path))?;
        copy_container(
            &mut file,
            &mut std::io::sink(),
            provider,
            checksum,
            size,
            false,
        )?;
        file.seek(SeekFrom::Start(0))
            .map_err(PqtyError::io(cache_path))?;
        Ok(file)
    };
    if cache_path.is_file() {
        let cached = open();
        if cached.is_ok() || offline {
            return cached;
        }
    }
    fetch()?;
    open()
}

/// Download the containers that are not in the cache, several at a time. A
/// checksum fixes each of them, and who opens it later checks it again.
pub(super) fn prefetch_containers(
    source: &PackageByteSource,
    wanted: &[(&str, &str, u64)],
) -> Result<(), PqtyError> {
    let PackageByteSource::Remote {
        base_url,
        cache_dir,
        offline: false,
        allow_insecure,
    } = source.of_provider(false)
    else {
        return Ok(());
    };
    fs::create_dir_all(cache_dir).map_err(PqtyError::io(cache_dir))?;
    let next = AtomicUsize::new(0);
    let output = progress::output();
    let work = || {
        progress::configure(output);
        while let Some((provider, checksum, size)) =
            wanted.get(next.fetch_add(1, Ordering::Relaxed))
        {
            let path = container_cache_path(cache_dir, provider, checksum);
            if path.is_file() {
                continue;
            }
            let urls = container_urls(base_url, provider);
            let done = fetch_container_from_candidates(
                &urls,
                provider,
                checksum,
                *size,
                *allow_insecure,
                &path,
            );
            if done.is_err() {
                // Nobody has to start another one.
                next.store(wanted.len(), Ordering::Relaxed);
                return done;
            }
        }
        Ok(())
    };
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..DOWNLOADS).map(|_| scope.spawn(work)).collect();
        let done = workers.into_iter().map(|worker| {
            let done = worker.join();
            done.unwrap_or_else(|_| Err(PqtyError::usage("a download ended without a result")))
        });
        done.collect::<Vec<_>>().into_iter().collect()
    })
}

fn fetch_container_from_candidates(
    urls: &[String],
    provider: &str,
    expected_sha512: &str,
    expected_size: u64,
    allow_insecure: bool,
    cache_path: &Path,
) -> Result<(), PqtyError> {
    // Three attempts per source, with a bounded backoff. Retry only classified
    // transport failures; policy/integrity/local-I/O errors stop here.
    let backoff = RETRY_BACKOFF;
    let mut errors = Vec::new();
    let mut attempt = 0;
    for candidate in urls {
        for retry in 0..=backoff.len() {
            attempt += 1;
            progress::download_start(
                progress::DownloadCategory::Packages,
                provider,
                candidate,
                attempt,
                Some(expected_size),
            );
            match fetch_verified_container(
                candidate,
                provider,
                expected_sha512,
                expected_size,
                allow_insecure,
                cache_path,
            ) {
                Ok(()) => return Ok(()),
                Err(failure) if !failure.retryable => return Err(failure.error),
                Err(failure) => errors.push(format!(
                    "{candidate} (attempt {attempt}): {}",
                    failure.error
                )),
            }
            if let Some(delay) = backoff.get(retry) {
                std::thread::sleep(*delay);
            }
        }
    }
    Err(PqtyError::Usage(format!(
        "container fetch failed for {provider} across {} checked source(s), after {attempt} attempt(s):\n  {}",
        urls.len(),
        errors.join("\n  ")
    )))
}

pub(super) fn container_urls(base_url: &str, provider: &str) -> Vec<String> {
    let base = base_url.trim_end_matches('/');
    let mut bases = vec![base];
    if base == DEFAULT_TLNET {
        bases.extend(DEFAULT_TLNET_CONTAINER_FALLBACKS);
    }
    bases
        .into_iter()
        .map(|base| format!("{base}/archive/{provider}.tar.xz"))
        .collect()
}

pub(super) fn fetch_verified_container(
    url: &str,
    provider: &str,
    expected_sha512: &str,
    expected_size: u64,
    allow_insecure: bool,
    cache_path: &Path,
) -> Result<(), FetchFailure> {
    let started = Instant::now();
    let response = match get_with_safe_redirects_classified(url, allow_insecure, None, None)? {
        HttpGetOutcome::Response(response) => *response,
        HttpGetOutcome::NotModified => {
            return Err(PqtyError::Usage(format!(
                "fetch {url}: unexpected HTTP 304 without a cached container"
            ))
            .into());
        }
    };
    if response_header(&response, &ureq::http::header::CONTENT_LENGTH)
        .and_then(|length| length.parse::<u64>().ok())
        .is_some_and(|length| length > expected_size)
    {
        return Err(PqtyError::Usage(format!(
            "the host offers a larger file for {provider} than the recorded {expected_size} bytes"
        ))
        .into());
    }
    let mut file = temporary_file(cache_path, "download")?;
    let mut reader = TransportReader {
        inner: response.into_body().into_reader(),
        retryable: false,
    };
    copy_container(
        &mut reader,
        &mut file,
        provider,
        expected_sha512,
        expected_size,
        true,
    )
    .map_err(|error| FetchFailure {
        error,
        retryable: reader.retryable,
        answered: true,
    })?;
    publish_replaceable_file(file, cache_path)?;
    progress::download_complete(
        progress::DownloadCategory::Packages,
        provider,
        expected_size,
        Some(expected_size),
        duration_millis(started.elapsed()),
    );
    Ok(())
}
// Only errors produced by reading the HTTP body can be transport retries.
// Disk writes/publication failures and checksum/size failures stay terminal.
struct TransportReader<R> {
    inner: R,
    retryable: bool,
}
impl<R: Read> Read for TransportReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buffer).inspect_err(|error| {
            self.retryable = transient_io(error);
        })
    }
}

pub(super) fn copy_container(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    provider: &str,
    checksum: &str,
    expected_size: u64,
    report_progress: bool,
) -> Result<(), PqtyError> {
    let started = Instant::now();
    let mut last = Instant::now();
    // Release artifacts name their algorithm; TeX Live checksums are SHA-512.
    let (mut sha256, checksum) = match checksum.strip_prefix("sha256:") {
        Some(checksum) => (Some(Sha256::new()), checksum),
        None => (None, checksum.strip_prefix("sha512:").unwrap_or(checksum)),
    };
    let mut sha512 = sha256.is_none().then(Sha512::new);
    let size = super::stream::copy_observed(
        reader,
        writer,
        expected_size,
        Path::new(provider),
        |bytes, size| {
            if let Some(hash) = &mut sha256 {
                hash.update(bytes);
            }
            if let Some(hash) = &mut sha512 {
                hash.update(bytes);
            }
            if report_progress && last.elapsed() >= DOWNLOAD_PROGRESS_INTERVAL {
                progress::download_progress(
                    progress::DownloadCategory::Packages,
                    provider,
                    size,
                    Some(expected_size),
                    duration_millis(started.elapsed()),
                );
                last = Instant::now();
            }
        },
    )?;
    if size != expected_size {
        return Err(PqtyError::Usage(format!(
            "container size mismatch for {provider}: expected {expected_size}, got {size}"
        )));
    }
    let actual = sha256
        .map(|hash| hex::encode(hash.finalize()))
        .or_else(|| sha512.map(|hash| hex::encode(hash.finalize())));
    if actual.as_deref() != Some(checksum) {
        return Err(PqtyError::Usage(format!(
            "container checksum mismatch for {provider}"
        )));
    }
    Ok(())
}

pub(super) fn container_cache_path(cache_dir: &Path, provider: &str, checksum: &str) -> PathBuf {
    cache_dir.join(format!(
        "{provider}.{}.tar.xz",
        &checksum[..checksum.len().min(16)]
    ))
}

pub(super) fn read_bounded_download(
    mut reader: impl Read,
    limit: u64,
    description: &str,
    category: progress::DownloadCategory,
    item: &str,
    bytes_total: Option<u64>,
    started: Instant,
) -> Result<Vec<u8>, PqtyError> {
    let capacity = bytes_total
        .and_then(|bytes| usize::try_from(bytes.min(limit)).ok())
        .unwrap_or_default();
    let mut bytes = Vec::with_capacity(capacity);
    let mut last_emitted = Instant::now();
    super::stream::copy_observed(
        &mut reader,
        &mut bytes,
        limit,
        Path::new(description),
        |_, size| {
            if last_emitted.elapsed() >= DOWNLOAD_PROGRESS_INTERVAL {
                progress::download_progress(
                    category,
                    item,
                    size,
                    bytes_total,
                    duration_millis(started.elapsed()),
                );
                last_emitted = Instant::now();
            }
        },
    )?;
    Ok(bytes)
}

pub(super) fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{http_response, serve};
    use std::thread;

    fn serve_container(bytes: &[u8]) -> (String, thread::JoinHandle<()>) {
        let response = http_response("200 OK", bytes);
        let (url, task) = serve(1, move |_| response.clone());
        (format!("{url}/container.tar.xz"), task)
    }

    fn serve_sequence(responses: Vec<Vec<u8>>, cache: PathBuf) -> (String, thread::JoinHandle<()>) {
        let connections = responses.len();
        let mut responses = responses.into_iter();
        let (url, task) = serve(connections, move |_| {
            // A prior interrupted attempt must have removed its staging file
            // and kept the existing cache bytes before the next GET starts.
            assert_eq!(fs::read(&cache).unwrap(), b"previous verified cache");
            assert_eq!(fs::read_dir(cache.parent().unwrap()).unwrap().count(), 1);
            responses.next().unwrap()
        });
        (format!("{url}/container.tar.xz"), task)
    }

    #[test]
    fn transient_status_and_body_disconnect_retry_with_clean_staging() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let output = root.join("container.tar.xz");
        fs::write(&output, b"previous verified cache").unwrap();
        let bytes = b"complete verified container";
        let complete = http_response("200 OK", bytes);
        let interrupted = complete[..complete.len() - bytes.len() + 5].to_vec();
        let (url, task) = serve_sequence(
            vec![
                http_response("503 Service Unavailable", b""),
                interrupted,
                complete,
            ],
            output.clone(),
        );
        fetch_container_from_candidates(
            &[url],
            "fixture",
            &hex::encode(Sha512::digest(bytes)),
            bytes.len() as u64,
            true,
            &output,
        )
        .unwrap();
        task.join().unwrap();
        assert_eq!(fs::read(&output).unwrap(), bytes);
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }

    #[test]
    fn transient_retries_stop_after_three_attempts_without_replacing_cache() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let output = root.join("container.tar.xz");
        fs::write(&output, b"previous verified cache").unwrap();
        let response = http_response("429 Too Many Requests", b"");
        let (url, task) = serve_sequence(vec![response; 3], output.clone());
        let error =
            fetch_container_from_candidates(&[url], "fixture", &"00".repeat(64), 10, true, &output)
                .unwrap_err();
        assert!(error.to_string().contains("after 3 attempt(s)"));
        task.join().unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"previous verified cache");
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }

    #[test]
    fn integrity_size_redirect_and_permanent_status_failures_are_terminal() {
        for response in [
            http_response("200 OK", b"bad"),
            b"HTTP/1.1 200 OK\r\nContent-Length: 999\r\nConnection: close\r\n\r\n".to_vec(),
            http_response("404 Not Found", b""),
            http_response("302 Found\r\nLocation: ftp://example.invalid/unsafe", b""),
        ] {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path();
            let output = root.join("container.tar.xz");
            fs::write(&output, b"previous verified cache").unwrap();
            let (url, task) = serve_sequence(vec![response], output.clone());
            let failure = fetch_container_from_candidates(
                &[url],
                "fixture",
                &hex::encode(Sha512::digest(b"yes")),
                3,
                true,
                &output,
            )
            .unwrap_err();
            assert!(
                !failure.to_string().contains("container fetch failed"),
                "{failure}"
            );
            task.join().unwrap();
            assert_eq!(fs::read(&output).unwrap(), b"previous verified cache");
            assert_eq!(fs::read_dir(root).unwrap().count(), 1);
        }
    }

    #[test]
    fn several_containers_are_prefetched_and_one_failure_ends_it() {
        let temporary = tempfile::tempdir().unwrap();
        let bytes = b"verified synthetic container bytes";
        let checksum = hex::encode(Sha512::digest(bytes));
        let size = bytes.len() as u64;
        let response = http_response("200 OK", bytes);
        let (url, task) = serve(3, move |_| response.clone());
        let source = PackageByteSource::Remote {
            base_url: url,
            cache_dir: temporary.path().to_owned(),
            offline: false,
            allow_insecure: true,
        };
        let wanted = ["one", "two", "three"].map(|name| (name, checksum.as_str(), size));
        // The second time, all of them are there.
        prefetch_containers(&source, &wanted).unwrap();
        task.join().unwrap();
        prefetch_containers(&source, &wanted).unwrap();
        for (name, ..) in wanted {
            let path = container_cache_path(temporary.path(), name, &checksum);
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        let response = http_response("404 Not Found", b"");
        let (url, task) = serve(1, move |_| response.clone());
        let source = PackageByteSource::Remote {
            base_url: url,
            cache_dir: temporary.path().to_owned(),
            offline: false,
            allow_insecure: true,
        };
        assert!(prefetch_containers(&source, &[("four", &checksum, size)]).is_err());
        task.join().unwrap();
    }

    #[test]
    fn downloads_publish_only_complete_verified_containers_and_preserve_previous_cache() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let output = root.join("container.tar.xz");
        let bytes = b"verified synthetic container bytes";
        let checksum = hex::encode(Sha512::digest(bytes));
        let size = bytes.len() as u64;
        let (url, task) = serve_container(bytes);
        fetch_verified_container(&url, "fixture", &checksum, size, true, &output).unwrap();
        task.join().unwrap();
        assert_eq!(fs::read(&output).unwrap(), bytes);
        let (url, task) = serve_container(&vec![b'x'; bytes.len()]);
        assert!(
            fetch_verified_container(&url, "fixture", &checksum, size, true, &output)
                .unwrap_err()
                .to_string()
                .contains("checksum mismatch")
        );
        task.join().unwrap();
        assert_eq!(fs::read(&output).unwrap(), bytes);
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }
}
