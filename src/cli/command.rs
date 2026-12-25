use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::cli::args::{Cli, Command, RegistryAction, RemoteSelector};
use crate::cli::config::Config;
use crate::cli::index::{IndexSource, RegistrySelection, TexliveSource, merge_requests};
use crate::cli::protocol::Capabilities;
use crate::registry::{PublicKey, SigningKey};
use crate::{
    BibliographyKind, ConsumerRequirements, ConvergenceStatus, LockFile, PackageRequest, PqtyError,
    RegistryLocation, RegistryRequest, ResolvedEnvironment, TlpdbIndex, byte_source,
    converge_trace, fail_on_unresolved_packages, hydrate_lock, install_locked_with_policy,
    load_convergence_index, load_tlpdb_index, normalized_consumer_requirements, print_explanation,
    print_tree, print_why, progress, read_lock, read_trace, require_runtime, resolve,
    scan_cli_project, stable_convergence_report, tlnet_base_from_tlpdb_url, tree_matches_lock,
    validate_lock, validate_materialized_lock, validate_tlpdb_digest, write_lock,
};

pub(super) fn run(cli: Cli) -> Result<(), PqtyError> {
    progress::configure(cli.progress);
    let context = ExecutionContext {
        config: if cli.no_config {
            Config::default()
        } else {
            Config::load()?
        },
        project_root: cli.project_root,
        input_roots: cli.input_roots,
        offline: cli.offline,
        allow_insecure: cli.allow_insecure_registry,
        registry: cli.registry,
        registry_key: cli.registry_key,
        snapshot: cli.snapshot,
        packages: cli.packages,
        no_config: cli.no_config,
    };
    match cli.command {
        command @ (Command::Add { .. }
        | Command::Remove { .. }
        | Command::Update
        | Command::Search { .. }
        | Command::Suggest { .. }
        | Command::Info { .. }) => run_project(&context, &command),
        command @ Command::Registry { .. } => run_registry(&context, command),
        Command::Bundle {
            lock,
            store,
            output,
        } => crate::export_bundle(
            &crate::read_lock(&lock)?,
            &context.config.store_dir(store),
            &output,
        ),
        Command::Import {
            bundle,
            store,
            lock,
        } => {
            let imported = crate::import_bundle(&bundle, &context.config.store_dir(store))?;
            crate::write_lock(&lock, &imported)
        }
        Command::Capabilities { schema } => run_capabilities(&schema),
        command @ Command::Package { .. } => run_package(&context, command),
        command @ Command::Mirror { .. } => run_mirror(&context, command),
        command @ Command::PackageFile { .. } => run_package_file(&context, command),
        Command::Files {
            lock,
            store,
            output,
        } => publish_json(
            &crate::export_file_manifest(&read_lock(&lock)?, &context.config.store_dir(store))?,
            output.as_deref(),
        ),
        Command::File {
            lock,
            store,
            path,
            output,
        } => {
            crate::export_file(
                &read_lock(&lock)?,
                &context.config.store_dir(store),
                &path,
                &output,
            )?;
            Ok(())
        }
        Command::FontMaps {
            lock,
            tlpdb,
            tlpdb_url,
            output,
        } => {
            let lock = read_lock(&lock)?;
            let (index, _) = load_convergence_index(
                &lock,
                tlpdb,
                tlpdb_url,
                context.offline,
                context.allow_insecure,
            )?;
            publish_json(&index.font_map_manifest(&lock)?, output.as_deref())
        }
        command @ Command::Languages { .. } => run_languages(&context, command),
        command @ Command::Scan { .. } => run_scan(&context, command),
        command @ Command::Explain { .. } => run_explain(&context, command),
        command @ Command::Tree { .. } => run_tree(&context, command),
        command @ Command::Why { .. } => run_why(&context, command),
        command @ Command::Resolve { .. } => run_resolve(&context, command),
        command @ Command::Install { .. } => run_install(&context, command),
        command @ Command::Lock { .. } => run_lock(&context, command),
        command @ Command::Env { .. } => run_env(command),
        command @ Command::CheckTrace { .. } => run_check_trace(command),
        command @ Command::Converge { .. } => run_converge(&context, command),
        command @ Command::Require { .. } => run_require(&context, command),
    }
}

struct ExecutionContext {
    config: Config,
    project_root: Option<PathBuf>,
    input_roots: Vec<PathBuf>,
    offline: bool,
    allow_insecure: bool,
    registry: Option<String>,
    registry_key: Option<String>,
    snapshot: Option<RemoteSelector>,
    packages: Vec<String>,
    no_config: bool,
}

