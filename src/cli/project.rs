//! Commands that explore a pqty registry and edit a project's `pqty.toml`.
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use toml_edit::{DocumentMut, Item, Table, value};

use crate::cli::index::RegistrySelection;
use crate::publish::Compatibility;
use crate::{PackageRequest, PqtyError, Release, ReleaseOrigin, atomic_write};

const CONFIG: &str = "pqty.toml";

/// Select packages from the registry and record them in `pqty.toml`.
/// `registry` is the location the user typed, kept as written.
pub(super) fn add(
    selection: &RegistrySelection,
    registry: Option<&str>,
    key: Option<&str>,
    explicit_snapshot: bool,
    names: &[String],
) -> Result<(), PqtyError> {
    let client = selection.client()?;
    let document = client.open(selection.snapshot.as_deref())?;
    let snapshot = &document.snapshot;
    let mut added = Vec::new();
    for name in names {
        let request = PackageRequest::parse(name)?;
        let release = client.release(&document, &request)?;
        if release.origin == ReleaseOrigin::Texlive && request.version.is_none() {
            println!(
                "{} {} comes with the TeX distribution and needs no entry",
                request.name, release.version
            );
            continue;
        }
        if let Some(reason) = document
            .older
            .get(&request.name)
            .and_then(|older| older.get(&release.sequence)?.withdrawn.as_ref())
        {
            eprintln!(
                "pqty: {} {} is withdrawn: {reason}",
                request.name, release.version
            );
        }
        added.push((request.name, release.version));
    }
    if added.is_empty() {
        return Ok(());
    }
    edit(|config| {
        let table = table(config, "registry")?;
        if let Some(registry) = registry {
            table["index"] = value(registry);
            if let Some(key) = key {
                table["key"] = value(key);
            } else {
                table.remove("key");
            }
        }
        // Without a recorded snapshot, an unrelated edit could later move
        // every package to a newer one.
        if explicit_snapshot || !table.contains_key("snapshot") {
            table["snapshot"] = value(snapshot);
        }
        let packages = self::table(config, "packages")?;
        for (name, version) in &added {
            packages[name.as_str()] = value(version);
        }
        Ok(())
    })?;
    for (name, version) in added {
        println!("added {name} {version}");
    }
    Ok(())
}

/// Remove packages from `pqty.toml`.
pub(super) fn remove(names: &[String]) -> Result<(), PqtyError> {
    edit(|config| {
        let packages = table(config, "packages")?;
        for name in names {
            if packages.remove(name).is_none() {
                return Err(usage(format!("{CONFIG} does not select {name}")));
            }
        }
        Ok(())
    })?;
    for name in names {
        println!("removed {name}");
    }
    Ok(())
}

/// Move the project to a snapshot, keeping the versions it selects.
pub(super) fn update(
    selection: &RegistrySelection,
    current: Option<&str>,
) -> Result<(), PqtyError> {
    let client = selection.client()?;
    let document = client.open(selection.snapshot.as_deref())?;
    let snapshot = &document.snapshot;
    for request in &selection.packages {
        client.release(&document, request)?;
    }
    if current == Some(snapshot.as_str()) {
        println!("already at snapshot {snapshot}");
    } else {
        edit(|config| {
            table(config, "registry")?["snapshot"] = value(snapshot);
            Ok(())
        })?;
        println!("moved to snapshot {snapshot}; run `pqty lock` to apply it");
    }
    for request in &selection.packages {
        let newest = &document.packages[&request.name].version;
        if let Some(version) = request.version.as_ref()
            && version != newest
        {
            println!(
                "{} {newest} is available (selected: {version})",
                request.name
            );
        }
    }
    Ok(())
}

/// Find packages by name, description, or shipped filename.
pub(super) fn search(selection: &RegistrySelection, query: &str) -> Result<(), PqtyError> {
    let document = selection.client()?.open(selection.snapshot.as_deref())?;
    let query = query.to_lowercase();
    let mut matches = document
        .packages
        .iter()
        .filter_map(|(name, release)| Some((rank(name, release, &query)?, name, release)))
        .collect::<Vec<_>>();
    matches.sort_by_key(|(rank, name, _)| (*rank, *name));
    let total = matches.len();
    for (_, name, release) in matches.into_iter().take(25) {
        let provenance = match release.origin {
            ReleaseOrigin::Texlive => String::new(),
            ReleaseOrigin::Community => format!(" (pqty add {name})"),
        };
        println!("{name} {}{provenance}", release.version);
        if !release.description.is_empty() {
            println!("  {}", release.description);
        }
    }
    let superseded = document
        .superseded
        .iter()
        .filter(|(file, _)| file.to_lowercase() == query || stem(file) == query)
        .flat_map(|(_, requests)| requests);
    let mut older = 0;
    for request in superseded {
        println!("{request} (older version)");
        older += 1;
    }
    match total {
        0 if older == 0 => Err(usage(format!("no package matches {query}"))),
        0..=25 => Ok(()),
        _ => {
            println!("... and {} more", total - 25);
            Ok(())
        }
    }
}

