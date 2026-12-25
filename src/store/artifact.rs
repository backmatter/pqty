//! Verified downloads named by pqty registry releases.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufReader, Read, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use super::FileVisitor;
use super::archive::{container_expanded_limit, decompress_xz_file, extract_required_container};
use super::container::{
    container_cache_path, copy_container, fetch_verified_container, open_cached_container,
};
use super::http::RETRY_BACKOFF;
use crate::{
    Artifact, ArtifactFormat, MAX_ARCHIVE_ENTRY_BYTES, PqtyError, normalize_runfile, progress,
    publish_verifiable_file, temporary_file,
};

/// How release artifacts are fetched and cached.
pub(super) struct ArtifactAccess<'a> {
    pub(super) cache_dir: &'a Path,
    pub(super) offline: bool,
    pub(super) allow_insecure: bool,
}

/// Visit every requested file of a release exactly once.
pub(super) fn visit_artifacts(
    provider: &str,
    artifacts: &[Artifact],
    runfiles: &[String],
    access: &ArtifactAccess<'_>,
    visitor: &mut FileVisitor<'_>,
) -> Result<(), PqtyError> {
    crate::registry::validate_artifacts(provider, artifacts, std::iter::empty())?;
    if let [artifact] = artifacts
        && artifact.members.is_empty()
    {
        let (path, file) = open_verified(provider, artifact, access)?;
        return extract_required_container(
            BufReader::new(file),
            &path,
            provider,
            runfiles,
            container_expanded_limit(artifact.size),
            visitor,
        );
    }
    let mut pending = runfiles
        .iter()
        .map(|runfile| normalize_runfile(runfile).1)
        .collect::<BTreeSet<_>>();
    for artifact in artifacts {
        // One archive member may supply several TDS paths.
        let mut wanted = BTreeMap::<&str, Vec<String>>::new();
        for (path, member) in &artifact.members {
            if pending.remove(path) {
                wanted
                    .entry(member)
                    .or_default()
                    .push(normalize_runfile(path).0);
            }
        }
        if wanted.is_empty() {
            continue;
        }
        let (path, file) = open_verified(provider, artifact, access)?;
        visit_members(provider, artifact, &path, file, wanted, visitor)?;
    }
    if pending.is_empty() {
        Ok(())
    } else {
        Err(PqtyError::Usage(format!(
            "no artifact of {provider} supplies {}",
            pending.into_iter().collect::<Vec<_>>().join(", ")
        )))
    }
}

fn visit_members(
    provider: &str,
    artifact: &Artifact,
    path: &Path,
    file: fs::File,
    mut wanted: BTreeMap<&str, Vec<String>>,
    visitor: &mut FileVisitor<'_>,
) -> Result<(), PqtyError> {
    let limit = container_expanded_limit(artifact.size);
    match artifact.format {
        ArtifactFormat::File => {
            let mut file = file;
            for placement in wanted.into_values().flatten() {
                file.seek(SeekFrom::Start(0))
                    .map_err(|source| io_error(path, source))?;
                visitor(&placement, &mut file)?;
            }
            return Ok(());
        }
        ArtifactFormat::Zip => visit_zip(provider, path, file, &mut wanted, limit, visitor)?,
        ArtifactFormat::TarGz => visit_tar(
            provider,
            path,
            LimitedReader::new(flate2::read::GzDecoder::new(BufReader::new(file)), limit),
            &mut wanted,
            visitor,
        )?,
        ArtifactFormat::TarXz => {
            let expanded = decompress_xz_file(&mut BufReader::new(file), path, provider, limit)?;
            visit_tar(provider, path, expanded, &mut wanted, visitor)?;
        }
    }
    if wanted.is_empty() {
        Ok(())
    } else {
        Err(PqtyError::Usage(format!(
            "artifact of {provider} is missing {}",
            wanted.into_keys().collect::<Vec<_>>().join(", ")
        )))
    }
}

fn visit_zip(
    provider: &str,
    path: &Path,
    file: fs::File,
    wanted: &mut BTreeMap<&str, Vec<String>>,
    limit: u64,
    visitor: &mut FileVisitor<'_>,
) -> Result<(), PqtyError> {
    let invalid = |error: zip::result::ZipError| {
        PqtyError::Usage(format!("cannot read ZIP artifact of {provider}: {error}"))
    };
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).map_err(invalid)?;
    let mut total = 0_u64;
    for (member, placements) in std::mem::take(wanted) {
        let Some(index) = archive.index_for_name(member) else {
            wanted.insert(member, placements);
            continue;
        };
        for placement in placements {
            let entry = archive.by_index(index).map_err(invalid)?;
            if !entry.is_file() {
                return Err(not_a_file(provider, member));
            }
            total = total.saturating_add(entry.size());
            if entry.size() > MAX_ARCHIVE_ENTRY_BYTES || total > limit {
                return Err(too_large(provider, path));
            }
            // The declared size is untrusted, so bound the actual bytes too.
            visitor(&placement, &mut LimitedReader::new(entry, limit))?;
        }
    }
    Ok(())
}