impl ExecutionContext {
    /// The package index for a resolving command.
    ///
    /// A TeX Live database that the caller or pqty.toml names supplies the
    /// distribution, and selected registry packages come on top. Without one,
    /// a registry supplies everything as soon as something asks for it.
    fn index_source(
        &self,
        tlpdb: Option<PathBuf>,
        tlpdb_url: Option<String>,
        remote: Option<RemoteSelector>,
    ) -> Result<IndexSource, PqtyError> {
        let explicit = tlpdb.is_some() || tlpdb_url.is_some() || remote.is_some();
        if explicit || self.config.names_texlive() {
            let texlive = TexliveSource {
                request: self.config.registry_request(
                    tlpdb_url,
                    remote,
                    self.offline,
                    self.allow_insecure,
                )?,
                tlpdb,
            };
            if self.packages.is_empty() && self.config.packages()?.is_empty() {
                return Ok(IndexSource::Texlive(texlive));
            }
            return Ok(IndexSource::Layered(texlive, self.registry_selection()?));
        }
        let selection = self.registry_selection()?;
        let registry_named = self.registry.is_some()
            || self.config.index().is_some()
            || selection.snapshot.is_some()
            || !selection.packages.is_empty();
        if !registry_named && crate::locate_tlpdb().is_some() {
            return Ok(IndexSource::Texlive(TexliveSource {
                tlpdb: None,
                request: None,
            }));
        }
        Ok(IndexSource::Registry(selection))
    }

    /// The pqty registry in use: `--registry`, pqty.toml, or the built-in one.
    fn registry_selection(&self) -> Result<RegistrySelection, PqtyError> {
        let index = self.registry.as_deref().or(self.config.index());
        // The configured snapshot and key belong to the configured registry.
        let same = self.registry.is_none() || self.registry.as_deref() == self.config.index();
        let configured = self.config.snapshot().filter(|_| same);
        let key = self
            .registry_key
            .as_deref()
            .or(self.config.key().filter(|_| same));
        let packages = self
            .config
            .packages()?
            .into_iter()
            .map(Ok)
            .chain(
                self.packages
                    .iter()
                    .map(|package| PackageRequest::parse(package)),
            )
            .collect::<Result<Vec<_>, _>>()?;
        Ok(RegistrySelection {
            location: match index {
                Some(index) => RegistryLocation::parse(index, self.allow_insecure)?,
                None => RegistryLocation::default_registry(self.allow_insecure)?,
            },
            keys: key.map(PublicKey::parse).transpose()?.into_iter().collect(),
            snapshot: self
                .snapshot
                .as_ref()
                .or(configured)
                .and_then(RemoteSelector::snapshot),
            packages: merge_requests(packages),
            offline: self.offline,
            allow_insecure: self.allow_insecure,
        })
    }

    fn scan(&self, root: PathBuf) -> Result<LockFile, PqtyError> {
        scan_cli_project(root, self.project_root.as_deref(), &self.input_roots)
    }
}

fn run_project(context: &ExecutionContext, command: &Command) -> Result<(), PqtyError> {
    use crate::cli::project;
    if context.no_config
        && matches!(
            command,
            Command::Add { .. } | Command::Remove { .. } | Command::Update
        )
    {
        return Err(PqtyError::Usage(
            "this command edits pqty.toml and cannot run with --no-config".into(),
        ));
    }
    match command {
        Command::Add { names } => project::add(
            &context.registry_selection()?,
            context.registry.as_deref(),
            context.registry_key.as_deref(),
            context.snapshot.is_some() || context.registry.is_some(),
            names,
        ),
        Command::Remove { names } => project::remove(names),
        Command::Update => {
            let mut selection = context.registry_selection()?;
            // Without an explicit date this moves to the newest snapshot, not
            // to the one pqty.toml already names.
            selection.snapshot = context.snapshot.as_ref().and_then(RemoteSelector::snapshot);
            project::update(
                &selection,
                context
                    .config
                    .snapshot()
                    .and_then(RemoteSelector::snapshot)
                    .as_deref(),
            )
        }
        Command::Search { query } => project::search(&context.registry_selection()?, query),
        Command::Suggest { files } => {
            let snapshot = context.registry_selection()?.client()?.open_community()?;
            let files = files
                .iter()
                .map(|file| (file.as_str(), snapshot.suppliers(file)))
                .collect::<std::collections::BTreeMap<_, _>>();
            publish_json(
                &serde_json::json!({"schema": "pqty.suggestions/v1", "files": files}),
                None,
            )
        }
        Command::Info { name } => project::info(&context.registry_selection()?, name),
        _ => unreachable!("project handler received another command"),
    }
}

