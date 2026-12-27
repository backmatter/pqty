use std::collections::{BTreeMap, VecDeque};

use crate::registry::model::{IndexPackage, PackageRegistry};
use crate::registry::tlpdb::TlpdbIndex;
use crate::{
    ConsumerRequirements, LOCK_SCHEMA, LOCK_SCHEMA_V2, LockFile, LockStage, PackageSource,
    PackageSourceKind, PqtyError, RegistryKind, ResolvedPackage, UnresolvedRecord,
    non_local_requests, normalize_runfile, validate_provider_identifier, validate_tds_path,
};

pub(crate) fn resolved_from(index: &impl PackageRegistry, provider: &str) -> ResolvedPackage {
    let meta = index.package(provider);
    let (version, dependencies) = meta.map_or_else(
        || ("tlrev:unknown".to_string(), Vec::new()),
        |meta| {
            (
                meta.version.clone(),
                meta.depends
                    .iter()
                    .filter(|dependency| {
                        index
                            .package(dependency)
                            .is_some_and(IndexPackage::belongs_to_package_layer)
                    })
                    .cloned()
                    .collect(),
            )
        },
    );
    let (container_checksum, container_size) = meta.map_or((None, None), |meta| {
        (meta.container_checksum.clone(), meta.container_size)
    });
    ResolvedPackage {
        provider: provider.to_string(),
        version,
        source: PackageSource {
            registry: Some(index.registry_of(provider).id),
            kind: PackageSourceKind::Registry,
            locator: provider.to_string(),
            container_checksum,
            container_size,
            artifacts: index
                .release(provider)
                .map_or_else(Vec::new, |release| release.artifacts.clone()),
        },
        satisfies: Vec::new(),
        integrity: None,
        dependencies,
        direct: false,
        requested_by: Vec::new(),
        store_key: None,
        engines: Vec::new(),
        font_maps: meta.map_or_else(Vec::new, |meta| meta.font_maps.clone()),
        hyphenation: meta.map_or_else(Vec::new, |meta| meta.hyphenation.clone()),
        runtime_requests: Vec::new(),
        files: Vec::new(),
    }
}

/// Take or create the closure entry of a provider that is required directly.
fn require_provider<'a>(
    index: &impl PackageRegistry,
    closure: &'a mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
    provider: &str,
) -> &'a mut ResolvedPackage {
    if !queue.iter().any(|queued| queued == provider) {
        queue.push_back(provider.to_string());
    }
    let entry = closure
        .entry(provider.to_string())
        .or_insert_with(|| resolved_from(index, provider));
    entry.direct = true;
    entry
}

/// Require a provider for one of its runtime files.
pub(super) fn require_file(
    index: &impl PackageRegistry,
    closure: &mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
    provider: &str,
    file: String,
) {
    let entry = require_provider(index, closure, queue, provider);
    if !entry.runtime_requests.contains(&file) {
        entry.runtime_requests.push(file);
    }
}

/// Resolve every non-local class, package, and bibliography-style request
/// against a package registry.
///
/// The function replaces the lock's registry provenance and provider closure,
/// then advances it to [`LockStage::Resolved`]. Requests with no unique
/// provider are retained in [`LockFile::unresolved`] rather than causing an
/// immediate error; call [`crate::validate_lock`] or use the higher-level CLI
/// before treating the result as complete.
pub fn resolve(lock: &mut LockFile, index: &impl PackageRegistry) {
    lock.unresolved
        .retain(|item| item.kind != "package" && item.kind != "font");

    let mut closure: BTreeMap<String, ResolvedPackage> = BTreeMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut unresolved = Vec::new();

    for (_, name, extension, source) in non_local_requests(lock) {
        match index.providers_of(name, &[extension]).as_slice() {
            [provider] => {
                let entry = require_provider(index, &mut closure, &mut queue, provider);
                if !entry.satisfies.iter().any(|satisfied| satisfied == name) {
                    entry.satisfies.push(name.to_string());
                }
            }
            providers => unresolved.push(UnresolvedRecord {
                kind: "package".to_string(),
                name: name.to_string(),
                source: source.clone(),
                candidates: providers
                    .iter()
                    .map(|provider| (*provider).to_string())
                    .collect(),
            }),
        }
    }
    lock.unresolved.extend(unresolved);

    super::inputs::resolve_inputs(lock, index, &mut closure, &mut queue);

    super::inputs::resolve_graphics(lock, index, &mut closure, &mut queue);

    super::inputs::resolve_requests(lock, index, &mut closure, &mut queue);

    expand_dependencies(index, &mut closure, &mut queue);

    lock.registries = index.registries();
    lock.schema = if lock
        .registries
        .iter()
        .any(|registry| registry.kind == RegistryKind::Pqty)
    {
        LOCK_SCHEMA_V2
    } else {
        LOCK_SCHEMA
    }
    .to_string();
    lock.selections = index.selections().to_vec();
    lock.closure = closure.into_values().collect();
    lock.stage = LockStage::Resolved;
}

