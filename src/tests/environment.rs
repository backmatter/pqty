use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::tests::convergence_fixture;
use crate::{
    ConsumerRequirements, ConvergenceReport, ConvergenceStatus, ConvergenceUnresolvedReason,
    ENVIRONMENT_SCHEMA, Environment, InputTrace, LOCK_SCHEMA, LockFile, LockStage, LockedFile,
    ObservedInput, PackageByteSource, PackageRegistry, PackageSource, PackageSourceKind, PqtyError,
    Registry, RegistryKind, ResolvedEnvironment, ResolvedPackage, ResourceKind, SourceRecord,
    TRACE_SCHEMA, TlpdbIndex, TraceScope, converge_trace, load_convergence_index,
};

#[test]
fn environment_manifest_reconciles_engine_neutral_traces() {
    let lock = environment_test_lock();
    let environment = ResolvedEnvironment::from_lock(&lock).unwrap();
    assert_eq!(environment.schema, ENVIRONMENT_SCHEMA);
    assert_eq!(environment.font_maps, vec!["foo.map"]);

    let report = environment
        .reconcile_trace(&InputTrace {
            schema: TRACE_SCHEMA.to_string(),
            producer: Some("test-engine".to_string()),
            environment_fingerprint: Some(environment.fingerprint.clone()),
            inputs: vec![
                ObservedInput {
                    requested: "foo.sty".to_string(),
                    resolved: Some("texmf-dist/tex/latex/foo/foo.sty".to_string()),
                    scope: TraceScope::Package,
                    kind: Some(ResourceKind::Tex),
                    optional: false,
                },
                ObservedInput {
                    requested: "plain.fmt".to_string(),
                    resolved: None,
                    scope: TraceScope::Engine,
                    kind: Some(ResourceKind::Format),
                    optional: false,
                },
                ObservedInput {
                    requested: "missing.sty".to_string(),
                    resolved: None,
                    scope: TraceScope::Package,
                    kind: Some(ResourceKind::Tex),
                    optional: false,
                },
                ObservedInput {
                    requested: "foo.sty".to_string(),
                    resolved: Some("tex/latex/other/foo.sty".to_string()),
                    scope: TraceScope::Package,
                    kind: Some(ResourceKind::Tex),
                    optional: false,
                },
            ],
        })
        .unwrap();
    assert_eq!(report.matched.len(), 1);
    assert_eq!(report.matched[0].owner, "foo");
    assert_eq!(report.ignored.len(), 1);
    assert_eq!(report.missing.len(), 2);
}

fn environment_test_lock() -> LockFile {
    let files = vec![
        LockedFile {
            tds_path: "tex/latex/foo/foo.sty".to_string(),
            kind: ResourceKind::Tex,
        },
        LockedFile {
            tds_path: "fonts/map/dvips/foo/foo.map".to_string(),
            kind: ResourceKind::Map,
        },
    ];
    let integrity = format!("sha256-{}", BASE64.encode([3_u8; 32]));
    LockFile {
        schema: LOCK_SCHEMA.to_string(),
        stage: LockStage::Exact,
        generated_with: "test".to_string(),
        environment: Environment::default(),
        registries: vec![Registry {
            id: "test".to_string(),
            kind: RegistryKind::Tlnet,
            url: "https://example.invalid/tlnet".to_string(),
            snapshot: Some("2026-07-26".to_string()),
            metadata_digest: Some(format!("sha256:{}", "11".repeat(32))),
        }],
        consumer_requirements: ConsumerRequirements::default(),
        root: "main.tex".to_string(),
        sources: vec![SourceRecord {
            path: "main.tex".to_string(),
            digest: format!("sha256:{}", "22".repeat(32)),
        }],
        document_class: None,
        loaded_classes: Vec::new(),
        packages: Vec::new(),
        inputs: Vec::new(),
        bibliographies: Vec::new(),
        graphics: Vec::new(),
        selections: Vec::new(),
        closure: vec![ResolvedPackage {
            provider: "foo".to_string(),
            version: "tlrev:1".to_string(),
            source: PackageSource {
                registry: Some("test".to_string()),
                kind: PackageSourceKind::Registry,
                locator: "foo".to_string(),
                container_checksum: None,
                container_size: None,
                artifacts: Vec::new(),
            },
            satisfies: vec!["foo".to_string()],
            integrity: Some(integrity),
            dependencies: Vec::new(),
            direct: true,
            requested_by: Vec::new(),
            store_key: Some(format!("sha256:{}", "03".repeat(32))),
            engines: Vec::new(),
            font_maps: vec!["foo.map".to_string()],
            hyphenation: Vec::new(),
            runtime_requests: Vec::new(),
            files,
        }],
        unresolved: Vec::new(),
    }
}