/// Environment variable with the secret half of a registry key.
const SIGNING_KEY: &str = "PQTY_REGISTRY_SIGNING_KEY";

/// Create a file that only its owner can read. Never replaces one.
fn write_private(path: &Path, text: &str) -> Result<(), PqtyError> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut file| writeln!(file, "{text}"))
        .map_err(|source| PqtyError::Io {
            path: path.to_path_buf(),
            source,
        })
}

fn run_registry_action(
    context: &ExecutionContext,
    action: RegistryAction,
) -> Result<(), PqtyError> {
    match action {
        RegistryAction::Build { source, output } => {
            let snapshot = context
                .snapshot
                .as_ref()
                .and_then(RemoteSelector::snapshot)
                .ok_or_else(|| {
                    PqtyError::Usage("name the snapshot to publish: --snapshot YYYY-MM-DD".into())
                })?;
            let report =
                crate::publish::build_from_archive(&source, &output, &snapshot, context.offline)?;
            for warning in &report.warnings {
                eprintln!("pqty: {warning}");
            }
            if report.unchanged {
                println!("nothing changed since snapshot {}", report.snapshot);
                return Ok(());
            }
            println!(
                "published {snapshot} with {} packages ({} community), {} new releases, {} new mirrored files",
                report.packages, report.community, report.new_releases, report.mirrored
            );
            println!("{}", report.digest);
        }
        RegistryAction::Check { path } => {
            let report = crate::publish::check(&path)?;
            println!(
                "registry is consistent: {} packages ({} community), {}",
                report.packages, report.community, report.digest
            );
        }
        RegistryAction::Sign { path } => {
            let stored = std::env::var(SIGNING_KEY)
                .map_err(|_| PqtyError::Usage(format!("{SIGNING_KEY} holds no signing key")))?;
            let key = SigningKey::parse(&stored)?;
            crate::publish::sign(&path, &key, crate::registry::unix_time())?;
            println!("signed with {}", key.public());
        }
        RegistryAction::Key { output } => {
            let (key, stored) = SigningKey::generate()?;
            write_private(&output, &stored)?;
            println!("{}", key.public());
        }
    }
    Ok(())
}

fn run_registry(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Registry {
        action,
        tlpdb,
        remote,
        tlpdb_sha256,
        runtime_files,
    } = command
    else {
        unreachable!("registry handler received another command")
    };
    if let Some(action) = action {
        return run_registry_action(context, action);
    }
    let registry =
        context
            .config
            .registry_request(None, remote, context.offline, context.allow_insecure)?;
    let index = if !runtime_files && registry.is_none() {
        crate::TlpdbIndex::load_installed(
            tlpdb
                .as_deref()
                .ok_or_else(|| PqtyError::Usage("provide --tlpdb or --remote".into()))?,
        )?
    } else {
        load_tlpdb_index(tlpdb, registry.as_ref())?
    };
    if let Some(expected) = tlpdb_sha256 {
        validate_tlpdb_digest(&index, &expected)?;
    }
    let mut artifact =
        serde_json::json!({"schema":"pqty.registry/v1", "metadata_digest":index.metadata_digest()});
    if runtime_files {
        artifact["file_owners"] = serde_json::to_value(index.runtime_file_owners())?;
    }
    publish_json(&artifact, None)
}

fn run_package(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Package {
        provider,
        file,
        tlpdb,
        tlpdb_url,
        remote,
        tlpdb_sha256,
        store,
        output,
    } = command
    else {
        unreachable!("package handler received another command")
    };
    let index_source = context.index_source(tlpdb, tlpdb_url, remote)?;
    let index = index_source.load()?;
    if let Some(expected) = tlpdb_sha256 {
        validate_tlpdb_digest(&index, &expected)?;
    }
    let provider = match (provider, file) {
        (Some(provider), None) => provider,
        (None, Some(file)) => crate::provider_for_file(&index, &file)?,
        _ => {
            return Err(PqtyError::Usage(
                "provide one of --provider or --file".into(),
            ));
        }
    };
    let source = byte_source(index_source.request(), &index)?;
    let package =
        crate::prepare_package(&index, &provider, &source, &context.config.store_dir(store))?;
    publish_json(&package, output.as_deref())
}

