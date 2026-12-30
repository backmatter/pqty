use crate::{
    BTreeMap, BTreeSet, CONVERGENCE_REPORT_SCHEMA, ConvergenceReport, ConvergenceStatus,
    ConvergenceUnresolvedReason, InputTrace, LockFile, ObservedInput, PackageByteSource,
    PackageRegistry, Path, PqtyError, ResolvedEnvironment, ResourceKind, TraceReport,
    UnresolvedTraceInput, add_trace_providers, font_filename_is_case_folded, hydrate_lock,
    normalize_trace_path,
};

/// Extend an exact lock with package inputs observed at runtime.
///
/// The operation is transactional: `lock` is changed only when every missing
/// package input resolves against the same registry metadata as the existing
/// lock, all added providers hydrate successfully, and the resulting
/// environment satisfies the complete trace. Callers materialize the updated
/// lock and run their renderer again until this reports `stable`.
///
/// Optional inputs without a provider are reported as unresolved, but the
/// others are still added. If several providers own an optional input, one that
/// is already locked wins, and otherwise the first by name.
///
/// # Errors
///
/// Returns an error when the trace is stale, registry data cannot be resolved,
/// provider bytes cannot be verified, or the candidate environment is invalid.
pub fn converge_trace(
    lock: &mut LockFile,
    trace: &InputTrace,
    index: &impl PackageRegistry,
    source: &PackageByteSource,
    store_dir: &Path,
) -> Result<ConvergenceReport, PqtyError> {
    let previous_environment = ResolvedEnvironment::from_lock(lock)?;
    let initial = previous_environment.reconcile_trace(trace)?;
    if initial.missing.is_empty() {
        return Ok(unchanged_report(
            ConvergenceStatus::Stable,
            initial,
            Vec::new(),
        ));
    }

    validate_convergence_registry(lock, index)?;
    let locked_providers = lock
        .closure
        .iter()
        .map(|entry| entry.provider.as_str())
        .collect::<BTreeSet<_>>();
    let (providers, unresolved) =
        resolve_missing_inputs(index, &initial.missing, &locked_providers);

    if unresolved.iter().any(|item| !item.input.optional) {
        return Ok(unchanged_report(
            ConvergenceStatus::Unresolved,
            initial,
            unresolved,
        ));
    }
    if providers.is_empty() {
        return Ok(unchanged_report(
            ConvergenceStatus::Stable,
            initial,
            unresolved,
        ));
    }

    let mut candidate_lock = lock.clone();
    add_trace_providers(&mut candidate_lock, index, providers);
    hydrate_lock(&mut candidate_lock, index, source, store_dir)?;

    let environment = ResolvedEnvironment::from_lock(&candidate_lock)?;
    // The trace identifies the previous environment (validated above). Check
    // its observations against the candidate environment to prove that the
    // proposed additions actually satisfy it.
    let reconciled = environment.reconcile_trace_inputs(trace);
    if reconciled.missing.iter().any(|input| !input.optional) {
        let unresolved = reconciled
            .missing
            .into_iter()
            .filter(|input| !input.optional)
            .map(|input| provider_did_not_satisfy(index, input))
            .collect();
        return Ok(unchanged_report(
            ConvergenceStatus::Unresolved,
            initial,
            unresolved,
        ));
    }

    let added_providers = candidate_lock
        .closure
        .iter()
        .map(|entry| entry.provider.clone())
        .filter(|provider| !locked_providers.contains(provider.as_str()))
        .collect();
    let report = ConvergenceReport {
        schema: CONVERGENCE_REPORT_SCHEMA.to_string(),
        status: ConvergenceStatus::Changed,
        previous_environment_fingerprint: previous_environment.fingerprint,
        environment_fingerprint: environment.fingerprint,
        added_providers,
        matched: reconciled.matched,
        unresolved,
        ignored: reconciled.ignored,
    };
    *lock = candidate_lock;
    Ok(report)
}

fn resolve_missing_inputs(
    index: &impl PackageRegistry,
    missing: &[ObservedInput],
    locked_providers: &BTreeSet<&str>,
) -> (
    BTreeMap<String, BTreeSet<String>>,
    Vec<UnresolvedTraceInput>,
) {
    let mut providers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unresolved = Vec::new();
    for input in missing {
        let Some((candidate, request, candidates)) = trace_provider_candidates(index, input) else {
            unresolved.push(UnresolvedTraceInput {
                input: input.clone(),
                reason: ConvergenceUnresolvedReason::InvalidRequest,
                candidate: None,
                provider: None,
                candidates: Vec::new(),
            });
            continue;
        };
        let provider = match candidates.as_slice() {
            [provider] => *provider,
            [] => {
                unresolved.push(UnresolvedTraceInput {
                    input: input.clone(),
                    reason: ConvergenceUnresolvedReason::NoProvider,
                    candidate: Some(candidate),
                    provider: None,
                    candidates: Vec::new(),
                });
                continue;
            }
            providers if input.optional => providers
                .iter()
                .find(|provider| locked_providers.contains(**provider))
                .unwrap_or(&providers[0]),
            providers => {
                unresolved.push(UnresolvedTraceInput {
                    input: input.clone(),
                    reason: ConvergenceUnresolvedReason::AmbiguousProvider,
                    candidate: Some(candidate),
                    provider: None,
                    candidates: providers
                        .iter()
                        .map(|provider| (*provider).to_string())
                        .collect(),
                });
                continue;
            }
        };
        if locked_providers.contains(provider) {
            unresolved.push(UnresolvedTraceInput {
                input: input.clone(),
                reason: ConvergenceUnresolvedReason::ProviderAlreadyLocked,
                candidate: Some(candidate),
                provider: Some(provider.to_string()),
                candidates: Vec::new(),
            });
            continue;
        }
        providers
            .entry(provider.to_string())
            .or_default()
            .insert(request);
    }
    (providers, unresolved)
}

