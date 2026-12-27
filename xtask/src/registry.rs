//! Build the registry and every test paper from it, then publish the results.
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pqty::{LockFile, ResolvedEnvironment};
use serde::Deserialize;

use crate::command::{
    capture, in_parallel, read_json, read_toml, repo_root, require_tools, scratch_dir, write_json,
};
use crate::tex::{AdaptTrace, Harness, TexLive, recursive_path};
use crate::{Result, message, upstream};

const COMPATIBILITY_SCHEMA: &str = "pqty.registry-compat/v1";
/// Each paper runs one TeX engine at a time.
const MAX_WORKERS: usize = 4;
/// Suffix of the output kept from a step that failed.
const FAILED_LOG: &str = ".failed.log";
/// Packages an engine preloads into its format beyond what a document names.
const FORMAT_PROVIDERS: [&str; 3] = ["latex", "l3kernel", "latex-firstaid-dev"];
/// Packages with the fonts and settings an engine uses without being asked.
const FONT_PROVIDERS: [&str; 3] = ["cm", "amsfonts", "texlive-scripts"];
/// The map TeX Live puts first: it replaces the base PostScript fonts.
const BASE_FONT_MAP: &str = "ps2pk35.map";
/// How often a paper may ask for another file that only TeX itself notices.
const MAX_ADDITIONS: usize = 40;
/// Format name, engine binary, and the arguments `fmtutil` builds it with.
const FORMATS: [(&str, &str, &[&str]); 3] = [
    (
        "pdflatex",
        "pdftex",
        &["-translate-file=cp227.tcx", "*pdflatex.ini"],
    ),
    ("xelatex", "xetex", &["-etex", "xelatex.ini"]),
    ("lualatex", "luahbtex", &["lualatex.ini"]),
];

/// The paper that a change of the registry code, but of no entry, builds.
const SMOKE_PAPER: &str = "neurips-2025";

/// Build the test papers in `registry/papers`, or the selected ones, from
/// nothing but the registry. A complete run records the results.
///
/// `--changed-since REF` selects the papers of the entries that differ from a
/// Git revision. `--published DIR` tests an already built registry and records
/// the results in it.
pub(crate) fn verify(arguments: &[String]) -> Result<()> {
    let harness = Harness::new()?;
    let root = harness.repo.join("registry");
    let (mut since, mut published, mut selected) = (None, None, Vec::new());
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let mut value = || {
            arguments
                .next()
                .ok_or_else(|| message(format!("{argument} needs a value")))
        };
        match argument.as_str() {
            "--changed-since" => since = Some(value()?),
            "--published" => published = Some(PathBuf::from(value()?)),
            paper => selected.push(paper.to_string()),
        }
    }
    let every = papers(&root.join("papers"), &[])?;
    require_paper_per_release(&root, &every)?;
    if let Some(since) = since {
        selected.extend(changed_papers(&harness.repo, since, &every)?);
        println!("xtask: selected {}", selected.join(", "));
    }
    let papers = papers(&root.join("papers"), &selected)?;
    build_papers(&harness, &papers, published.as_deref(), selected.is_empty())
}

/// Every release that projects may still select has to be built by a paper.
fn require_paper_per_release(root: &Path, papers: &[Paper]) -> Result<()> {
    let mut untested = Vec::new();
    for (name, releases) in upstream::packages(root)? {
        for release in releases
            .iter()
            .filter(|release| release.withdrawn.is_none())
        {
            let tested = papers
                .iter()
                .any(|paper| paper.packages.get(&name) == Some(&release.version));
            if !tested {
                untested.push(format!("{name} {}", release.version));
            }
        }
    }
    if untested.is_empty() {
        Ok(())
    } else {
        untested.sort();
        Err(message(format!(
            "no paper in registry/papers uses {}",
            untested.join(", ")
        )))
    }
}