fn run_mirror(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Mirror {
        tlpdb,
        tlpdb_url,
        remote,
        tlpdb_sha256,
        store,
        output,
    } = command
    else {
        unreachable!("mirror handler received another command")
    };
    let registry = context.config.registry_request(
        tlpdb_url,
        remote,
        context.offline,
        context.allow_insecure,
    )?;
    let index = load_tlpdb_index(tlpdb, registry.as_ref())?;
    if let Some(expected) = tlpdb_sha256 {
        validate_tlpdb_digest(&index, &expected)?;
    }
    crate::mirror_packages(
        &index,
        &byte_source(registry.as_ref(), &index)?,
        &context.config.store_dir(store),
        &output,
    )
}

fn run_package_file(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::PackageFile {
        manifest,
        store,
        path,
        output,
    } = command
    else {
        unreachable!("package handler received another command")
    };

    let bytes = crate::store::read_bounded(
        std::fs::File::open(&manifest).map_err(|source| PqtyError::Io {
            path: manifest.clone(),
            source,
        })?,
        crate::MAX_TLPDB_EXPANDED_BYTES,
        "package manifest",
    )?;
    let package: crate::PackageManifest = serde_json::from_slice(&bytes)?;
    crate::export_package_file(&package, &context.config.store_dir(store), &path, &output)?;
    Ok(())
}

fn run_capabilities(_schema: &str) -> Result<(), PqtyError> {
    println!(
        "{}",
        serde_json::to_string_pretty(&Capabilities::current())?
    );
    Ok(())
}

fn publish_json(value: &impl serde::Serialize, output: Option<&Path>) -> Result<(), PqtyError> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    if let Some(output) = output {
        crate::atomic_write(output, &bytes)
    } else {
        use std::io::Write as _;
        std::io::stdout()
            .lock()
            .write_all(&bytes)
            .map_err(|source| PqtyError::Io {
                path: "<stdout>".into(),
                source,
            })
    }
}

fn run_languages(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Languages {
        lock,
        languages,
        tlpdb,
        tlpdb_url,
        output,
    } = command
    else {
        unreachable!("languages handler received another command")
    };
    let index = if let Some(lock) = lock {
        load_convergence_index(
            &read_lock(&lock)?,
            tlpdb,
            tlpdb_url,
            context.offline,
            context.allow_insecure,
        )?
        .0
    } else {
        context.index_source(tlpdb, tlpdb_url, None)?.load()?
    };
    publish_json(&index.resolve_languages(&languages)?, output.as_deref())
}

fn run_scan(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Scan { root } = command else {
        unreachable!("scan handler received another command");
    };
    let lock = context.scan(root)?;
    validate_lock(&lock)?;
    println!("{}", serde_json::to_string_pretty(&lock)?);
    Ok(())
}

fn run_explain(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Explain { root } = command else {
        unreachable!("explain handler received another command");
    };
    print_explanation(&context.scan(root)?);
    Ok(())
}

fn run_tree(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Tree {
        root,
        tlpdb,
        tlpdb_url,
        remote,
    } = command
    else {
        unreachable!("tree handler received another command");
    };
    let mut lock = context.scan(root)?;
    let index = context.index_source(tlpdb, tlpdb_url, remote)?.load()?;
    resolve(&mut lock, &index);
    print_tree(&lock);
    Ok(())
}

fn run_why(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Why {
        root,
        provider,
        tlpdb,
        tlpdb_url,
        remote,
    } = command
    else {
        unreachable!("why handler received another command");
    };
    let mut lock = context.scan(root)?;
    let index = context.index_source(tlpdb, tlpdb_url, remote)?.load()?;
    resolve(&mut lock, &index);
    print_why(&lock, &provider);
    Ok(())
}

fn run_resolve(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Resolve {
        root,
        tlpdb,
        tlpdb_url,
        remote,
        output,
    } = command
    else {
        unreachable!("resolve handler received another command");
    };
    let mut lock = context.scan(root)?;
    let index_source = context.index_source(tlpdb, tlpdb_url, remote)?;
    let index = index_source.load()?;
    resolve(&mut lock, &index);
    suggest_packages(&lock, &context.suggestions(&lock, &index_source, &index));
    validate_lock(&lock)?;
    match output {
        Some(path) => {
            write_lock(&path, &lock)?;
            println!("wrote {}", path.display());
        }
        None => println!("{}", serde_json::to_string_pretty(&lock)?),
    }
    Ok(())
}

fn run_install(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Install {
        lock,
        store,
        out,
        link,
        reuse_matching_tree,
    } = command
    else {
        unreachable!("install handler received another command");
    };
    let lock = read_lock(&lock)?;
    if reuse_matching_tree && tree_matches_lock(&lock, &out) {
        println!("environment already installed: {}", out.display());
        return Ok(());
    }
    let report = install_locked_with_policy(
        &lock,
        &context.config.store_dir(store),
        &out,
        link,
        context.offline,
        context.allow_insecure,
    )?;
    report.print_action("installed and verified");
    Ok(())
}