/// Lower is a better match.
fn rank(name: &str, release: &Release, query: &str) -> Option<u8> {
    let ships = || {
        release.files.iter().any(|path| {
            let file = path.rsplit('/').next().unwrap_or(path).to_lowercase();
            file == query || (is_loadable(&file) && stem(&file) == query)
        })
    };
    if name == query {
        Some(0)
    } else if ships() {
        Some(1)
    } else if name.starts_with(query) {
        Some(2)
    } else if name.contains(query) {
        Some(3)
    } else {
        release
            .description
            .to_lowercase()
            .contains(query)
            .then_some(4)
    }
}

fn is_loadable(file: &str) -> bool {
    matches!(
        Path::new(file).extension().and_then(|value| value.to_str()),
        Some("sty" | "cls" | "bst")
    )
}

fn stem(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(stem, _)| stem)
}

/// Describe one package, its releases, and its published build results.
pub(super) fn info(selection: &RegistrySelection, name: &str) -> Result<(), PqtyError> {
    let request = PackageRequest::parse(name)?;
    let client = selection.client()?;
    let document = client.open(selection.snapshot.as_deref())?;
    let snapshot = &document.snapshot;
    let release = client.release(&document, &request)?;
    println!("{} {}", request.name, release.version);
    if !release.description.is_empty() {
        println!("{}", release.description);
    }
    println!();
    println!("license:   {}", release.license);
    if let Some(homepage) = &release.homepage {
        println!("homepage:  {homepage}");
    }
    println!(
        "origin:    {}",
        match release.origin {
            ReleaseOrigin::Texlive => "TeX Live",
            ReleaseOrigin::Community => "added to this registry",
        }
    );
    println!("published: {}", release.published);
    for artifact in &release.artifacts {
        for url in &artifact.urls {
            if url.contains("://") {
                println!("source:    {url}");
            } else {
                println!("mirrored:  {url}");
            }
        }
    }
    if !release.dependencies.is_empty() {
        println!("requires:  {}", release.dependencies.join(", "));
    }
    println!("files:");
    for file in release.files.iter().take(20) {
        println!("  {file}");
    }
    if release.files.len() > 20 {
        println!("  ... and {} more", release.files.len() - 20);
    }
    println!("versions:");
    let current = &document.packages[&request.name];
    println!("  {}", current.version);
    for older in document
        .older
        .get(&request.name)
        .into_iter()
        .flat_map(|releases| releases.values().rev())
    {
        let withdrawn = older
            .withdrawn
            .as_ref()
            .map_or_else(String::new, |reason| format!(" (withdrawn: {reason})"));
        println!("  {}{withdrawn}", older.version);
    }
    let results = client
        .compatibility(snapshot)
        .and_then(|value| serde_json::from_value::<Compatibility>(value).ok())
        .map(|results| results.of(&request.name))
        .unwrap_or_default();
    if !results.is_empty() {
        println!("build results with snapshot {snapshot}:");
        for result in results {
            println!("  {result}");
        }
    }
    Ok(())
}

fn edit(change: impl FnOnce(&mut DocumentMut) -> Result<(), PqtyError>) -> Result<(), PqtyError> {
    let path = Path::new(CONFIG);
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(PqtyError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let mut config = text
        .parse::<DocumentMut>()
        .map_err(|error| usage(format!("{CONFIG}: {error}")))?;
    change(&mut config)?;
    atomic_write(path, config.to_string().as_bytes())
}

fn table<'a>(config: &'a mut DocumentMut, name: &str) -> Result<&'a mut Table, PqtyError> {
    config
        .entry(name)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| usage(format!("{CONFIG}: `{name}` must be a [{name}] table")))
}

fn usage(message: impl Into<String>) -> PqtyError {
    PqtyError::Usage(message.into())
}