/// Papers that differ from `since`, or that use a package that does.
fn changed_papers(repo: &Path, since: &str, papers: &[Paper]) -> Result<Vec<String>> {
    let mut command = Command::new("git");
    command.current_dir(repo).args([
        "diff",
        "--name-only",
        "--no-renames",
        since,
        "--",
        "registry",
    ]);
    let mut changed = capture(&mut command)?;
    // An entry somebody is still writing is not in Git yet.
    let mut command = Command::new("git");
    command.current_dir(repo).args([
        "ls-files",
        "--others",
        "--exclude-standard",
        "--",
        "registry",
    ]);
    changed.push_str(&capture(&mut command)?);
    let mut selected = Vec::new();
    for path in changed.lines() {
        let parts = path.split('/').collect::<Vec<_>>();
        for paper in papers {
            let affected = match parts.as_slice() {
                [_, "papers", name, ..] => paper.name == *name,
                [_, "packages", name, ..] => paper.packages.contains_key(*name),
                [_, "registry.toml"] => true,
                _ => false,
            };
            if affected && !selected.contains(&paper.name) {
                selected.push(paper.name.clone());
            }
        }
    }
    if selected.is_empty() {
        selected.push(SMOKE_PAPER.to_string());
    }
    Ok(selected)
}

/// Build published papers from arXiv without the style files their authors
/// bundled. Their sources are only cached below `target/`.
pub(crate) fn verify_arxiv(selected: &[String]) -> Result<()> {
    let listed: Vec<ArxivPaper> = read_json(&repo_root()?.join("registry/arxiv.json"))?;
    if let Some(unknown) = selected
        .iter()
        .find(|id| listed.iter().all(|paper| paper.id != **id))
    {
        return Err(message(format!("unknown arXiv paper {unknown}")));
    }
    require_tools(&["curl", "tar"])?;
    let harness = Harness::new()?;
    let papers = listed
        .iter()
        .filter(|paper| selected.is_empty() || selected.contains(&paper.id))
        .map(|paper| paper.prepare(&harness.repo.join("target/arxiv")))
        .collect::<Result<Vec<_>>>()?;
    build_papers(&harness, &papers, None, false)
}

fn build_papers(
    harness: &Harness,
    papers: &[Paper],
    published: Option<&Path>,
    record: bool,
) -> Result<()> {
    require_tools(&["pdflatex", "xelatex", "lualatex", "bibtex", "kpsewhich"])?;
    require_tools(&FORMATS.map(|(_, engine, _)| engine))?;
    let (output, snapshot) = match published {
        Some(path) => (fs::canonicalize(path)?, latest_snapshot(path)?),
        None => publish(harness)?,
    };

    let texlive = TexLive::discover()?;
    let scratch = scratch_dir("registry")?;
    let runner = Runner {
        harness,
        registry: &output,
        texlive: &texlive,
        work: scratch.path(),
        formats: scratch.path().join("formats"),
    };
    println!("xtask: building LaTeX formats from the registry");
    runner.build_formats()?;
    let results = runner.build_all(papers);
    let failed = results.iter().filter(|result| !result.passed()).count();
    if record {
        let mut version = Command::new("pdflatex");
        version.arg("--version");
        let engines = capture(&mut version)?;
        let compatibility = serde_json::json!({
            "schema": COMPATIBILITY_SCHEMA,
            "snapshot": snapshot,
            "engines": engines.lines().next().unwrap_or_default(),
            "results": results.iter().map(PaperResult::json).collect::<Vec<_>>(),
        });
        let path = output.join("compat").join(format!("{snapshot}.json"));
        fs::create_dir_all(output.join("compat"))?;
        write_json(&path, &compatibility)?;
        println!("xtask: wrote {}", path.display());
    }
    println!(
        "xtask: {} of {} papers built from the registry",
        results.len() - failed,
        results.len()
    );
    if failed == 0 {
        Ok(())
    } else {
        Err(message(format!("{failed} paper(s) failed")))
    }
}

/// Publish the registry sources into `target/registry`.
fn publish(harness: &Harness) -> Result<(PathBuf, String)> {
    let source = harness.repo.join("registry");
    let output = harness.repo.join("target/registry");
    let snapshot = upstream::texlive_snapshot(&source)?;
    // Always publish from scratch: this directory is only a test result, and
    // an existing snapshot could not be changed.
    if output.exists() {
        fs::remove_dir_all(&output)?;
    }
    println!("xtask: publishing registry snapshot {snapshot}");
    crate::command::run(
        harness
            .pqty()
            .args(["--no-config", "--snapshot", &snapshot, "registry", "build"])
            .arg("--source")
            .arg(&source)
            .arg("--output")
            .arg(&output),
    )?;
    crate::command::run(
        harness
            .pqty()
            .args(["--no-config", "registry", "check"])
            .arg(&output),
    )?;
    Ok((output, snapshot))
}