fn run_lock(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Lock {
        root,
        tlpdb,
        tlpdb_url,
        remote,
        mut required_files,
        mut required_providers,
        required_languages,
        tlpdb_sha256,
        store,
        output,
    } = command
    else {
        unreachable!("lock handler received another command");
    };
    let scanned = context.scan(root)?;
    let index_source = context.index_source(tlpdb.clone(), tlpdb_url, remote)?;
    let consumer_requirements =
        normalized_consumer_requirements(&required_files, &required_providers)?;
    if required_languages.is_empty() {
        let refreshed = match &index_source {
            IndexSource::Texlive(texlive) => refresh_existing_lock(
                &scanned,
                &output,
                texlive.tlpdb.as_deref(),
                texlive.request.as_ref(),
                tlpdb_sha256.as_deref(),
                &consumer_requirements,
            ),
            IndexSource::Registry(selection) => {
                reuse_lock(&scanned, &output, &consumer_requirements, |lock| {
                    lock.registries.len() == 1
                        && selection.matches(lock)
                        && has_metadata_digest(&lock.registries[0], tlpdb_sha256.as_deref())
                })
            }
            IndexSource::Layered(TexliveSource { tlpdb: Some(_), .. }, _) => None,
            IndexSource::Layered(texlive, selection) => {
                reuse_lock(&scanned, &output, &consumer_requirements, |lock| {
                    selection.matches(lock)
                        && registry_selection_matches(
                            lock,
                            texlive.request.as_ref(),
                            tlpdb_sha256.as_deref(),
                        )
                })
            }
        };
        if let Some(lock) = refreshed {
            return publish_refreshed_lock(&lock, &output);
        }
    }
    let index = index_source.load()?;
    if let Some(expected) = tlpdb_sha256.as_deref() {
        validate_tlpdb_digest(&index, expected)?;
    }
    let languages = index.resolve_languages(&required_languages)?;
    required_files.extend(languages.runtime_files());
    required_providers.extend(
        languages
            .languages
            .into_iter()
            .map(|language| language.provider),
    );
    let consumer_requirements =
        normalized_consumer_requirements(&required_files, &required_providers)?;
    let source = byte_source(index_source.request(), &index)?;
    let store = context.config.store_dir(store);
    if let Some(refreshed) = refresh_local_lock(
        &scanned,
        &output,
        &index,
        &source,
        &store,
        &consumer_requirements,
    ) {
        return publish_refreshed_lock(&refreshed, &output);
    }
    let mut lock = scanned;
    resolve(&mut lock, &index);
    require_runtime(&mut lock, &index, &required_files, &required_providers)?;
    fail_on_unresolved_packages(&lock)?;
    warn_on_unprovided_packages(&lock, &context.suggestions(&lock, &index_source, &index));
    hydrate_lock(&mut lock, &index, &source, &store)?;
    ResolvedEnvironment::from_lock(&lock)?;
    write_lock(&output, &lock)?;
    println!("wrote {}", output.display());
    Ok(())
}

fn publish_refreshed_lock(lock: &LockFile, output: &Path) -> Result<(), PqtyError> {
    if serde_json::to_vec(&lock)? == serde_json::to_vec(&read_lock(output)?)? {
        println!("current {}", output.display());
    } else {
        write_lock(output, lock)?;
        println!("refreshed {}", output.display());
    }
    Ok(())
}

fn run_env(command: Command) -> Result<(), PqtyError> {
    let Command::Env { lock, output } = command else {
        unreachable!("env handler received another command");
    };
    let environment = ResolvedEnvironment::from_lock(&read_lock(&lock)?)?;
    let mut bytes = serde_json::to_vec_pretty(&environment)?;
    bytes.push(b'\n');
    if let Some(output) = output {
        crate::atomic_write(&output, &bytes)?;
    } else {
        use std::io::Write as _;
        std::io::stdout()
            .lock()
            .write_all(&bytes)
            .map_err(|source| PqtyError::Io {
                path: PathBuf::from("<stdout>"),
                source,
            })?;
    }
    Ok(())
}

fn run_check_trace(command: Command) -> Result<(), PqtyError> {
    let Command::CheckTrace { lock, trace } = command else {
        unreachable!("check-trace handler received another command");
    };
    let environment = ResolvedEnvironment::from_lock(&read_lock(&lock)?)?;
    let report = environment.reconcile_trace(&read_trace(&trace)?)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if report.missing.is_empty() {
        Ok(())
    } else {
        Err(PqtyError::Usage(format!(
            "runtime trace contains {} unlocked package input(s)",
            report.missing.len()
        )))
    }
}