#[test]
fn property_trace_reconciliation_partitions_generated_input_orders() {
    let lock: LockFile =
        serde_json::from_str(include_str!("../../tests/golden/v1/lock-exact.json")).unwrap();
    let environment = ResolvedEnvironment::from_lock(&lock).unwrap();
    let inputs = vec![
        ObservedInput {
            requested: "foo.sty".to_string(),
            resolved: Some("tex/latex/foo/foo.sty".to_string()),
            scope: TraceScope::Package,
            kind: Some(ResourceKind::Tex),
            optional: false,
        },
        ObservedInput {
            requested: "missing.sty".to_string(),
            resolved: None,
            scope: TraceScope::Package,
            kind: Some(ResourceKind::Tex),
            optional: false,
        },
        ObservedInput {
            requested: "main.tex".to_string(),
            resolved: Some("main.tex".to_string()),
            scope: TraceScope::Project,
            kind: Some(ResourceKind::Tex),
            optional: false,
        },
    ];
    for rotation in 0..inputs.len() {
        let mut generated = inputs.clone();
        generated.rotate_left(rotation);
        let report = environment
            .reconcile_trace(&InputTrace {
                schema: TRACE_SCHEMA.to_string(),
                producer: Some("property-test".to_string()),
                environment_fingerprint: Some(environment.fingerprint.clone()),
                inputs: generated,
            })
            .unwrap();
        assert_eq!(
            report.matched.len() + report.missing.len() + report.ignored.len(),
            inputs.len()
        );
        assert_eq!(report.matched.len(), 1);
        assert_eq!(report.matched[0].owner, "foo");
        assert_eq!(report.missing.len(), 1);
        assert_eq!(report.ignored.len(), 1);
    }
}

/// Converge against the distribution and the store of [`convergence_fixture`].
fn converge(
    lock: &mut LockFile,
    trace: &InputTrace,
    index: &TlpdbIndex,
    root: &Path,
) -> Result<ConvergenceReport, PqtyError> {
    converge_trace(
        lock,
        trace,
        index,
        &PackageByteSource::local_texlive(root),
        &root.join("store"),
    )
}

#[test]
fn a_registry_without_the_requested_files_answers_with_its_identity_alone() {
    let (temporary, _, _) = convergence_fixture();
    let path = temporary.path().join("tlpkg/texlive.tlpdb");
    let database = crate::registry::Database::read(&path).unwrap();
    let whole = TlpdbIndex::from_database(&database, None).unwrap();
    let load = |names: &[&str]| {
        let names = names.iter().map(ToString::to_string).collect();
        TlpdbIndex::from_database(&database, Some(&names)).unwrap()
    };
    // A directory and a part of a name are no file of that name.
    for names in [&[][..], &["hyperref.cfg", "alpha", "pha.sty"]] {
        let index = load(names);
        assert_eq!(index.registry(), whole.registry());
        assert_eq!(index.provider_of_file("alpha.sty"), None);
    }
    let index = load(&["hyperref.cfg", "alpha.sty"]);
    assert_eq!(index.registry(), whole.registry());
    assert_eq!(index.provider_of_file("alpha.sty"), Some("alpha"));
    assert_eq!(index.provider_of_file("beta.sty"), Some("beta"));
}