/// The newest snapshot of a published registry, signed or not.
fn latest_snapshot(published: &Path) -> Result<String> {
    let mut root: serde_json::Value = read_json(&published.join("registry.json"))?;
    if let Some(signed) = root["signed"].as_str() {
        root = serde_json::from_str(signed)?;
    }
    root["latest"]
        .as_str()
        .map(ToString::to_string)
        .ok_or_else(|| message("registry.json names no snapshot"))
}

/// A LaTeX project with a `pqty.toml` that selects its packages.
struct Paper {
    name: String,
    project: PathBuf,
    main: String,
    /// Selected packages with their versions.
    packages: BTreeMap<String, String>,
}

/// The part of a `pqty.toml` that selects packages.
#[derive(Deserialize)]
struct Selection {
    #[serde(default)]
    packages: BTreeMap<String, String>,
}

fn papers(root: &Path, selected: &[String]) -> Result<Vec<Paper>> {
    let mut papers = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        papers.push(Paper {
            name: entry.file_name().to_string_lossy().into_owned(),
            packages: read_toml::<Selection>(&entry.path().join("pqty.toml"))?.packages,
            project: entry.path(),
            main: "main.tex".to_string(),
        });
    }
    papers.sort_by(|left, right| left.name.cmp(&right.name));
    if let Some(unknown) = selected
        .iter()
        .find(|name| papers.iter().all(|paper| paper.name != **name))
    {
        return Err(message(format!("unknown registry paper {unknown}")));
    }
    papers.retain(|paper| selected.is_empty() || selected.contains(&paper.name));
    Ok(papers)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArxivPaper {
    /// Identifier with its version, whose source does not change.
    id: String,
    main: String,
    packages: BTreeMap<String, String>,
    /// Bundled files that the registry has to supply instead.
    remove: Vec<String>,
}

impl ArxivPaper {
    fn prepare(&self, cache: &Path) -> Result<Paper> {
        let archive = cache.join(format!("{}.tar", self.id));
        if !archive.is_file() {
            fs::create_dir_all(cache)?;
            println!("xtask: fetching arXiv {}", self.id);
            let partial = archive.with_extension("part");
            crate::command::run(
                Command::new("curl")
                    .args(["--fail", "--silent", "--show-error", "--location"])
                    .args(["--max-time", "120", "--output"])
                    .arg(&partial)
                    .arg(format!("https://arxiv.org/e-print/{}", self.id)),
            )?;
            fs::rename(partial, &archive)?;
            // arXiv asks automated clients to leave three seconds in between.
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        let project = cache.join(&self.id);
        if project.exists() {
            fs::remove_dir_all(&project)?;
        }
        fs::create_dir_all(&project)?;
        crate::command::run(
            Command::new("tar")
                .args(["--extract", "--no-same-owner", "--file"])
                .arg(&archive)
                .arg("--directory")
                .arg(&project),
        )?;
        for file in &self.remove {
            fs::remove_file(project.join(file))?;
        }
        let selection = toml::to_string(&BTreeMap::from([("packages", &self.packages)]))?;
        fs::write(project.join("pqty.toml"), selection)?;
        Ok(Paper {
            name: self.id.clone(),
            project,
            main: self.main.clone(),
            packages: self.packages.clone(),
        })
    }
}

fn copy_tree(from: &Path, to: &Path, files: bool) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target, files)?;
        } else if files {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

struct PaperResult {
    paper: String,
    engine: String,
    packages: Vec<String>,
    /// Packages that `pqty require` or a runtime trace added after the scan.
    added: usize,
    failure: Option<String>,
}

impl PaperResult {
    fn passed(&self) -> bool {
        self.failure.is_none()
    }

    fn json(&self) -> serde_json::Value {
        let mut value = serde_json::json!({
            "paper": self.paper,
            "packages": self.packages,
            "engine": self.engine,
            "passed": self.passed(),
        });
        if let Some(reason) = &self.failure {
            value["reason"] = serde_json::json!(reason);
        }
        value
    }
}

struct Runner<'a> {
    harness: &'a Harness,
    registry: &'a Path,
    texlive: &'a TexLive,
    work: &'a Path,
    formats: PathBuf,
}