fn run_converge(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Converge {
        lock,
        trace,
        tlpdb,
        tlpdb_url,
        store,
        output,
    } = command
    else {
        unreachable!("converge handler received another command");
    };
    let mut locked = read_lock(&lock)?;
    let trace = read_trace(&trace)?;
    if let Some(report) = stable_convergence_report(&locked, &trace)? {
        println!("{}", serde_json::to_string_pretty(&report)?);
        if let Some(output) = output {
            write_lock(&output, &locked)?;
        }
        return Ok(());
    }
    let (index, registry) = load_convergence_index(
        &locked,
        tlpdb,
        tlpdb_url,
        context.offline,
        context.allow_insecure,
    )?;
    let source = byte_source(registry.as_ref(), &index)?;
    let report = converge_trace(
        &mut locked,
        &trace,
        &index,
        &source,
        &context.config.store_dir(store),
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    match report.status {
        ConvergenceStatus::Stable => {
            if let Some(output) = output {
                write_lock(&output, &locked)?;
            }
            Ok(())
        }
        ConvergenceStatus::Changed => {
            write_lock(&output.unwrap_or(lock), &locked)?;
            Ok(())
        }
        ConvergenceStatus::Unresolved => Err(PqtyError::Usage(format!(
            "runtime trace contains {} package input(s) that cannot converge",
            report.unresolved.len()
        ))),
    }
}

fn run_require(context: &ExecutionContext, command: Command) -> Result<(), PqtyError> {
    let Command::Require {
        lock,
        mut files,
        mut providers,
        languages,
        tlpdb,
        tlpdb_url,
        store,
        output,
    } = command
    else {
        unreachable!("require handler received another command");
    };
    if files.is_empty() && providers.is_empty() && languages.is_empty() {
        return Err(PqtyError::Usage(
            "`require` needs at least one --file, --provider, or --language".to_string(),
        ));
    }
    let mut locked = read_lock(&lock)?;
    let (index, registry) = load_convergence_index(
        &locked,
        tlpdb,
        tlpdb_url,
        context.offline,
        context.allow_insecure,
    )?;
    let source = byte_source(registry.as_ref(), &index)?;
    let languages = index.resolve_languages(&languages)?;
    files.extend(languages.runtime_files());
    providers.extend(
        languages
            .languages
            .into_iter()
            .map(|language| language.provider),
    );
    require_runtime(&mut locked, &index, &files, &providers)?;
    hydrate_lock(
        &mut locked,
        &index,
        &source,
        &context.config.store_dir(store),
    )?;
    ResolvedEnvironment::from_lock(&locked)?;
    let output = output.unwrap_or(lock);
    write_lock(&output, &locked)?;
    println!("wrote {}", output.display());
    Ok(())
}

/// Reuse a hydrated closure when scanning found the same registry
/// requirements. Source digests and project-file records are refreshed, but no
/// registry metadata, package container, or store object is touched.
pub(super) fn refresh_existing_lock(
    scanned: &LockFile,
    output: &Path,
    tlpdb: Option<&Path>,
    registry_request: Option<&RegistryRequest>,
    expected_tlpdb_digest: Option<&str>,
    consumer_requirements: &ConsumerRequirements,
) -> Option<LockFile> {
    if tlpdb.is_some() {
        return None;
    }
    reuse_lock(scanned, output, consumer_requirements, |lock| {
        registry_selection_matches(lock, registry_request, expected_tlpdb_digest)
    })
}

fn reuse_lock(
    scanned: &LockFile,
    output: &Path,
    consumer_requirements: &ConsumerRequirements,
    selection_matches: impl FnOnce(&LockFile) -> bool,
) -> Option<LockFile> {
    if !output.is_file() || crate::has_registry_inputs(scanned) {
        return None;
    }
    let Ok(existing) = read_lock(output) else {
        return None;
    };
    if validate_materialized_lock(&existing).is_err()
        || resolution_requirements(scanned) != resolution_requirements(&existing)
        || !selection_matches(&existing)
        || existing.consumer_requirements != *consumer_requirements
    {
        return None;
    }

    Some(refresh_project_records(existing, scanned))
}

fn refresh_local_lock(
    scanned: &LockFile,
    output: &Path,
    index: &TlpdbIndex,
    source: &crate::PackageByteSource,
    store: &Path,
    requirements: &ConsumerRequirements,
) -> Option<LockFile> {
    use crate::PackageRegistry as _;
    if crate::has_registry_inputs(scanned) {
        return None;
    }
    let existing = read_lock(output).ok()?;
    if validate_materialized_lock(&existing).is_err()
        || existing.selections != index.selections()
        || existing.registries != index.registries()
        || resolution_requirements(scanned) != resolution_requirements(&existing)
        || existing.consumer_requirements != *requirements
        || existing.closure.iter().any(|entry| {
            crate::resolved_from(index, &entry.provider).dependencies != entry.dependencies
        })
        || !crate::store::local_source_matches_lock(&existing, source, store)
    {
        return None;
    }
    Some(refresh_project_records(existing, scanned))
}

fn refresh_project_records(existing: LockFile, scanned: &LockFile) -> LockFile {
    let mut refreshed = existing;
    refreshed.generated_with.clone_from(&scanned.generated_with);
    refreshed.root.clone_from(&scanned.root);
    refreshed.sources.clone_from(&scanned.sources);
    refreshed.document_class.clone_from(&scanned.document_class);
    refreshed.loaded_classes.clone_from(&scanned.loaded_classes);
    refreshed.packages.clone_from(&scanned.packages);
    refreshed.inputs.clone_from(&scanned.inputs);
    refreshed.bibliographies.clone_from(&scanned.bibliographies);
    refreshed.graphics.clone_from(&scanned.graphics);
    // Package requests no provider ships are recorded by resolution, not by
    // the scan; the requests are unchanged (`resolution_requirements`), so
    // keep those records, at the location the current sources request them.
    let unprovided = refreshed
        .unresolved
        .iter()
        .filter(|record| record.kind == "package" || record.kind == "font")
        .filter_map(|record| {
            Some(crate::UnresolvedRecord {
                source: request_location(scanned, record)?.clone(),
                ..record.clone()
            })
        })
        .collect::<Vec<_>>();
    refreshed.unresolved.clone_from(&scanned.unresolved);
    refreshed.unresolved.extend(unprovided);
    refreshed
}

/// Where the scanned sources request a font, or a non-local class, package or
/// bibliography style.
fn request_location<'a>(
    scanned: &'a LockFile,
    record: &crate::UnresolvedRecord,
) -> Option<&'a crate::Location> {
    let name = record.name.as_str();
    if record.kind == "font" {
        return scanned
            .inputs
            .iter()
            .find(|input| input.kind == crate::InputKind::Font && input.name == name)
            .map(|input| &input.source);
    }
    scanned
        .document_class
        .iter()
        .chain(&scanned.loaded_classes)
        .filter(|class| class.resolved_path.is_none() && class.name == name)
        .map(|class| &class.source)
        .chain(
            scanned
                .packages
                .iter()
                .filter(|package| package.resolved_path.is_none() && package.name == name)
                .map(|package| &package.source),
        )
        .chain(
            scanned
                .bibliographies
                .iter()
                .filter(|record| record.resolved_path.is_none() && record.name == name)
                .map(|record| &record.source),
        )
        .next()
}