#[test]
fn trace_convergence_adds_and_hydrates_a_deterministic_provider_closure() {
    let (temporary, index, mut lock) = convergence_fixture();
    let root = temporary.path();
    let (reloaded, registry_url) =
        load_convergence_index(&lock, None, None, None, false, false).unwrap();
    assert!(registry_url.is_none());
    assert_eq!(reloaded.registry(), index.registry());
    let previous = ResolvedEnvironment::from_lock(&lock).unwrap().fingerprint;
    let mut trace = InputTrace {
        schema: TRACE_SCHEMA.to_string(),
        producer: Some("test-engine".to_string()),
        environment_fingerprint: Some(previous.clone()),
        inputs: vec![
            ObservedInput {
                requested: "alpha.sty".to_string(),
                resolved: Some("tex/latex/alpha/alpha.sty".to_string()),
                scope: TraceScope::Package,
                kind: Some(ResourceKind::Tex),
                optional: false,
            },
            ObservedInput {
                requested: "beta.sty".to_string(),
                resolved: Some("texmf-dist/tex/latex/beta/beta.sty".to_string()),
                scope: TraceScope::Package,
                kind: Some(ResourceKind::Tex),
                optional: false,
            },
            ObservedInput {
                requested: "pdflatex.fmt".to_string(),
                resolved: None,
                scope: TraceScope::Engine,
                kind: Some(ResourceKind::Format),
                optional: false,
            },
        ],
    };

    let report = converge(&mut lock, &trace, &index, root).unwrap();
    assert_eq!(report.status, ConvergenceStatus::Changed);
    assert_eq!(report.previous_environment_fingerprint, previous);
    assert_ne!(report.environment_fingerprint, previous);
    assert_eq!(report.added_providers, vec!["beta", "gamma"]);
    assert!(report.unresolved.is_empty());
    assert_eq!(report.matched.len(), 2);
    assert_eq!(report.ignored.len(), 1);

    let beta = lock
        .closure
        .iter()
        .find(|entry| entry.provider == "beta")
        .unwrap();
    assert!(beta.direct);
    assert_eq!(beta.runtime_requests, vec!["beta.sty"]);
    assert!(beta.integrity.is_some());
    let gamma = lock
        .closure
        .iter()
        .find(|entry| entry.provider == "gamma")
        .unwrap();
    assert_eq!(gamma.requested_by, vec!["beta"]);
    assert!(
        lock.closure
            .iter()
            .all(|entry| entry.provider != "engine-core")
    );

    let stale = converge(&mut lock, &trace, &index, root).unwrap_err();
    assert!(
        stale
            .to_string()
            .contains("trace was produced by environment")
    );

    trace.environment_fingerprint = Some(report.environment_fingerprint.clone());
    let stable_report = converge(&mut lock, &trace, &index, root).unwrap();
    assert_eq!(stable_report.status, ConvergenceStatus::Stable);
    assert!(
        stable_report.added_providers.is_empty(),
        "{:?}",
        stable_report.added_providers
    );
    assert_eq!(
        stable_report.environment_fingerprint,
        report.environment_fingerprint
    );
}

#[test]
fn trace_convergence_finds_fonts_by_folded_filename_and_by_family() {
    for (requested, kind, provider, runtime_request) in [
        (
            "TeXGyreHeros-Regular.otf",
            ResourceKind::OpenTypeFont,
            "tex-gyre",
            "texgyreheros-regular.otf",
        ),
        (
            "Lato-Regular",
            ResourceKind::FontFamily,
            "lato",
            "Lato-Regular.ttf",
        ),
    ] {
        let (temporary, index, mut lock) = convergence_fixture();
        let root = temporary.path();
        let mut trace = InputTrace {
            schema: TRACE_SCHEMA.to_string(),
            producer: Some("fontspec".to_string()),
            environment_fingerprint: Some(
                ResolvedEnvironment::from_lock(&lock).unwrap().fingerprint,
            ),
            inputs: vec![ObservedInput {
                requested: requested.to_string(),
                resolved: None,
                scope: TraceScope::Package,
                kind: Some(kind),
                optional: false,
            }],
        };

        let report = converge(&mut lock, &trace, &index, root).unwrap();
        assert_eq!(report.status, ConvergenceStatus::Changed, "{requested}");
        assert_eq!(report.added_providers, [provider]);
        let added = lock
            .closure
            .iter()
            .find(|entry| entry.provider == provider)
            .unwrap();
        assert_eq!(added.runtime_requests, [runtime_request]);

        trace.environment_fingerprint = Some(report.environment_fingerprint);
        let stable = converge(&mut lock, &trace, &index, root).unwrap();
        assert_eq!(stable.status, ConvergenceStatus::Stable, "{requested}");
        assert_eq!(stable.matched[0].requested, requested);
        assert_eq!(stable.matched[0].owner, provider);
    }
}