/// Add generic runtime file/provider requirements to an already resolved lock.
///
/// This is deliberately engine-neutral: a caller supplies registry filenames
/// or provider names, while pqty owns resolution, provenance, and hydration.
///
/// # Errors
///
/// Returns an error when a provider is unknown or a file request has no unique
/// owner. Exact TDS paths may be used to disambiguate shared basenames.
pub fn require_runtime(
    lock: &mut LockFile,
    index: &TlpdbIndex,
    files: &[String],
    providers: &[String],
) -> Result<(), PqtyError> {
    let registry = index.registry();
    validate_runtime_registry(lock, &registry)?;
    let mut closure = lock
        .closure
        .clone()
        .into_iter()
        .map(|entry| (entry.provider.clone(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut queue = VecDeque::new();

    add_required_providers(index, providers, &mut closure, &mut queue)?;
    add_required_files(index, files, &mut closure, &mut queue)?;
    expand_dependencies(index, &mut closure, &mut queue);
    normalize_runtime_closure(&mut closure);

    lock.registries = index.registries();
    lock.closure = closure.into_values().collect();
    merge_consumer_requirements(lock, files, providers)?;
    lock.stage = LockStage::Resolved;
    Ok(())
}

fn validate_runtime_registry(lock: &LockFile, registry: &crate::Registry) -> Result<(), PqtyError> {
    if !lock.registries.is_empty()
        && lock
            .registries
            .iter()
            .all(|locked| locked.metadata_digest != registry.metadata_digest)
    {
        return Err(PqtyError::Usage(
            "runtime requirements cannot change the lock's registry snapshot".to_string(),
        ));
    }
    Ok(())
}

fn add_required_providers(
    index: &TlpdbIndex,
    providers: &[String],
    closure: &mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
) -> Result<(), PqtyError> {
    for provider in providers {
        let provider = provider.trim();
        validate_provider_identifier(provider, "required provider")?;
        if index.package(provider).is_none() {
            return Err(PqtyError::Usage(format!(
                "required provider is absent from the selected registry: {provider}"
            )));
        }
        require_provider(index, closure, queue, provider);
    }
    Ok(())
}

fn add_required_files(
    index: &TlpdbIndex,
    files: &[String],
    closure: &mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
) -> Result<(), PqtyError> {
    for file in files {
        let file = file.trim();
        validate_tds_path(file, "required runtime file")?;
        let normalized = normalize_runfile(file).1;
        let candidates = if normalized.contains('/') {
            index.providers_of_path(&normalized)
        } else {
            index.providers_of_file(&normalized)
        };
        let provider = match candidates.as_slice() {
            [provider] => *provider,
            [] => {
                let suggestions = index.suggestions(&normalized);
                let hint = if suggestions.is_empty() {
                    String::new()
                } else {
                    format!("; run `pqty add {}`", suggestions.join("` or `pqty add "))
                };
                return Err(PqtyError::Usage(format!(
                    "no provider in the selected registry ships required runtime file {file}{hint}"
                )));
            }
            providers => {
                return Err(PqtyError::Usage(format!(
                    "required runtime file {file} is ambiguous; use its exact TDS path\n  providers: {}",
                    providers.join(", ")
                )));
            }
        };
        require_file(index, closure, queue, provider, normalized);
    }
    Ok(())
}

/// Add what the queued providers depend on, and what those depend on.
pub(crate) fn expand_dependencies(
    index: &impl PackageRegistry,
    closure: &mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
) {
    while let Some(provider) = queue.pop_front() {
        let dependencies = closure
            .get(&provider)
            .map(|entry| entry.dependencies.clone())
            .unwrap_or_default();
        for dependency in dependencies {
            // Binary-only, collection, and installation providers stay outside
            // the package-data closure.
            if index
                .package(&dependency)
                .is_none_or(|package| !package.belongs_to_package_layer())
            {
                continue;
            }
            if let Some(entry) = closure.get_mut(&dependency) {
                if !entry.requested_by.contains(&provider) {
                    entry.requested_by.push(provider.clone());
                }
            } else {
                let mut entry = resolved_from(index, &dependency);
                entry.requested_by.push(provider.clone());
                closure.insert(dependency.clone(), entry);
                queue.push_back(dependency);
            }
        }
    }
}

fn normalize_runtime_closure(closure: &mut BTreeMap<String, ResolvedPackage>) {
    for entry in closure.values_mut() {
        entry.requested_by.sort();
        entry.requested_by.dedup();
        entry.runtime_requests.sort();
        entry.runtime_requests.dedup();
    }
}

fn merge_consumer_requirements(
    lock: &mut LockFile,
    files: &[String],
    providers: &[String],
) -> Result<(), PqtyError> {
    let requirements = normalized_consumer_requirements(files, providers)?;
    let merged = &mut lock.consumer_requirements;
    merged.providers.extend(requirements.providers);
    merged.files.extend(requirements.files);
    for list in [&mut merged.providers, &mut merged.files] {
        list.sort();
        list.dedup();
    }
    Ok(())
}

pub(crate) fn normalized_consumer_requirements(
    files: &[String],
    providers: &[String],
) -> Result<ConsumerRequirements, PqtyError> {
    let mut requirements = ConsumerRequirements::default();
    for provider in providers {
        let provider = provider.trim();
        validate_provider_identifier(provider, "required provider")?;
        requirements.providers.push(provider.to_string());
    }
    for file in files {
        let file = file.trim();
        validate_tds_path(file, "required runtime file")?;
        requirements.files.push(normalize_runfile(file).1);
    }
    requirements.providers.sort();
    requirements.providers.dedup();
    requirements.files.sort();
    requirements.files.dedup();
    Ok(requirements)
}