fn visit_tar(
    provider: &str,
    path: &Path,
    reader: impl Read,
    wanted: &mut BTreeMap<&str, Vec<String>>,
    visitor: &mut FileVisitor<'_>,
) -> Result<(), PqtyError> {
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().map_err(|source| io_error(path, source))? {
        let mut entry = entry.map_err(|source| io_error(path, source))?;
        let name = entry
            .path()
            .ok()
            .and_then(|name| name.to_str().map(ToString::to_string));
        let Some(placements) = name.as_deref().and_then(|name| wanted.remove(name)) else {
            continue;
        };
        let name = name.unwrap_or_default();
        if !entry.header().entry_type().is_file() {
            return Err(not_a_file(provider, &name));
        }
        let [placement] = placements.as_slice() else {
            return Err(PqtyError::Usage(format!(
                "artifact of {provider} installs the tar member {name} more than once"
            )));
        };
        visitor(placement, &mut entry)?;
        if wanted.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Return the cached download, fetching it from the first location that serves
/// the recorded bytes. The open handle has been verified in full.
fn open_verified(
    provider: &str,
    artifact: &Artifact,
    access: &ArtifactAccess<'_>,
) -> Result<(PathBuf, fs::File), PqtyError> {
    let path = artifact_cache_path(access.cache_dir, provider, artifact);
    let file = open_cached_container(
        &path,
        provider,
        &artifact.checksum,
        artifact.size,
        access.offline,
        || {
            fs::create_dir_all(access.cache_dir)
                .map_err(|source| io_error(access.cache_dir, source))?;
            fetch(provider, artifact, access, &path)
        },
    )?;
    Ok((path, file))
}

/// Containers keep the name used for TeX Live downloads, so both share a cache.
pub(super) fn artifact_cache_path(
    cache_dir: &Path,
    provider: &str,
    artifact: &Artifact,
) -> PathBuf {
    let checksum = artifact
        .checksum
        .split_once(':')
        .map_or(artifact.checksum.as_str(), |(_, hex)| hex);
    let container = container_cache_path(cache_dir, provider, checksum);
    let extension = match artifact.format {
        ArtifactFormat::TarXz => return container,
        ArtifactFormat::TarGz => "tar.gz",
        ArtifactFormat::Zip => "zip",
        ArtifactFormat::File => "file",
    };
    cache_dir.join(format!(
        "{provider}.{}.{extension}",
        &checksum[..checksum.len().min(16)]
    ))
}

fn fetch(
    provider: &str,
    artifact: &Artifact,
    access: &ArtifactAccess<'_>,
    cache_path: &Path,
) -> Result<(), PqtyError> {
    let mut errors = Vec::new();
    let mut attempt = 0;
    // Whether an author's host answered, but not with the recorded file. TeX Live
    // containers have no member list, and nobody can select them away.
    let mut refused = false;
    for url in &artifact.urls {
        if let Some(local) = local_path(url) {
            match copy_local(provider, artifact, &local, cache_path) {
                Ok(()) => return Ok(()),
                Err(error) => errors.push(format!("{url}: {error}")),
            }
            continue;
        }
        if access.offline {
            continue;
        }
        for retry in 0..=RETRY_BACKOFF.len() {
            attempt += 1;
            progress::download_start(
                progress::DownloadCategory::Packages,
                provider,
                url,
                attempt,
                Some(artifact.size),
            );
            match fetch_verified_container(
                url,
                provider,
                &artifact.checksum,
                artifact.size,
                artifact.size,
                access.allow_insecure,
                cache_path,
            ) {
                Ok(()) => return Ok(()),
                Err(failure) => {
                    errors.push(format!("{url}: {}", failure.error));
                    // The checksum decides what is acceptable, so a location
                    // that is gone or changed only means trying the next one.
                    if !failure.retryable {
                        refused |= failure.answered
                            && matches!(failure.error, PqtyError::Usage(_))
                            && !artifact.members.is_empty();
                        break;
                    }
                }
            }
            if let Some(delay) = RETRY_BACKOFF.get(retry) {
                std::thread::sleep(*delay);
            }
        }
    }
    if access.offline && errors.is_empty() {
        return Err(PqtyError::Usage(format!(
            "offline mode requires cached content for package {provider}"
        )));
    }
    let advice = if refused {
        format!(
            "\nIts author may have removed or replaced the file. Put a copy of it into the project and run `pqty remove {provider}`, or select another version from `pqty info {provider}`"
        )
    } else {
        String::new()
    };
    Err(PqtyError::Usage(format!(
        "could not fetch package {provider} from its recorded location(s):\n  {}{advice}",
        errors.join("\n  ")
    )))
}

fn copy_local(
    provider: &str,
    artifact: &Artifact,
    source: &Path,
    cache_path: &Path,
) -> Result<(), PqtyError> {
    let mut reader = fs::File::open(source).map_err(|error| io_error(source, error))?;
    let mut file = temporary_file(cache_path, "download")?;
    copy_container(
        &mut reader,
        &mut file,
        provider,
        &artifact.checksum,
        artifact.size,
        false,
    )?;
    publish_verifiable_file(file, cache_path)
}

/// The path of a `file://` URL, which only a registry read from a local
/// directory produces.
pub(super) fn local_path(url: &str) -> Option<PathBuf> {
    url.starts_with("file://")
        .then(|| url::Url::parse(url).ok()?.to_file_path().ok())
        .flatten()
}

/// Fails, instead of silently ending, once an archive expands past its limit.
struct LimitedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R> LimitedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
        }
    }
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.remaining = self
            .remaining
            .checked_sub(count as u64)
            .ok_or_else(|| std::io::Error::other("artifact exceeds its decompression limit"))?;
        Ok(count)
    }
}