pub(super) fn registry_selection_matches(
    lock: &LockFile,
    registry_request: Option<&RegistryRequest>,
    expected_tlpdb_digest: Option<&str>,
) -> bool {
    let Some(request) = registry_request else {
        // A local TeX Live may have moved since this lock was produced. Reading
        // its metadata is the only sound way to decide, so keep the fast path
        // for explicitly pinned remote snapshots.
        return false;
    };
    let Some(base) = tlnet_base_from_tlpdb_url(&request.url) else {
        return false;
    };
    let Some(registry) = lock
        .registries
        .iter()
        .find(|registry| registry.id == "tlnet" && registry.kind == crate::RegistryKind::Tlnet)
    else {
        return false;
    };
    if registry.url.trim_end_matches('/') != base.trim_end_matches('/') {
        return false;
    }
    if request
        .snapshot
        .as_ref()
        .is_some_and(|snapshot| registry.snapshot.as_ref() != Some(snapshot))
    {
        return false;
    }
    has_metadata_digest(registry, expected_tlpdb_digest)
}

fn has_metadata_digest(registry: &crate::Registry, expected: Option<&str>) -> bool {
    expected.is_none_or(|expected| {
        let expected = expected.strip_prefix("sha256:").unwrap_or(expected);
        registry
            .metadata_digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            == Some(expected)
    })
}

