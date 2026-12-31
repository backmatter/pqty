use std::path::PathBuf;
use std::str::FromStr;

use clap::{Args, Parser, Subcommand};
use serde::Deserialize;

use crate::{LinkMode, progress};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Engine-independent dependency and environment manager for LaTeX"
)]
pub(super) struct Cli {
    /// Filesystem root used for project-relative source paths. When omitted,
    /// the root TeX file's parent remains the standalone CLI default.
    #[arg(long, global = true)]
    pub(super) project_root: Option<PathBuf>,
    /// Additional project-relative input roots searched recursively after the
    /// source file's directory and project root.
    #[arg(long = "input-root", global = true)]
    pub(super) input_roots: Vec<PathBuf>,
    /// Ignore pqty.toml and use only explicit CLI arguments and platform
    /// defaults. Build-system consumers should set this.
    #[arg(long, global = true)]
    pub(super) no_config: bool,
    /// Do not access the network. Cached dated Registry Snapshots and package
    /// containers may still be used; the rolling `latest` selector is rejected.
    #[arg(long, global = true)]
    pub(super) offline: bool,
    /// Permit an explicit `http://` registry URL. HTTPS downgrade redirects remain forbidden.
    /// HTTPS provides transport integrity, not publisher authentication.
    #[arg(long, global = true)]
    pub(super) allow_insecure_registry: bool,
    /// Take packages from this pqty registry instead of the built-in one: an
    /// HTTPS URL or a local directory. Together with a TeX Live database it
    /// only supplies the packages selected with `--package`.
    #[arg(long = "registry", global = true, value_name = "URL|DIR")]
    pub(super) registry: Option<String>,
    /// Public key that signs a registry other than the built-in one. Local
    /// directories need none.
    #[arg(long, global = true, value_name = "ed25519:HEX")]
    pub(super) registry_key: Option<String>,
    /// Registry snapshot to use. Defaults to pqty.toml, then the newest one.
    #[arg(long, global = true, value_name = "latest|YYYY-MM-DD")]
    pub(super) snapshot: Option<RemoteSelector>,
    /// Select a registry package from outside the TeX distribution, or an exact
    /// version. May be repeated; overrides the same package in pqty.toml.
    #[arg(long = "package", global = true, value_name = "NAME[@VERSION]")]
    pub(super) packages: Vec<String>,
    /// Progress output written to stderr. Consumers should negotiate and select
    /// `json`; ordinary invocations default to human-readable progress.
    #[arg(long, global = true, value_enum, default_value_t = progress::ProgressOutput::Human)]
    pub(super) progress: progress::ProgressOutput,
    #[command(subcommand)]
    pub(super) command: Command,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) enum RemoteSelector {
    Latest,
    Dated(String),
}

impl FromStr for RemoteSelector {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "latest" {
            return Ok(Self::Latest);
        }
        if valid_iso_date(value) {
            return Ok(Self::Dated(value.to_string()));
        }
        Err("expected `latest` or a calendar date in YYYY-MM-DD form".to_string())
    }
}