fn not_a_file(provider: &str, member: &str) -> PqtyError {
    PqtyError::Usage(format!(
        "artifact member {member} of {provider} is not a regular file"
    ))
}

fn too_large(provider: &str, path: &Path) -> PqtyError {
    PqtyError::Usage(format!(
        "artifact of {provider} exceeds its expanded size limit: {}",
        path.display()
    ))
}

fn io_error(path: &Path, source: std::io::Error) -> PqtyError {
    PqtyError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// One file read from a release's artifacts while publishing it.
pub(crate) struct InspectedFile {
    pub(crate) path: String,
    /// Alternative filenames for each literal package request in the file.
    pub(crate) requests: Vec<Vec<String>>,
}

/// Downloads for registry maintenance, verified against their checksums.
pub(crate) struct ArtifactCache {
    directory: PathBuf,
    offline: bool,
}

impl ArtifactCache {
    pub(crate) fn new(offline: bool) -> Self {
        Self {
            directory: super::default_cache_dir().join("containers"),
            offline,
        }
    }

    #[cfg(test)]
    pub(crate) fn at(directory: PathBuf) -> Self {
        Self {
            directory,
            offline: true,
        }
    }

    /// Place a download in the cache, as if it had been fetched for `provider`.
    #[cfg(test)]
    pub(crate) fn seed(&self, provider: &str, artifact: &Artifact, bytes: &[u8]) {
        fs::create_dir_all(&self.directory).unwrap();
        fs::write(
            artifact_cache_path(&self.directory, provider, artifact),
            bytes,
        )
        .unwrap();
    }

    fn access(&self) -> ArtifactAccess<'_> {
        ArtifactAccess {
            cache_dir: &self.directory,
            offline: self.offline,
            allow_insecure: false,
        }
    }

    /// Read every file of a release, returning its content integrity.
    pub(crate) fn inspect(
        &self,
        provider: &str,
        artifacts: &[Artifact],
        files: &[String],
    ) -> Result<(String, Vec<InspectedFile>), PqtyError> {
        let mut stored = Vec::with_capacity(files.len());
        let mut inspected = Vec::with_capacity(files.len());
        visit_artifacts(
            provider,
            artifacts,
            files,
            &self.access(),
            &mut |path, reader| {
                let path = normalize_runfile(path).1;
                let mut bytes = Vec::new();
                let (digest, _) = super::stream::copy_hashed(
                    reader,
                    &mut bytes,
                    MAX_ARCHIVE_ENTRY_BYTES,
                    Path::new(&path),
                )?;
                inspected.push(InspectedFile {
                    requests: super::hydrate::literal_requests(&path, &bytes),
                    path: path.clone(),
                });
                stored.push(super::object::StoredFile {
                    tds_path: path,
                    digest: format!("sha256:{digest}"),
                });
                Ok(())
            },
        )?;
        Ok((super::object::provider_integrity(&stored)?, inspected))
    }

    /// Copy one already inspected artifact, verifying it again on the way.
    pub(crate) fn copy_to(&self, artifact: &Artifact, output: &Path) -> Result<(), PqtyError> {
        let checksum = &artifact.checksum;
        let suffix = &checksum[checksum.find(':').map_or(0, |at| at + 1)..];
        let suffix = format!(".{}.", &suffix[..suffix.len().min(16)]);
        let source = fs::read_dir(&self.directory)
            .map_err(|source| io_error(&self.directory, source))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(&suffix))
            })
            .ok_or_else(|| PqtyError::Usage(format!("artifact {checksum} is not cached")))?;
        copy_local("mirrored artifact", artifact, &source, output)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use sha2::{Digest as _, Sha256};

    use super::*;
    use crate::tests::temporary_test_root;

    struct Download {
        root: PathBuf,
        artifact: Artifact,
    }

    impl Download {
        fn new(format: ArtifactFormat, bytes: &[u8], members: &[(&str, &str)]) -> Self {
            let root = temporary_test_root("artifact");
            fs::create_dir_all(&root).unwrap();
            let path = root.join("download");
            fs::write(&path, bytes).unwrap();
            Self {
                artifact: Artifact {
                    urls: vec![url::Url::from_file_path(&path).unwrap().to_string()],
                    format,
                    checksum: format!("sha256:{}", hex::encode(Sha256::digest(bytes))),
                    size: bytes.len() as u64,
                    members: members
                        .iter()
                        .map(|(path, member)| ((*path).to_string(), (*member).to_string()))
                        .collect(),
                },
                root,
            }
        }

        fn read(&self) -> Result<Vec<(String, String)>, PqtyError> {
            let files = self.artifact.members.keys().cloned().collect::<Vec<_>>();
            let mut found = Vec::new();
            visit_artifacts(
                "demo",
                std::slice::from_ref(&self.artifact),
                &files,
                &ArtifactAccess {
                    cache_dir: &self.root.join("cache"),
                    offline: false,
                    allow_insecure: true,
                },
                &mut |path, reader| {
                    let mut text = String::new();
                    reader
                        .read_to_string(&mut text)
                        .map_err(|source| io_error(Path::new(path), source))?;
                    found.push((path.to_string(), text));
                    Ok(())
                },
            )?;
            found.sort();
            Ok(found)
        }

        fn error(&self) -> String {
            self.read().unwrap_err().to_string()
        }
    }

    impl Drop for Download {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    const STYLE: &str = "tex/latex/demo/demo.sty";

    fn tar_gz(kind: tar::EntryType, member: &str, body: &[u8]) -> Vec<u8> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        if kind.is_symlink() {
            header.set_link_name("/etc/passwd").unwrap();
        }
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        archive.append_data(&mut header, member, body).unwrap();
        archive.into_inner().unwrap().finish().unwrap()
    }

    fn zip_with(write: impl FnOnce(&mut zip::ZipWriter<std::io::Cursor<Vec<u8>>>)) -> Vec<u8> {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        write(&mut archive);
        archive.finish().unwrap().into_inner()
    }

    fn options() -> zip::write::SimpleFileOptions {
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
    }

    #[test]
    fn every_format_supplies_exactly_the_named_members() {
        let expected = [(format!("texmf-dist/{STYLE}"), "% demo".to_string())];
        let zip = zip_with(|archive| {
            for (name, body) in [("kit/demo.sty", "% demo"), ("kit/other.sty", "% no")] {
                archive.start_file(name, options()).unwrap();
                archive.write_all(body.as_bytes()).unwrap();
            }
        });
        let tar = tar_gz(tar::EntryType::Regular, "kit/demo.sty", b"% demo");
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(tar.as_slice())
            .read_to_end(&mut plain)
            .unwrap();
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut plain.as_slice(), &mut xz).unwrap();
        for (format, bytes, member) in [
            (ArtifactFormat::File, b"% demo".to_vec(), "demo.sty"),
            (ArtifactFormat::Zip, zip, "kit/demo.sty"),
            (ArtifactFormat::TarGz, tar, "kit/demo.sty"),
            (ArtifactFormat::TarXz, xz, "kit/demo.sty"),
        ] {
            let download = Download::new(format, &bytes, &[(STYLE, member)]);
            assert_eq!(download.read().unwrap(), expected, "{format:?}");
        }
        // A single-file download names exactly one member.
        let copy = "tex/latex/demo/copy.sty";
        let download = Download::new(
            ArtifactFormat::File,
            b"% demo",
            &[(STYLE, "demo.sty"), (copy, "demo.sty")],
        );
        assert!(download.error().contains("one member"));
    }

    #[test]
    fn hostile_or_incomplete_archives_are_rejected() {
        let link = tar_gz(tar::EntryType::Symlink, "kit/demo.sty", b"");
        let download = Download::new(ArtifactFormat::TarGz, &link, &[(STYLE, "kit/demo.sty")]);
        assert!(
            download.error().contains("not a regular file"),
            "{}",
            download.error()
        );

        let link = zip_with(|archive| {
            archive
                .add_symlink("kit/demo.sty", "/etc/passwd", options())
                .unwrap();
        });
        let download = Download::new(ArtifactFormat::Zip, &link, &[(STYLE, "kit/demo.sty")]);
        assert!(
            download.error().contains("not a regular file"),
            "{}",
            download.error()
        );

        let empty = zip_with(|_| {});
        let download = Download::new(ArtifactFormat::Zip, &empty, &[(STYLE, "kit/demo.sty")]);
        assert!(download.error().contains("missing kit/demo.sty"));

        for (path, member) in [
            (STYLE, "../demo.sty"),
            (STYLE, "/demo.sty"),
            ("../../demo.sty", "demo.sty"),
            ("tlpkg/demo.sty", "demo.sty"),
        ] {
            let download = Download::new(ArtifactFormat::Zip, &empty, &[(path, member)]);
            assert!(download.read().is_err(), "{path} from {member}");
        }
    }

    #[test]
    fn a_small_archive_cannot_expand_without_limit() {
        let mut bomb = LimitedReader::new(std::io::repeat(0), 1024);
        let error = std::io::copy(&mut bomb, &mut std::io::sink()).unwrap_err();
        assert!(error.to_string().contains("decompression limit"), "{error}");
        let mut exact = LimitedReader::new(&b"1234"[..], 4);
        assert_eq!(std::io::copy(&mut exact, &mut std::io::sink()).unwrap(), 4);
    }

    #[test]
    fn changed_or_missing_downloads_fall_back_to_the_next_location() {
        let mut download = Download::new(ArtifactFormat::File, b"% demo", &[(STYLE, "demo.sty")]);
        let good = download.artifact.urls[0].clone();
        let changed = download.root.join("changed");
        fs::write(&changed, b"% evil").unwrap();
        let changed = url::Url::from_file_path(&changed).unwrap().to_string();
        let gone = url::Url::from_file_path(download.root.join("gone"))
            .unwrap()
            .to_string();
        download.artifact.urls = vec![gone.clone(), changed.clone()];
        let error = download.error();
        assert!(error.contains("checksum mismatch"), "{error}");
        // Nothing here came from a host, so there is no author to blame.
        assert!(!error.contains("Its author"), "{error}");
        assert_eq!(
            fs::read_dir(download.root.join("cache")).unwrap().count(),
            0
        );
        download.artifact.urls = vec![gone, changed, good];
        assert_eq!(download.read().unwrap()[0].1, "% demo");
    }

    #[test]
    fn a_download_its_author_removed_or_replaced_says_what_to_do() {
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                while reader.read_line(&mut request).unwrap() > 2 {}
                let answer = if request.starts_with("GET /gone") {
                    "404 Not Found\r\nContent-Length: 0\r\n\r\n"
                } else {
                    "200 OK\r\nContent-Length: 8\r\n\r\n% longer"
                };
                write!(
                    socket,
                    "HTTP/1.1 {}",
                    answer.replacen("\r\n", "\r\nConnection: close\r\n", 1)
                )
                .unwrap();
            }
        });
        let mut download = Download::new(ArtifactFormat::File, b"% demo", &[(STYLE, "demo.sty")]);
        download.artifact.urls = vec![format!("{host}/gone"), format!("{host}/replaced")];
        let error = download.error();
        for expected in ["status 404", "larger file for demo", "`pqty remove demo`"] {
            assert!(error.contains(expected), "{error}");
        }

        // Without a connection, the author is not the reason.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        download.artifact.urls = vec![
            format!("http://{address}/demo.sty"),
            "https://no-such-host.invalid/demo.sty".into(),
        ];
        let error = download.error();
        assert!(!error.contains("Its author"), "{error}");
    }
}