fn provider_did_not_satisfy(
    index: &impl PackageRegistry,
    input: ObservedInput,
) -> UnresolvedTraceInput {
    let lookup = trace_provider_candidates(index, &input);
    let candidate = lookup.as_ref().map(|(candidate, _, _)| candidate.clone());
    let candidates = lookup
        .as_ref()
        .map(|(_, _, providers)| {
            providers
                .iter()
                .map(|provider| (*provider).to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let provider = (candidates.len() == 1).then(|| candidates[0].clone());
    UnresolvedTraceInput {
        input,
        reason: ConvergenceUnresolvedReason::ProviderDidNotSatisfy,
        candidate,
        provider,
        candidates,
    }
}

pub(crate) fn stable_convergence_report(
    lock: &LockFile,
    trace: &InputTrace,
) -> Result<Option<ConvergenceReport>, PqtyError> {
    let reconciled = ResolvedEnvironment::from_lock(lock)?.reconcile_trace(trace)?;
    Ok(reconciled
        .missing
        .is_empty()
        .then(|| unchanged_report(ConvergenceStatus::Stable, reconciled, Vec::new())))
}

/// The report of a trace that leaves the lock as it is.
fn unchanged_report(
    status: ConvergenceStatus,
    reconciled: TraceReport,
    unresolved: Vec<UnresolvedTraceInput>,
) -> ConvergenceReport {
    ConvergenceReport {
        schema: CONVERGENCE_REPORT_SCHEMA.to_string(),
        status,
        previous_environment_fingerprint: reconciled.environment_fingerprint.clone(),
        environment_fingerprint: reconciled.environment_fingerprint,
        added_providers: Vec::new(),
        matched: reconciled.matched,
        unresolved,
        ignored: reconciled.ignored,
    }
}

pub(crate) fn trace_provider_candidates<'a>(
    index: &'a impl PackageRegistry,
    input: &ObservedInput,
) -> Option<(String, String, Vec<&'a str>)> {
    if input.resolved.is_none() && matches!(input.kind.as_ref(), Some(ResourceKind::FontFamily)) {
        let matches = index.font_file_candidates(&input.requested);
        let candidate = match matches.as_slice() {
            [(filename, _)] => (*filename).to_string(),
            _ => input.requested.clone(),
        };
        let request = Path::new(&candidate)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && *name != "." && *name != "..")?
            .to_string();
        let providers = matches.into_iter().map(|(_, provider)| provider).collect();
        return Some((candidate, request, providers));
    }
    let (mut candidate, mut providers) = if let Some(path) = input.resolved.as_deref() {
        let normalized = normalize_trace_path(path);
        (normalized.to_string(), index.providers_of_path(normalized))
    } else {
        let request = input.requested.replace('\\', "/");
        let providers = index.providers_of_file(&request);
        (request, providers)
    };
    if providers.is_empty() && font_filename_is_case_folded(input.kind.as_ref()) {
        let folded = candidate.to_ascii_lowercase();
        providers = if input.resolved.is_some() {
            index.providers_of_path(&folded)
        } else {
            index.providers_of_file(&folded)
        };
        if !providers.is_empty() {
            candidate = folded;
        }
    }
    let raw = candidate.as_str();
    if raw.is_empty() || raw.contains(['#', '{', '}']) {
        return None;
    }
    let request = Path::new(raw)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .map(ToString::to_string)?;
    Some((candidate, request, providers))
}

/// The names of the files that a lock lacks, without directories. There is no
/// such list for a font family, whose name is not the one of its files.
pub(crate) fn names_to_lock(
    lock: &LockFile,
    trace: &InputTrace,
) -> Result<Option<BTreeSet<String>>, PqtyError> {
    let reconciled = ResolvedEnvironment::from_lock(lock)?.reconcile_trace(trace)?;
    let mut names = BTreeSet::new();
    for input in &reconciled.missing {
        if input.resolved.is_none() && input.kind == Some(ResourceKind::FontFamily) {
            return Ok(None);
        }
        for path in std::iter::once(&input.requested).chain(&input.resolved) {
            let path = path.replace('\\', "/");
            let name = path.rsplit('/').next().unwrap_or_default();
            // The names of font files are also looked up like this.
            names.insert(name.to_ascii_lowercase());
            names.insert(name.to_string());
        }
    }
    Ok(Some(names))
}

fn validate_convergence_registry(
    lock: &LockFile,
    index: &impl PackageRegistry,
) -> Result<(), PqtyError> {
    for current in index.registries() {
        let locked = lock
            .registries
            .iter()
            .find(|registry| registry.id == current.id)
            .ok_or_else(|| {
                PqtyError::Usage(format!(
                    "registry {} is not present in the lock; convergence cannot change registries",
                    current.id
                ))
            })?;
        let locked_digest = locked.metadata_digest.as_deref().ok_or_else(|| {
            PqtyError::Usage(
                "lock has no registry metadata digest; recreate it with `pqty lock` before converging"
                    .to_string(),
            )
        })?;
        let current_digest = current.metadata_digest.as_deref().ok_or_else(|| {
            PqtyError::Usage("selected registry has no metadata digest".to_string())
        })?;
        if locked.kind != current.kind
            || locked.snapshot != current.snapshot
            || locked_digest != current_digest
        {
            return Err(PqtyError::Usage(format!(
                "selected registry metadata does not match the locked snapshot\n  locked:  {locked_digest}\n  selected: {current_digest}"
            )));
        }
    }
    Ok(())
}
