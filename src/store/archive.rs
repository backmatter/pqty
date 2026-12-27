use crate::store::normalize_runfile;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, Write};
use std::path::Path;

use crate::{
    MAX_ARCHIVE_ENTRY_BYTES, MAX_CONTAINER_EXPANDED_BYTES, MAX_PROVIDER_RUNFILES,
    MIN_CONTAINER_EXPANDED_BYTES, PqtyError, temporary_file, validate_tds_path,
};

pub(crate) struct BoundedWriter<W> {
    inner: W,
    written: u64,
    limit: u64,
    description: String,
}

impl<W> BoundedWriter<W> {
    pub(crate) fn new(inner: W, limit: u64, description: impl Into<String>) -> Self {
        Self {
            inner,
            written: 0,
            limit,
            description: description.into(),
        }
    }
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.written.saturating_add(bytes.len() as u64) > self.limit {
            return Err(io::Error::other(format!(
                "{} exceeded the {}-byte decompression limit",
                self.description, self.limit
            )));
        }
        let written = self.inner.write(bytes)?;
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(super) fn decompress_xz_bounded(
    compressed: &[u8],
    limit: u64,
    description: &str,
) -> Result<Vec<u8>, PqtyError> {
    let mut output = BoundedWriter::new(Vec::new(), limit, description);
    lzma_rs::xz_decompress(&mut std::io::BufReader::new(compressed), &mut output)
        .map_err(|error| PqtyError::Usage(format!("xz decompress {description}: {error:?}")))?;
    Ok(output.inner)
}

pub(super) fn container_expanded_limit(compressed_size: u64) -> u64 {
    compressed_size
        .saturating_mul(64)
        .clamp(MIN_CONTAINER_EXPANDED_BYTES, MAX_CONTAINER_EXPANDED_BYTES)
}

pub(super) fn extract_required_container(
    mut compressed: impl io::BufRead,
    cache_path: &Path,
    provider: &str,
    runfiles: &[String],
    expanded_limit: u64,
    visitor: &mut super::FileVisitor<'_>,
) -> Result<(), PqtyError> {
    if runfiles.len() > MAX_PROVIDER_RUNFILES {
        return Err(PqtyError::Usage(format!(
            "provider {provider} requests more than {MAX_PROVIDER_RUNFILES} archive entries"
        )));
    }
    let mut file = decompress_xz_file(&mut compressed, cache_path, provider, expanded_limit)?;
    visit_required_tar(&mut file, provider, runfiles, visitor)
}

/// Decompress an XZ container into a temporary file positioned at its start.
pub(super) fn decompress_xz_file(
    compressed: &mut impl io::BufRead,
    cache_path: &Path,
    provider: &str,
    expanded_limit: u64,
) -> Result<tempfile::NamedTempFile, PqtyError> {
    let mut output = BoundedWriter::new(
        temporary_file(cache_path, "expanded")?,
        expanded_limit,
        provider,
    );
    lzma_rs::xz_decompress(compressed, &mut output).map_err(|error| {
        PqtyError::Usage(format!("xz decompress container {provider}: {error:?}"))
    })?;
    // The expanded archive is scratch data that never outlives this process, so
    // it is not flushed to disk.
    let mut file = output.inner;
    file.rewind().map_err(PqtyError::io(file.path()))?;
    Ok(file)
}

pub(super) fn visit_required_tar(
    reader: impl Read,
    provider: &str,
    runfiles: &[String],
    visitor: &mut super::FileVisitor<'_>,
) -> Result<(), PqtyError> {
    let container = Path::new("<container>");
    let mut aliases = BTreeMap::new();
    let mut required = BTreeSet::new();
    for runfile in runfiles {
        validate_tds_path(runfile, "registry runfile")?;
        let (placement, bare) = normalize_runfile(runfile);
        if !required.insert(placement.clone()) {
            return Err(PqtyError::Usage(format!(
                "provider {provider} repeats required runfile {runfile}"
            )));
        }
        for alias in [runfile.clone(), bare, placement.clone()] {
            if let Some(previous) = aliases.insert(alias, placement.clone())
                && previous != placement
            {
                return Err(PqtyError::Usage(format!(
                    "provider {provider} has colliding runfile aliases"
                )));
            }
        }
    }

    let mut archive = tar::Archive::new(reader);
    let mut selected = BTreeSet::new();
    let mut selected_bytes = 0_u64;
    let entries = archive.entries().map_err(PqtyError::io(container))?;
    for entry in entries {
        let mut entry = entry.map_err(PqtyError::io(container))?;
        let path = entry.path().map_err(PqtyError::io(container))?;
        let path = path
            .to_str()
            .ok_or_else(|| {
                PqtyError::Usage("container contains a path that is not valid UTF-8".to_string())
            })?
            .to_string();
        let entry_type = entry.header().entry_type();
        validate_container_entry_path(&path, entry_type)?;
        if entry_type.is_dir() {
            continue;
        }
        let Some(placement) = aliases.get(&path) else {
            continue;
        };
        if !entry_type.is_file() {
            return Err(PqtyError::Usage(format!(
                "required container entry {path} for {provider} is not a regular file"
            )));
        }
        let declared_size = entry.header().size().map_err(PqtyError::io(container))?;
        if declared_size > MAX_ARCHIVE_ENTRY_BYTES {
            return Err(PqtyError::Usage(format!(
                "container entry {path} declares {declared_size} bytes; per-entry limit is {MAX_ARCHIVE_ENTRY_BYTES}"
            )));
        }
        selected_bytes += declared_size;
        if selected_bytes > MAX_CONTAINER_EXPANDED_BYTES {
            return Err(PqtyError::Usage(format!(
                "selected runfiles for {provider} exceed the {MAX_CONTAINER_EXPANDED_BYTES}-byte provider limit"
            )));
        }
        if !selected.insert(placement.clone()) {
            return Err(PqtyError::Usage(format!(
                "container for {provider} repeats required entry {path}"
            )));
        }
        visitor(placement, &mut entry)?;
        if entry
            .read(&mut [0_u8; 1])
            .map_err(PqtyError::io(container))?
            != 0
        {
            return Err(PqtyError::Usage(
                "archive visitor did not consume its selected file".to_string(),
            ));
        }
    }
    let missing = required.difference(&selected).cloned().collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(PqtyError::Usage(format!(
            "container {provider} is missing required runfile(s): {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

fn validate_container_entry_path(path: &str, entry_type: tar::EntryType) -> Result<(), PqtyError> {
    let path = if entry_type.is_dir() {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    validate_tds_path(path, "container entry path")
}

#[cfg(test)]
pub(super) fn extract_required_tar(
    reader: impl Read,
    provider: &str,
    runfiles: &[String],
) -> Result<Vec<(String, Vec<u8>)>, PqtyError> {
    let mut files = BTreeMap::new();
    visit_required_tar(reader, provider, runfiles, &mut |path, reader| {
        files.insert(
            path.to_owned(),
            crate::store::http::read_bounded(reader, MAX_ARCHIVE_ENTRY_BYTES, path)?,
        );
        Ok(())
    })?;
    Ok(files.into_iter().collect())
}