/// Run one step quietly and report the reason in its output if it fails.
fn step(work: &Path, command: &mut Command, label: &str) -> Result<()> {
    let output = command.stdin(Stdio::null()).output()?;
    if output.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let mut lines = text
        .lines()
        .skip_while(|line| !line.starts_with('!') && !line.starts_with("pqty: "));
    let reason = match (lines.next(), lines.next()) {
        // Some packages leave the first line of their message empty.
        (Some(first), Some(second)) if first.trim_end().ends_with(':') => {
            let detail = second.split_once(')').map_or(second, |(_, detail)| detail);
            format!("{} {}", first.trim_end(), detail.trim())
        }
        (Some(first), _) => first.to_string(),
        (None, _) => text
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .unwrap_or("no output")
            .to_string(),
    };
    fs::write(work.join(format!("{label}{FAILED_LOG}")), text)?;
    Err(message(format!("{label}: {reason}")))
}

impl Runner<'_> {
    fn pqty(&self, project: &Path) -> Command {
        let mut command = self.harness.pqty();
        command
            .current_dir(project)
            .arg("--registry")
            .arg(self.registry)
            .args(["--progress", "json"]);
        command
    }

    /// Lock the project in `work`, together with `providers`.
    fn lock(&self, work: &Path, main: &str, providers: &[&str], store: &Path) -> Result<()> {
        let mut command = self.pqty(&work.join("project"));
        command
            .args(["lock", main, "--output"])
            .arg(work.join("pqty.lock"))
            .arg("--store")
            .arg(store);
        for provider in providers {
            command.args(["--require-provider", provider]);
        }
        step(work, &mut command, "lock")
    }

    /// Install the lock in `work` beside it.
    fn install(&self, work: &Path, store: &Path) -> Result<()> {
        let mut command = self.pqty(&work.join("project"));
        command
            .args(["install", "--link", "copy", "--lock"])
            .arg(work.join("pqty.lock"))
            .arg("--store")
            .arg(store)
            .arg("--out")
            .arg(work.join("texmf"));
        step(work, &mut command, "install")
    }

    /// Engines preload the LaTeX kernel, and packages refuse a kernel from
    /// another release. Build the formats from the snapshot's own kernel, so
    /// the results do not depend on when the host's formats were made.
    fn build_formats(&self) -> Result<()> {
        let work = &self.formats;
        let project = work.join("project");
        fs::create_dir_all(&project)?;
        fs::write(
            project.join("main.tex"),
            "\\documentclass{article}\n\\begin{document}\\end{document}\n",
        )?;
        let store = self.work.join("store-0");
        self.lock(work, "main.tex", &FORMAT_PROVIDERS, &store)?;
        self.install(work, &store)?;

        // The empty entry keeps the host font metrics, Unicode data, and
        // hyphenation patterns reachable after the installed packages.
        let inputs = env::join_paths([
            OsString::from("."),
            recursive_path(&work.join("texmf")),
            OsString::new(),
        ])?;
        let builds = FORMATS.map(|(name, engine, arguments)| {
            let mut command = Command::new(engine);
            command
                .current_dir(work)
                .env("TEXINPUTS", &inputs)
                .args(["-ini", "-interaction=nonstopmode", "-halt-on-error"])
                .arg(format!("-jobname={name}"))
                .arg(format!("-progname={name}"))
                .args(arguments);
            step(work, &mut command, name)
        });
        builds.into_iter().collect()
    }

    fn build_all(&self, papers: &[Paper]) -> Vec<PaperResult> {
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(MAX_WORKERS);
        in_parallel(papers, workers, |worker, paper| {
            // Locking holds its store, so workers would wait for each other
            // in a shared one.
            let result = self.build(paper, &self.work.join(format!("store-{worker}")));
            match &result.failure {
                None if result.added > 0 => println!(
                    "xtask: ok      {} ({} packages added after the scan)",
                    result.paper, result.added
                ),
                None => println!("xtask: ok      {}", result.paper),
                Some(reason) => println!("xtask: FAILED  {}: {reason}", result.paper),
            }
            result
        })
    }

    fn build(&self, paper: &Paper, store: &Path) -> PaperResult {
        let mut result = PaperResult {
            paper: paper.name.clone(),
            engine: String::new(),
            packages: Vec::new(),
            added: 0,
            failure: None,
        };
        if let Err(error) = self.try_build(paper, store, &mut result) {
            result.failure = Some(match self.keep_logs(&paper.name) {
                Ok(()) => error.to_string(),
                Err(lost) => format!("{error} (its logs were lost: {lost})"),
            });
        }
        result
    }

    fn logs(&self, paper: &str) -> PathBuf {
        self.harness.repo.join("target/registry-logs").join(paper)
    }

    /// Copy the output of failed steps out of the scratch space.
    fn keep_logs(&self, paper: &str) -> Result<()> {
        let logs = self.logs(paper);
        fs::create_dir_all(&logs)?;
        for log in failed_logs(&self.work.join(paper))? {
            fs::copy(&log, logs.join(log.file_name().unwrap_or_default()))?;
        }
        Ok(())
    }

    fn try_build(&self, paper: &Paper, store: &Path, result: &mut PaperResult) -> Result<()> {
        // Those of an earlier run would look like failures of this one.
        let logs = self.logs(&paper.name);
        if logs.exists() {
            fs::remove_dir_all(logs)?;
        }
        let work = self.work.join(&result.paper);
        let project = work.join("project");
        copy_tree(&paper.project, &project, true)?;
        let source = String::from_utf8_lossy(&fs::read(project.join(&paper.main))?).into_owned();
        result.engine = source
            .lines()
            .find_map(|line| line.strip_prefix("% !TEX program = "))
            .unwrap_or("pdflatex")
            .trim()
            .to_string();

        let run = PaperBuild {
            runner: self,
            engine: &result.engine,
            main: &paper.main,
            texmf: work.join("texmf"),
            lock: work.join("pqty.lock"),
            store,
            project,
            work,
        };
        self.lock(&run.work, &paper.main, &FONT_PROVIDERS, store)?;
        let lock: LockFile = read_json(&run.lock)?;
        result.packages = lock
            .selections
            .iter()
            .map(|selection| format!("{}@{}", selection.package, selection.version))
            .collect();
        for selection in &lock.selections {
            if !lock
                .closure
                .iter()
                .any(|package| package.provider == selection.package)
            {
                return Err(message(format!(
                    "the paper does not use the selected {}",
                    selection.package
                )));
            }
        }
        run.install()?;
        if let Err(first) = run.typeset_with_additions("build") {
            // Other requests hidden behind macros need a full distribution to
            // show up. Find them there, extend the lock, and build frozen.
            run.converge().map_err(|error| {
                message(format!("{first}; the runtime trace did not help: {error}"))
            })?;
            run.install()?;
            run.typeset_with_additions("build-converged")?;
        }
        let extended: LockFile = read_json(&run.lock)?;
        result.added = extended.closure.len().saturating_sub(lock.closure.len());
        // Keep the scratch space small; failed papers stay until the end.
        fs::remove_dir_all(&run.work)?;
        Ok(())
    }
}