#[test]
fn unresolved_trace_convergence_does_not_partially_change_the_lock() {
    let (temporary, index, mut lock) = convergence_fixture();
    let root = temporary.path();
    let before = serde_json::to_vec(&lock).unwrap();
    let trace = InputTrace {
        schema: TRACE_SCHEMA.to_string(),
        producer: None,
        environment_fingerprint: None,
        inputs: vec![
            ObservedInput {
                requested: "beta.sty".to_string(),
                resolved: None,
                scope: TraceScope::Package,
                kind: Some(ResourceKind::Tex),
                optional: false,
            },
            ObservedInput {
                requested: "unknown.sty".to_string(),
                resolved: None,
                scope: TraceScope::Package,
                kind: Some(ResourceKind::Tex),
                optional: false,
            },
        ],
    };

    let report = converge(&mut lock, &trace, &index, root).unwrap();
    assert_eq!(report.status, ConvergenceStatus::Unresolved);
    assert!(
        report.added_providers.is_empty(),
        "{:?}",
        report.added_providers
    );
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(
        report.unresolved[0].reason,
        ConvergenceUnresolvedReason::NoProvider
    );
    assert_eq!(serde_json::to_vec(&lock).unwrap(), before);
}

#[test]
fn optional_inputs_never_keep_the_others_from_converging() {
    let (temporary, index, mut lock) = convergence_fixture();
    let root = temporary.path();
    let optional = |requested: &str| ObservedInput {
        requested: requested.to_string(),
        resolved: None,
        scope: TraceScope::Package,
        kind: None,
        optional: true,
    };
    let mut trace = InputTrace {
        schema: TRACE_SCHEMA.to_string(),
        producer: None,
        environment_fingerprint: None,
        inputs: vec![optional("unknown.cfg")],
    };
    let before = serde_json::to_vec(&lock).unwrap();
    let report = converge(&mut lock, &trace, &index, root).unwrap();
    assert_eq!(report.status, ConvergenceStatus::Stable);
    assert_eq!(report.unresolved[0].input.requested, "unknown.cfg");
    assert_eq!(serde_json::to_vec(&lock).unwrap(), before);

    trace.inputs.push(optional("beta.sty"));
    let report = converge(&mut lock, &trace, &index, root).unwrap();
    assert_eq!(report.status, ConvergenceStatus::Changed);
    assert_eq!(report.added_providers, ["beta", "gamma"]);
    assert_eq!(report.unresolved.len(), 1);
}

#[test]
fn trace_convergence_rejects_different_registry_metadata() {
    let (temporary, _index, mut lock) = convergence_fixture();
    let root = temporary.path();
    let changed_metadata = concat!(
        "name alpha\n",
        "category Package\n",
        "revision 999\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/alpha/alpha.sty\n",
        "\n",
        "name beta\n",
        "category Package\n",
        "revision 999\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/beta/beta.sty\n",
    );
    let changed = TlpdbIndex::parse(changed_metadata, &root.join("tlpkg/texlive.tlpdb"));
    let before = serde_json::to_vec(&lock).unwrap();
    let trace = InputTrace {
        schema: TRACE_SCHEMA.to_string(),
        producer: None,
        environment_fingerprint: None,
        inputs: vec![ObservedInput {
            requested: "beta.sty".to_string(),
            resolved: None,
            scope: TraceScope::Package,
            kind: Some(ResourceKind::Tex),
            optional: false,
        }],
    };

    let error = converge(&mut lock, &trace, &changed, root).unwrap_err();
    assert!(error.to_string().contains("does not match"));
    assert_eq!(serde_json::to_vec(&lock).unwrap(), before);
}