impl TryFrom<String> for RemoteSelector {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

fn valid_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    let shaped = bytes.iter().enumerate().all(|(index, byte)| match index {
        4 | 7 => *byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    if bytes.len() != 10 || !shaped {
        return false;
    }
    let Ok(year) = value[0..4].parse::<u16>() else {
        return false;
    };
    let Ok(month) = value[5..7].parse::<u8>() else {
        return false;
    };
    let Ok(day) = value[8..10].parse::<u8>() else {
        return false;
    };
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    day != 0 && day <= days
}

#[derive(Debug, Subcommand)]
pub(super) enum Command {
    /// Select registry packages for this project and record them in pqty.toml.
    Add {
        /// Package names, each with an optional exact version.
        #[arg(required = true, value_name = "NAME[@VERSION]")]
        names: Vec<String>,
    },
    /// Remove packages from this project's pqty.toml.
    Remove {
        #[arg(required = true, value_name = "NAME")]
        names: Vec<String>,
    },
    /// Move this project to the newest registry snapshot, or to `--snapshot`.
    /// Selected package versions stay as they are.
    Update,
    /// Search a registry by package name, filename, or description.
    Search { query: String },
    /// Name the registry packages that ship the given files, as JSON.
    Suggest {
        /// Filenames TeX did not find, such as `neurips_2025.sty`.
        #[arg(required = true, value_name = "FILE")]
        files: Vec<String>,
    },
    /// Show a registry package: license, source, files, versions, build results.
    Info {
        #[arg(value_name = "NAME[@VERSION]")]
        name: String,
    },
    /// Inspect the exact installed provider index without resolving a project,
    /// or maintain a pqty registry.
    Registry(RegistryArgs),
    /// Export verified locked package bytes for another machine or offline use.
    Bundle {
        #[arg(long)]
        lock: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Validate and import a portable package bundle into the immutable store.
    Import {
        #[arg(long)]
        bundle: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        lock: PathBuf,
    },
    /// Print the stable JSON and CLI protocols supported by this binary.
    Capabilities {
        /// Select the capabilities contract (v1).
        #[arg(long, default_value = "pqty.capabilities/v1", value_parser = ["pqty.capabilities/v1"])]
        schema: String,
    },
    /// Prepare one provider for lazy clients, without reading project sources.
    Package(PackageArgs),
    /// Pack all packages and fonts of a TeX Live date into one package set.
    Set(SetArgs),
    /// Atomically export one prepared package file for immutable hosting.
    PackageFile(PackageFileArgs),
    /// Export verified package file hashes and sizes, without installing a tree.
    Files {
        #[arg(long, default_value = "pqty.lock")]
        lock: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Atomically export one verified locked file without installing a tree.
    File {
        #[arg(long, default_value = "pqty.lock")]
        lock: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        /// Exact normalized TDS path, rather than a basename.
        #[arg(long)]
        path: String,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Export typed font-map declarations for an exact locked environment.
    FontMaps(FontMapsArgs),
    /// Resolve explicit language declarations and their exact runtime paths.
    Languages(LanguagesArgs),
    /// Print the dependency graph inferred from a root .tex file.
    Scan {
        /// Root TeX file to scan.
        root: PathBuf,
    },
    /// Explain what pqty inferred and what is still unresolved.
    Explain {
        /// Root TeX file to scan.
        root: PathBuf,
    },
    /// Print the resolved dependency closure as a tree.
    Tree(TreeArgs),
    /// Explain why a provider is in the closure (its dependency chains).
    Why(WhyArgs),
    /// Resolve scanned packages against a TeX Live package database (tlpdb).
    Resolve(ResolveArgs),
    /// Reproduce an existing lock's closure into a TEXMF tree, verifying each
    /// provider's integrity (fails on drift).
    Install(InstallArgs),
    /// Resolve and hash a complete package closure into a deterministic lockfile.
    Lock(LockArgs),
    /// Print the engine-neutral environment manifest represented by a lock.
    Env {
        /// Fully materialized lockfile.
        #[arg(long, default_value = "pqty.lock")]
        lock: PathBuf,
        /// Atomically write the environment to a file instead of stdout.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Reconcile a generic runtime input trace with a locked environment.
    CheckTrace {
        /// Fully materialized lockfile.
        #[arg(long, default_value = "pqty.lock")]
        lock: PathBuf,
        /// JSON trace in the `pqty.trace/v1` format.
        #[arg(long)]
        trace: PathBuf,
    },
    /// Add package providers discovered by a runtime trace to an exact lock.
    Converge(ConvergeArgs),
    /// Add generic runtime files/providers to an exact lock.
    Require(RequireArgs),
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(super) struct RegistryArgs {
    #[command(subcommand)]
    pub(super) action: Option<RegistryAction>,
    #[arg(long)]
    pub(super) tlpdb: Option<PathBuf>,
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) remote: Option<RemoteSelector>,
    #[arg(long)]
    pub(super) tlpdb_sha256: Option<String>,
    /// Include runtime filename ownership for a host's snapshot-bound lookup cache.
    #[arg(long)]
    pub(super) runtime_files: bool,
}

#[derive(Debug, Args)]
pub(super) struct PackageArgs {
    /// Registry provider name, mutually exclusive with --file.
    #[arg(long, required_unless_present = "file", conflicts_with = "file")]
    pub(super) provider: Option<String>,
    /// Exact TDS path or literal basename with unique registry ownership.
    #[arg(
        long,
        required_unless_present = "provider",
        conflicts_with = "provider"
    )]
    pub(super) file: Option<String>,
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    #[arg(long, value_name = "latest|YYYY-MM-DD", conflicts_with_all = ["tlpdb", "tlpdb_url"])]
    pub(super) remote: Option<RemoteSelector>,
    /// Expected SHA-256 of the decompressed registry metadata.
    #[arg(long)]
    pub(super) tlpdb_sha256: Option<String>,
    #[arg(long)]
    pub(super) store: Option<PathBuf>,
    #[arg(short, long)]
    pub(super) output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(super) struct SetArgs {
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    #[arg(long, value_name = "latest|YYYY-MM-DD", conflicts_with_all = ["tlpdb", "tlpdb_url"])]
    pub(super) remote: Option<RemoteSelector>,
    #[arg(long)]
    pub(super) tlpdb_sha256: Option<String>,
    #[arg(long)]
    pub(super) store: Option<PathBuf>,
    /// Directory for the index, the parts and `set.json`.
    #[arg(short, long)]
    pub(super) output: PathBuf,
}

#[derive(Debug, Args)]
pub(super) struct PackageFileArgs {
    #[arg(long)]
    pub(super) manifest: PathBuf,
    #[arg(long)]
    pub(super) store: Option<PathBuf>,
    #[arg(long)]
    pub(super) path: String,
    #[arg(short, long)]
    pub(super) output: PathBuf,
}

#[derive(Debug, Args)]
pub(super) struct FontMapsArgs {
    #[arg(long, default_value = "pqty.lock")]
    pub(super) lock: PathBuf,
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    #[arg(short, long)]
    pub(super) output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(super) struct LanguagesArgs {
    /// Optional lock binding the query to its exact registry snapshot.
    #[arg(long)]
    pub(super) lock: Option<PathBuf>,
    #[arg(long = "language", required = true)]
    pub(super) languages: Vec<String>,
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    #[arg(short, long)]
    pub(super) output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(super) struct TreeArgs {
    /// Root TeX file to scan.
    pub(super) root: PathBuf,
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    /// Select the rolling registry (`latest`) or an immutable dated
    /// Registry Snapshot (`YYYY-MM-DD`).
    #[arg(long, value_name = "latest|YYYY-MM-DD", conflicts_with_all = ["tlpdb", "tlpdb_url"])]
    pub(super) remote: Option<RemoteSelector>,
}

#[derive(Debug, Args)]
pub(super) struct WhyArgs {
    /// Root TeX file to scan.
    pub(super) root: PathBuf,
    /// Provider (tlpdb package) to explain, e.g. `graphics`.
    pub(super) provider: String,
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    /// Select the rolling registry (`latest`) or an immutable dated
    /// Registry Snapshot (`YYYY-MM-DD`).
    #[arg(long, value_name = "latest|YYYY-MM-DD", conflicts_with_all = ["tlpdb", "tlpdb_url"])]
    pub(super) remote: Option<RemoteSelector>,
}

#[derive(Debug, Args)]
pub(super) struct ResolveArgs {
    /// Root TeX file to scan.
    pub(super) root: PathBuf,
    /// Path to texlive.tlpdb. Auto-detected from the local TeX Live if omitted.
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    /// URL of a tlnet texlive.tlpdb(.xz) to fetch and cache instead of the
    /// local install. Carries container checksums the local tlpdb lacks.
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    /// Select the rolling registry (`latest`) or an immutable dated
    /// Registry Snapshot (`YYYY-MM-DD`).
    #[arg(long, value_name = "latest|YYYY-MM-DD", conflicts_with_all = ["tlpdb", "tlpdb_url"])]
    pub(super) remote: Option<RemoteSelector>,
    /// Write the resolved lockfile instead of printing it.
    #[arg(short, long)]
    pub(super) output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(super) struct InstallArgs {
    /// Lockfile to install from.
    #[arg(long, default_value = "pqty.lock")]
    pub(super) lock: PathBuf,
    /// Content-addressable store directory. Defaults to the user cache dir.
    #[arg(long)]
    pub(super) store: Option<PathBuf>,
    /// Output TEXMF tree to populate.
    #[arg(short = 'd', long, default_value = "pqty-texmf")]
    pub(super) out: PathBuf,
    /// How to place files in the TEXMF tree from the store.
    #[arg(long, value_enum, default_value_t = LinkMode::Copy)]
    pub(super) link: LinkMode,
    /// Skip store verification and replacement when the tree already
    /// carries this lock's environment fingerprint and every locked file.
    /// For build loops that own the tree; omit it to re-verify.
    #[arg(long)]
    pub(super) reuse_matching_tree: bool,
}

#[derive(Debug, Args)]
pub(super) struct LockArgs {
    /// Root TeX file to scan.
    pub(super) root: PathBuf,
    /// Path to texlive.tlpdb. Auto-detected from the local TeX Live if omitted.
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    /// Fetch metadata + containers from this tlnet URL instead of the local
    /// install.
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    /// Select the rolling registry (`latest`) or an immutable dated
    /// Registry Snapshot (`YYYY-MM-DD`).
    #[arg(long, value_name = "latest|YYYY-MM-DD", conflicts_with_all = ["tlpdb", "tlpdb_url"])]
    pub(super) remote: Option<RemoteSelector>,
    /// Require an exact runtime file in addition to source-discovered
    /// packages. May be repeated by toolchain/build-system consumers.
    #[arg(long = "require-file")]
    pub(super) required_files: Vec<String>,
    /// Require a registry provider in addition to source-discovered
    /// packages. May be repeated; pqty remains unaware of why it is needed.
    #[arg(long = "require-provider")]
    pub(super) required_providers: Vec<String>,
    /// Require a canonical `AddHyphen` language name or synonym. May be repeated.
    #[arg(long = "require-language")]
    pub(super) required_languages: Vec<String>,
    /// Expected SHA-256 of the decompressed tlpdb metadata.
    #[arg(long)]
    pub(super) tlpdb_sha256: Option<String>,
    /// TeX Live release that this metadata is of, such as `2026`.
    #[arg(long, requires_all = ["tlpdb_url", "tlpdb_sha256"])]
    pub(super) tlpdb_release: Option<String>,
    /// SHA-256 of the index of the package set that the engine has. The lock
    /// names the set and only has the packages that the project selects itself.
    #[arg(
        long,
        value_name = "DIGEST",
        value_parser = set_digest,
        requires = "tlpdb_release",
        conflicts_with_all = ["required_files", "required_providers", "required_languages"]
    )]
    pub(super) set: Option<String>,
    /// Content-addressable store directory. Defaults to the user cache dir.
    #[arg(long)]
    pub(super) store: Option<PathBuf>,
    /// Lockfile output path.
    #[arg(short, long, default_value = "pqty.lock")]
    pub(super) output: PathBuf,
}

/// A SHA-256 as a lock has it.
fn set_digest(text: &str) -> Result<String, String> {
    let hex = text.strip_prefix("sha256:").unwrap_or(text);
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("this is no SHA-256".to_string());
    }
    Ok(format!("sha256:{}", hex.to_ascii_lowercase()))
}

#[derive(Debug, Args)]
pub(super) struct ConvergeArgs {
    /// Fully materialized lockfile to update.
    #[arg(long, default_value = "pqty.lock")]
    pub(super) lock: PathBuf,
    /// JSON trace in the `pqty.trace/v1` format.
    #[arg(long)]
    pub(super) trace: PathBuf,
    /// Path to the exact texlive.tlpdb used by the lock. By default pqty
    /// reloads the registry recorded in the lock.
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    /// URL of the exact tlnet texlive.tlpdb(.xz) used by the lock. By
    /// default pqty reloads the registry recorded in the lock.
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    /// Content-addressable store directory. Defaults to the user cache dir.
    #[arg(long)]
    pub(super) store: Option<PathBuf>,
    /// Write the converged lock here. Defaults to updating `--lock`.
    #[arg(short, long)]
    pub(super) output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(super) struct RequireArgs {
    /// Fully materialized lockfile to extend.
    #[arg(long, default_value = "pqty.lock")]
    pub(super) lock: PathBuf,
    /// Runtime filename or normalized TDS path to require. May be repeated.
    #[arg(long = "file")]
    pub(super) files: Vec<String>,
    /// Registry provider to require. May be repeated.
    #[arg(long = "provider")]
    pub(super) providers: Vec<String>,
    /// Canonical `AddHyphen` language name or synonym. May be repeated.
    #[arg(long = "language")]
    pub(super) languages: Vec<String>,
    /// Path to the exact texlive.tlpdb used by the lock.
    #[arg(long, conflicts_with = "tlpdb_url")]
    pub(super) tlpdb: Option<PathBuf>,
    /// URL of the exact tlnet texlive.tlpdb used by the lock.
    #[arg(long, conflicts_with = "tlpdb")]
    pub(super) tlpdb_url: Option<String>,
    /// Content-addressable store directory. Defaults to the user cache dir.
    #[arg(long)]
    pub(super) store: Option<PathBuf>,
    /// Write the extended lock here. Defaults to updating `--lock`.
    #[arg(short, long)]
    pub(super) output: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub(super) enum RegistryAction {
    /// Publish the snapshot named by `--snapshot` from registry sources.
    Build {
        /// Directory with registry.toml and packages/.
        #[arg(long, default_value = "registry")]
        source: PathBuf,
        /// Published registry directory, created or appended to.
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Verify every document of a published registry directory.
    Check { path: PathBuf },
    /// Sign the index of a published registry directory for the next 60 days.
    /// The key is read from `PQTY_REGISTRY_SIGNING_KEY`.
    Sign { path: PathBuf },
    /// Create a signing key and print its public half.
    Key {
        /// New private file for the secret half.
        #[arg(short, long)]
        output: PathBuf,
    },
}