/// The kept output of failed steps.
fn failed_logs(work: &Path) -> Result<Vec<PathBuf>> {
    let mut logs = Vec::new();
    for entry in fs::read_dir(work)? {
        let path = entry?.path();
        if path.to_string_lossy().ends_with(FAILED_LOG) {
            logs.push(path);
        }
    }
    Ok(logs)
}

/// The `pqty require` option and value for the first file TeX did not find.
fn missing_request(log: &str) -> Option<(&'static str, String)> {
    log.lines().find_map(|line| {
        if let Some((_, rest)) = line.split_once("Error: File `") {
            let (file, _) = rest.split_once("' not found")?;
            return Some(("--file", file.to_string()));
        }
        if let Some((_, rest)) = line.split_once("babel Error: Unknown option '") {
            let (language, _) = rest.split_once('\'')?;
            return Some(("--file", format!("{language}.ldf")));
        }
        if line.contains(" not loadable: ") {
            // `! Font T1/cmr/m/n/10=ecrm1000 at 10.0pt not loadable: ...`
            let (_, font) = line.rsplit_once('=')?;
            return Some(("--file", format!("{}.tfm", font.split(' ').next()?)));
        }
        // `(file utmb8a.pfb): cannot open Type 1 font file for reading`
        if let Some((start, _)) = line.split_once("): cannot open ") {
            let (_, file) = start.rsplit_once("(file ")?;
            return Some(("--file", file.to_string()));
        }
        // microtype stretches a font that is only there as a bitmap source.
        // The message does not name it; the usual case is an EC font.
        if line.contains("auto expansion is only possible with scalable") {
            return Some(("--provider", "cm-super".to_string()));
        }
        // `(file ecrm1000): Font ecrm1000 at 600 not found`
        let (_, font) = line.split_once("): Font ")?;
        (font.starts_with("ec") || font.starts_with("tc"))
            .then(|| ("--provider", "cm-super".to_string()))
    })
}