/// Only these declarations affect package resolution. Locations, source
/// digests, graphics, and bibliography database paths remain
/// important lock data, but changing them cannot change the provider closure.
fn resolution_requirements(lock: &LockFile) -> BTreeSet<(String, String, bool)> {
    let mut requirements = BTreeSet::new();
    if let Some(class) = &lock.document_class {
        requirements.insert((
            "class".to_string(),
            class.name.clone(),
            class.resolved_path.is_some(),
        ));
    }
    requirements.extend(lock.loaded_classes.iter().map(|class| {
        (
            "class".to_string(),
            class.name.clone(),
            class.resolved_path.is_some(),
        )
    }));
    requirements.extend(lock.packages.iter().map(|package| {
        (
            "package".to_string(),
            package.name.clone(),
            package.resolved_path.is_some(),
        )
    }));
    requirements.extend(
        lock.inputs
            .iter()
            .filter_map(|input| {
                let kind = match input.kind {
                    crate::InputKind::Input => "input",
                    crate::InputKind::Library => "library",
                    crate::InputKind::Font => "font",
                    crate::InputKind::Include | crate::InputKind::IncludeOnly => return None,
                };
                Some((kind, input))
            })
            .map(|(kind, input)| {
                (
                    kind.to_string(),
                    input.name.clone(),
                    input.resolved_path.is_some(),
                )
            }),
    );
    requirements.extend(
        lock.bibliographies
            .iter()
            .filter(|record| matches!(record.kind, BibliographyKind::BibliographyStyle))
            .map(|record| {
                (
                    "bibliography-style".to_string(),
                    record.name.clone(),
                    record.resolved_path.is_some(),
                )
            }),
    );
    requirements
}

/// Name the scanned packages no provider ships: the lock leaves them out, and
/// TeX reports any of them the document really loads.
fn warn_on_unprovided_packages(lock: &LockFile, suggestions: &Suggestions) {
    let suggested = suggest_packages(lock, suggestions);
    let names = unprovided(lock)
        .map(|item| item.name.as_str())
        .filter(|name| !suggested.contains(*name))
        .collect::<BTreeSet<_>>();
    if !names.is_empty() {
        eprintln!(
            "pqty: no registry provider ships {}; left out of the lock (TeX reports any the document loads)",
            names.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    for font in lock.unresolved.iter().filter(|item| item.kind == "font") {
        eprintln!(
            "pqty: {}:{} uses {}",
            font.source.path,
            font.source.line,
            crate::store::missing_font(&font.name)
        );
    }
}

/// Scanned packages, classes, and styles that no provider ships.
fn unprovided(lock: &LockFile) -> impl Iterator<Item = &crate::UnresolvedRecord> {
    lock.unresolved
        .iter()
        .filter(|item| item.kind == "package" && item.candidates.is_empty())
}

/// Files that a package, class, or bibliography style request can mean.
fn request_files(name: &str) -> [String; 3] {
    ["sty", "cls", "bst"].map(|extension| format!("{name}.{extension}"))
}

/// Unselected registry packages by the missing file they ship.
type Suggestions = std::collections::BTreeMap<String, Vec<String>>;

impl ExecutionContext {
    /// Which registry packages ship what `lock` is missing. A TeX Live database
    /// knows none, so the registry is asked. That is a courtesy: when it cannot
    /// be reached, the missing packages are reported without it.
    fn suggestions(
        &self,
        lock: &LockFile,
        index_source: &IndexSource,
        index: &TlpdbIndex,
    ) -> Suggestions {
        let files = unprovided(lock)
            .flat_map(|item| request_files(&item.name))
            .collect::<BTreeSet<_>>();
        if files.is_empty() {
            return Suggestions::new();
        }
        let snapshot = matches!(index_source, IndexSource::Texlive(_))
            .then(|| {
                self.registry_selection()?
                    .client()?
                    .without_retries()
                    .open_community()
            })
            .and_then(Result::ok);
        files
            .into_iter()
            .filter_map(|file| {
                let requests = snapshot.as_ref().map_or_else(
                    || index.suggestions(&file).to_vec(),
                    |snapshot| snapshot.suppliers(&file),
                );
                (!requests.is_empty()).then_some((file, requests))
            })
            .collect()
    }
}

/// Say which registry packages would supply unresolved requests. Packages from
/// outside the TeX distribution are never added without being selected.
fn suggest_packages(lock: &LockFile, suggestions: &Suggestions) -> BTreeSet<String> {
    let mut suggested = BTreeSet::new();
    for item in unprovided(lock) {
        let Some((file, requests)) = request_files(&item.name)
            .iter()
            .find_map(|file| suggestions.get_key_value(file))
        else {
            continue;
        };
        if suggested.insert(item.name.clone()) {
            eprintln!(
                "pqty: {}:{} needs {file}, which is not in the TeX distribution; run `pqty add {}`",
                item.source.path,
                item.source.line,
                requests.join("` or `pqty add ")
            );
        }
    }
    suggested
}
