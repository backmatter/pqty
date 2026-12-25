//! Literal package inputs supplement project-owned source discovery.
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
};

use super::model::is_texmf_runfile;
use crate::{
    InputKind, InputRecord, LockFile, PackageRegistry, ResolvedPackage, UnresolvedRecord,
    normalize_runfile, resolved_from, validate_tds_path,
};

pub(crate) fn has_registry_inputs(lock: &LockFile) -> bool {
    lock.inputs
        .iter()
        .any(|input| literal_input(input).is_some())
        || lock
            .graphics
            .iter()
            .any(|graphic| graphic.resolved_path.is_none() && literal_name(&graphic.name))
}

fn literal_input(input: &InputRecord) -> Option<&str> {
    let name = input.name.trim();
    (matches!(input.kind, InputKind::Input) && input.resolved_path.is_none() && literal_name(name))
        .then_some(name)
}

fn literal_name(name: &str) -> bool {
    !name.contains(['\\', '#', '{', '}'])
        && validate_tds_path(name, "literal package input").is_ok()
}

// The same provider can supply several supported graphic formats. They are
// alternatives, not an ownership ambiguity; prefer the same extension order
// as project-local graphics. Never choose between distinct providers.
pub(super) fn resolve_graphics(
    lock: &mut LockFile,
    index: &impl PackageRegistry,
    closure: &mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
) {
    for graphic in &lock.graphics {
        let name = graphic.name.trim();
        if graphic.resolved_path.is_some() || !literal_name(name) {
            continue;
        }
        let candidates = if Path::new(name).extension().is_some() {
            input_files(index, name)
        } else {
            ["pdf", "png", "jpg", "jpeg", "mps"]
                .iter()
                .flat_map(|extension| input_files(index, &format!("{name}.{extension}")))
                .collect()
        };
        let providers = candidates
            .iter()
            .map(|(provider, _)| provider)
            .collect::<BTreeSet<_>>();
        if providers.is_empty() {
            continue; // The missing project input remains unresolved.
        }
        lock.unresolved.retain(|record| {
            !(record.kind == "graphic"
                && record.name == graphic.name
                && record.source.path == graphic.source.path
                && record.source.line == graphic.source.line)
        });
        if providers.len() != 1
            || candidates
                .iter()
                .filter(|(_, path)| {
                    Path::new(path).extension() == Path::new(&candidates[0].1).extension()
                })
                .count()
                != 1
        {
            lock.unresolved.push(UnresolvedRecord {
                kind: "package".into(),
                name: graphic.name.clone(),
                source: graphic.source.clone(),
                candidates: providers.into_iter().cloned().collect(),
            });
            continue;
        }
        let (provider, path) = &candidates[0];
        let entry = closure
            .entry(provider.clone())
            .or_insert_with(|| resolved_from(index, provider));
        entry.direct = true;
        if !entry.runtime_requests.contains(path) {
            entry.runtime_requests.push(path.clone());
        }
        if !queue.contains(provider) {
            queue.push_back(provider.clone());
        }
    }
}

/// Add the libraries and fonts a project asks for.
///
/// A library file is loaded by the package it belongs to, so it only has to be
/// followed to what it loads itself. A font without a provider is recorded:
/// the document then depends on what is installed on the computer.
pub(super) fn resolve_requests(
    lock: &mut LockFile,
    index: &impl PackageRegistry,
    closure: &mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
) {
    for input in &lock.inputs {
        let found = match input.kind {
            InputKind::Library => index
                .provider_of_file(&input.name)
                .map(|provider| (provider.to_string(), input.name.clone())),
            InputKind::Font => {
                let found = font_provider(index, &input.name, |provider| {
                    closure.contains_key(provider)
                });
                if found.is_none() {
                    lock.unresolved.push(UnresolvedRecord {
                        kind: "font".into(),
                        name: input.name.clone(),
                        source: input.source.clone(),
                        candidates: Vec::new(),
                    });
                }
                found
            }
            _ => None,
        };
        let Some((provider, file)) = found else {
            continue;
        };
        let entry = closure
            .entry(provider.clone())
            .or_insert_with(|| resolved_from(index, &provider));
        entry.direct = true;
        if !entry.runtime_requests.contains(&file) {
            entry.runtime_requests.push(file);
        }
        if !queue.contains(&provider) {
            queue.push_back(provider);
        }
    }
}

/// The provider of a font and one of its files. Packages that ship the same
/// family are interchangeable here, so one that is already `used` wins, and
/// otherwise the first by name.
pub(crate) fn font_provider(
    index: &impl PackageRegistry,
    name: &str,
    used: impl Fn(&str) -> bool,
) -> Option<(String, String)> {
    let providers = index.providers_of_font(name);
    providers
        .iter()
        .find(|(provider, _)| used(provider))
        .or(providers.first())
        .cloned()
}

pub(super) fn resolve_inputs(
    lock: &mut LockFile,
    index: &impl PackageRegistry,
    closure: &mut BTreeMap<String, ResolvedPackage>,
    queue: &mut VecDeque<String>,
) {
    for input in &lock.inputs {
        let Some(name) = literal_input(input) else {
            continue;
        };
        let mut candidates = input_files(index, name);
        if candidates.is_empty() && Path::new(name).extension().is_none() {
            candidates = input_files(index, &format!("{name}.tex"));
        }
        if candidates.is_empty() {
            continue;
        }
        lock.unresolved.retain(|record| {
            !(record.kind == "input"
                && record.name == input.name
                && record.source.path == input.source.path
                && record.source.line == input.source.line)
        });
        if let [(provider, path)] = candidates.as_slice() {
            let entry = closure
                .entry(provider.clone())
                .or_insert_with(|| resolved_from(index, provider));
            entry.direct = true;
            if !entry.runtime_requests.contains(path) {
                entry.runtime_requests.push(path.clone());
            }
            if !queue.contains(provider) {
                queue.push_back(provider.clone());
            }
        } else {
            lock.unresolved.push(UnresolvedRecord {
                kind: "package".into(),
                name: input.name.clone(),
                source: input.source.clone(),
                candidates: candidates
                    .into_iter()
                    .map(|(provider, _)| provider)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            });
        }
    }
}

fn input_files(index: &impl PackageRegistry, request: &str) -> Vec<(String, String)> {
    let request = normalize_runfile(request).1;
    let providers = if request.contains('/') {
        index.providers_of_path(&request)
    } else {
        index.providers_of_file(&request)
    };
    let mut files = Vec::new();
    for provider in providers {
        if let Some(package) = index.package(provider) {
            for file in &package.runfiles {
                if !is_texmf_runfile(file) {
                    continue;
                }
                let path = normalize_runfile(file).1;
                if (request.contains('/') && path == request)
                    || (!request.contains('/') && path.rsplit('/').next() == Some(request.as_str()))
                {
                    files.push((provider.to_string(), path));
                }
            }
        }
    }
    files
}