struct PaperBuild<'a> {
    runner: &'a Runner<'a>,
    engine: &'a str,
    main: &'a str,
    project: PathBuf,
    texmf: PathBuf,
    lock: PathBuf,
    store: &'a Path,
    work: PathBuf,
}

impl PaperBuild<'_> {
    fn pqty(&self) -> Command {
        self.runner.pqty(&self.project)
    }

    fn step(&self, command: &mut Command, label: &str) -> Result<()> {
        step(&self.work, command, label)
    }

    fn install(&self) -> Result<()> {
        self.runner.install(&self.work, self.store)?;

        // Use the font maps of the installed packages, not those of the host.
        let environment = ResolvedEnvironment::from_lock(&read_json(&self.lock)?)?;
        let mut maps = Vec::new();
        for map in
            std::iter::once(BASE_FONT_MAP).chain(environment.font_maps.iter().map(String::as_str))
        {
            if let Some(file) = environment
                .files
                .iter()
                .find(|file| file.request_name == map && file.tds_path.starts_with("fonts/map/"))
            {
                maps.extend(fs::read(self.texmf.join(&file.tds_path))?);
                maps.push(b'\n');
            }
        }
        fs::create_dir_all(self.work.join("maps"))?;
        fs::write(self.work.join("maps/pdftex.map"), maps)?;
        Ok(())
    }

    /// Typeset, and add what TeX reports as missing to the lock, as texe does.
    fn typeset_with_additions(&self, label: &str) -> Result<()> {
        let mut requested = Vec::new();
        loop {
            let build = format!("{label}-{}", requested.len());
            let Err(error) = self.typeset(&build) else {
                return Ok(());
            };
            let logs = failed_logs(&self.work)?;
            let mut text = String::new();
            for log in &logs {
                text.push_str(&String::from_utf8_lossy(&fs::read(log)?));
            }
            let Some(request) = missing_request(&text)
                .filter(|request| !requested.contains(request))
                .filter(|_| requested.len() < MAX_ADDITIONS)
            else {
                return Err(error);
            };
            for log in logs {
                fs::remove_file(log)?;
            }
            let mut command = self.pqty();
            command
                .arg("require")
                .args([request.0, &request.1])
                .arg("--lock")
                .arg(&self.lock)
                .arg("--store")
                .arg(self.store);
            self.step(&mut command, "require")
                .map_err(|reason| message(format!("{error}; {reason}")))?;
            self.install()?;
            requested.push(request);
        }
    }

    /// Only the project, the installed tree, and files that belong to the
    /// engines are on the search paths of TeX, `BibTeX`, and TeX fonts.
    fn typeset(&self, label: &str) -> Result<()> {
        let build = self.work.join(label);
        // `\include` writes next to its source, relative to the build directory.
        copy_tree(&self.project, &build, false)?;
        let mut inputs = vec![OsString::from("."), recursive_path(&self.texmf)];
        inputs.extend(
            self.runner
                .texlive
                .engine_tex_roots()
                .iter()
                .map(|path| recursive_path(path)),
        );
        let inputs = env::join_paths(inputs)?;
        let maps = env::join_paths([
            self.work.join("maps").into(),
            recursive_path(&self.texmf),
            OsString::new(),
        ])?;
        let engine = |pass: &str| {
            let mut command = self.engine(&build);
            command.env("TEXINPUTS", &inputs);
            for variable in ["TFMFONTS", "VFFONTS", "T1FONTS", "ENCFONTS"] {
                command.env(variable, recursive_path(&self.texmf));
            }
            command
                .env("TEXFONTMAPS", &maps)
                .envs([("MKTEXTFM", "0"), ("MKTEXPK", "0")]);
            self.step(&mut command, &format!("{} {pass}", self.engine))
        };
        engine("pass 1")?;
        if self.has_databases(&build)? {
            let mut bibtex = Command::new("bibtex");
            bibtex
                .current_dir(&build)
                .env(
                    "BSTINPUTS",
                    env::join_paths([self.project.clone().into(), recursive_path(&self.texmf)])?,
                )
                .env("BIBINPUTS", &self.project)
                .arg(self.output("")?);
            self.step(&mut bibtex, "bibtex")?;
            engine("pass 2")?;
        }
        engine("last pass")?;
        crate::command::nonempty_file(&build.join(self.output(".pdf")?))
    }

    /// Whether the paper cites databases it has. Published sources often come
    /// with a finished `.bbl` file instead.
    fn has_databases(&self, build: &Path) -> Result<bool> {
        let auxiliary = fs::read(build.join(self.output(".aux")?))?;
        let auxiliary = String::from_utf8_lossy(&auxiliary);
        Ok(auxiliary
            .split_once("\\bibdata{")
            .and_then(|(_, rest)| rest.split_once('}'))
            .is_some_and(|(databases, _)| {
                databases
                    .split(',')
                    .map(|name| name.trim().trim_end_matches(".bib"))
                    // revtex and similar classes generate their own databases.
                    .any(|name| self.project.join(format!("{name}.bib")).is_file())
            }))
    }

    /// Name of an output file of this paper.
    fn output(&self, extension: &str) -> Result<String> {
        self.main
            .strip_suffix(".tex")
            .map(|stem| format!("{stem}{extension}"))
            .ok_or_else(|| message(format!("{} is not a .tex file", self.main)))
    }

    fn engine(&self, build: &Path) -> Command {
        let mut command = Command::new(self.engine);
        command
            .current_dir(&self.project)
            .env("TEXMFHOME", &self.texmf)
            .env("TEXFORMATS", &self.runner.formats)
            .args(["-interaction=nonstopmode", "-halt-on-error", "-recorder"])
            .arg("-no-shell-escape")
            .arg("-output-directory")
            .arg(build)
            .arg(self.main);
        command
    }

    fn converge(&self) -> Result<()> {
        let texlive = self.runner.texlive;
        let build = self.work.join("discovery");
        copy_tree(&self.project, &build, false)?;
        let mut command = self.engine(&build);
        command.env(
            "TEXINPUTS",
            env::join_paths([
                OsString::from("."),
                recursive_path(&self.texmf),
                recursive_path(&texlive.dist),
            ])?,
        );
        self.step(&mut command, "discovery")?;
        let mut engine_roots = texlive.engine_roots(None);
        engine_roots.push(self.runner.formats.clone());
        let environment = self.work.join("environment.json");
        let trace = self.work.join("trace.json");
        self.runner.harness.environment(&self.lock, &environment)?;
        self.runner.harness.adapt_trace(&AdaptTrace {
            fls: &build.join(self.output(".fls")?),
            environment: &environment,
            project: &self.project,
            build: &build,
            package_roots: &[self.texmf.clone(), texlive.dist.clone()],
            engine_roots: &engine_roots,
            output: &trace,
        })?;
        let mut command = self.pqty();
        command
            .arg("converge")
            .arg("--lock")
            .arg(&self.lock)
            .arg("--trace")
            .arg(&trace)
            .arg("--store")
            .arg(self.store);
        self.step(&mut command, "converge")
    }
}

#[cfg(test)]
mod tests {
    use super::verify_arxiv;

    #[test]
    fn an_arxiv_paper_that_is_not_listed_is_refused() {
        // The identifiers in registry/arxiv.json end with their version.
        let error = verify_arxiv(&["2611.08706".to_string()]).unwrap_err();
        assert_eq!(error.to_string(), "unknown arXiv paper 2611.08706");
    }
}
