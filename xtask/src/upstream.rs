//! Compare the registry entries with what their authors publish today.
//!
//! This only reports. A new version is added by hand, like any other entry.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Deserialize;

use crate::command::{ScratchDir, capture, read_json, repo_root, require_tools};
use crate::{Result, message};

const MAX_WORKERS: usize = 6;
/// How many months ago the TeX Live database may be from.
const MAX_TEXLIVE_MONTHS: u32 = 2;
const RAW_GITHUB: &str = "https://raw.githubusercontent.com/";

/// `registry/upstream.json`: what the entries themselves cannot tell.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Watches {
    pages: Vec<Page>,
    /// SHA-256 of newer upstream files that a maintainer saw and left out.
    known: BTreeMap<String, String>,
}

/// A page on which the author links the current style. `{year}` stands for the
/// year of the conference in both fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    package: String,
    url: String,
    /// Text the page has as soon as the style for that year is out.
    text: String,
}

/// The fields of `registry.toml` that matter here.
#[derive(Deserialize)]
struct Sources {
    texlive: Texlive,
}

#[derive(Deserialize)]
struct Texlive {
    snapshot: String,
}

/// The fields of a release description that matter here.
#[derive(Deserialize)]
struct Release {
    version: String,
    #[serde(default)]
    revision: usize,
    released: String,
    withdrawn: Option<String>,
    #[serde(rename = "artifact")]
    artifacts: Vec<Download>,
}

#[derive(Deserialize)]
struct Download {
    urls: Vec<String>,
    sha256: String,
}

/// What a host answered.
#[derive(Clone)]
enum Answer {
    Content { sha256: String, text: String },
    Missing,
    Failed(String),
}

type Packages = BTreeMap<String, Vec<Release>>;
type Answers = BTreeMap<String, Answer>;

pub(crate) fn verify() -> Result<()> {
    require_tools(&["curl", "date", "sha256sum"])?;
    let root = repo_root()?.join("registry");
    let packages = packages(&root)?;
    let watches: Watches = read_json(&root.join("upstream.json"))?;
    let today = capture(Command::new("date").args(["-u", "+%Y-%m-%d"]))?;
    let year = today.chars().take(4).collect::<String>().parse()?;
    let sources: Sources = toml::from_str(&fs::read_to_string(root.join("registry.toml"))?)?;
    // The first pass only collects the addresses that the second one reads.
    let mut wanted = BTreeSet::new();
    findings(&packages, &watches, year, &mut |url| {
        wanted.insert(url.to_string());
        Answer::Missing
    });
    let answers = fetch_all(&wanted.into_iter().collect::<Vec<_>>())?;
    let mut findings = findings(&packages, &watches, year, &mut |url| answers[url].clone());
    let snapshot = &sources.texlive.snapshot;
    if months_between(snapshot, &today).is_none_or(|months| months > MAX_TEXLIVE_MONTHS) {
        findings.push(format!(
            "registry.toml: the TeX Live packages are from {snapshot}; import a newer day"
        ));
    }
    if findings.is_empty() {
        println!(
            "xtask: {} packages are current ({} addresses checked)",
            packages.len(),
            answers.len()
        );
        return Ok(());
    }
    for finding in &findings {
        println!("- {finding}");
    }
    Err(message(format!(
        "{} difference(s) from upstream; see docs/adding-a-package.md#when-the-weekly-check-fails",
        findings.len()
    )))
}

fn packages(root: &Path) -> Result<Packages> {
    let mut packages = Packages::new();
    for package in fs::read_dir(root.join("packages"))? {
        let package = package?;
        let mut releases = Vec::new();
        for release in fs::read_dir(package.path())? {
            let path = release?.path();
            let release: Release = toml::from_str(&fs::read_to_string(&path)?)
                .map_err(|error| message(format!("{}: {error}", path.display())))?;
            releases.push(release);
        }
        releases.sort_by(|left, right| {
            (&left.released, &left.version, left.revision).cmp(&(
                &right.released,
                &right.version,
                right.revision,
            ))
        });
        packages.insert(package.file_name().to_string_lossy().into_owned(), releases);
    }
    Ok(packages)
}

/// Every difference between the entries and the answers of `ask`, which is
/// asked for the same addresses whatever it answers.
fn findings(
    packages: &Packages,
    watches: &Watches,
    this_year: u16,
    ask: &mut impl FnMut(&str) -> Answer,
) -> Vec<String> {
    let mut found = BTreeSet::new();
    for (name, releases) in packages {
        for release in releases
            .iter()
            .filter(|release| release.withdrawn.is_none())
        {
            let label = format!("{name} {}", release.version);
            for download in &release.artifacts {
                for url in &download.urls {
                    match ask(url) {
                        Answer::Content { sha256, .. } if sha256 == download.sha256 => {}
                        Answer::Content { .. } => {
                            found.insert(format!("{label}: the download changed: {url}"));
                        }
                        Answer::Missing => {
                            found.insert(format!("{label}: the download is gone: {url}"));
                        }
                        Answer::Failed(reason) => {
                            found.insert(format!("{label}: could not check {url}: {reason}"));
                        }
                    }
                }
            }
        }
        let Some(newest) = releases.iter().rfind(|release| release.withdrawn.is_none()) else {
            continue;
        };
        for download in &newest.artifacts {
            for url in &download.urls {
                newer_files(
                    name, newest, download, url, watches, this_year, ask, &mut found,
                );
            }
        }
        for page in watches.pages.iter().filter(|page| page.package == *name) {
            newer_page(name, newest, page, this_year, ask, &mut found);
        }
    }
    for page in &watches.pages {
        if !packages.contains_key(&page.package) {
            found.insert(format!("upstream.json: no package {}", page.package));
        }
    }
    found.into_iter().collect()
}

/// Look for the same file on the default branch, and for its next year.
#[allow(clippy::too_many_arguments)]
fn newer_files(
    name: &str,
    newest: &Release,
    download: &Download,
    url: &str,
    watches: &Watches,
    this_year: u16,
    ask: &mut impl FnMut(&str) -> Answer,
    found: &mut BTreeSet<String>,
) {
    let is_known =
        |url: &str, sha256: &str| watches.known.get(url).is_some_and(|known| known == sha256);
    let branch = on_default_branch(url);
    if let Some(url) = &branch {
        match ask(url) {
            Answer::Content { sha256, .. } if sha256 == download.sha256 => {}
            Answer::Content { sha256, .. } if is_known(url, &sha256) => {}
            Answer::Content { sha256, .. } => {
                found.insert(format!(
                    "{name}: the author has a newer file than {}: {url} (sha256 {sha256})",
                    newest.version
                ));
            }
            Answer::Missing => {
                found.insert(format!("{name}: the author moved or removed {url}"));
            }
            Answer::Failed(reason) => {
                found.insert(format!("{name}: could not check {url}: {reason}"));
            }
        }
    }
    let url = branch.as_deref().unwrap_or(url);
    for year in later_years(&newest.version, this_year) {
        let next = url.replace(&newest.version, &year.to_string());
        if next == url {
            continue;
        }
        match ask(&next) {
            Answer::Content { sha256, .. } if !is_known(&next, &sha256) => {
                found.insert(format!("{name}: a style for {year} is out: {next}"));
            }
            Answer::Content { .. } | Answer::Missing => {}
            Answer::Failed(reason) => {
                found.insert(format!("{name}: could not check {next}: {reason}"));
            }
        }
    }
}

/// Look for a later year on the author's page. The page of the current year
/// still has to match, so that a watch that stopped working is noticed.
fn newer_page(
    name: &str,
    newest: &Release,
    page: &Page,
    this_year: u16,
    ask: &mut impl FnMut(&str) -> Answer,
    found: &mut BTreeSet<String>,
) {
    let mut mentions = |year: &str| {
        let url = page.url.replace("{year}", year);
        let expected = page.text.replace("{year}", year).to_lowercase();
        let result = match ask(&url) {
            Answer::Content { text, .. } => Ok(text.to_lowercase().contains(&expected)),
            Answer::Missing => Ok(false),
            Answer::Failed(reason) => Err(reason),
        };
        (url, expected, result)
    };
    match mentions(&newest.version) {
        (_, _, Ok(true)) => {}
        (url, expected, Ok(false)) => {
            found.insert(format!("{name}: {url} no longer mentions {expected}"));
        }
        (url, _, Err(reason)) => {
            found.insert(format!("{name}: could not check {url}: {reason}"));
        }
    }
    if !page.url.contains("{year}") {
        return;
    }
    for year in later_years(&newest.version, this_year) {
        match mentions(&year.to_string()) {
            (url, expected, Ok(true)) => {
                found.insert(format!(
                    "{name}: a style for {year} is out: {url} mentions {expected}"
                ));
            }
            (_, _, Ok(false)) => {}
            (url, _, Err(reason)) => {
                found.insert(format!("{name}: could not check {url}: {reason}"));
            }
        }
    }
}

/// The years after a yearly version for which a style can exist by now. Some
/// conferences skip a year, so this does not stop at the next one.
fn later_years(version: &str, this_year: u16) -> std::ops::RangeInclusive<u16> {
    let year = Some(version)
        .filter(|version| version.len() == 4)
        .and_then(|version| version.parse::<u16>().ok())
        .unwrap_or(u16::MAX - 1);
    year + 1..=this_year + 1
}

/// Calendar months from one `YYYY-MM-DD` date to a later one.
fn months_between(from: &str, to: &str) -> Option<u32> {
    let months = |date: &str| {
        let mut parts = date.split('-').map(|part| part.parse::<u32>().ok());
        Some(parts.next()?? * 12 + parts.next()??)
    };
    months(to)?.checked_sub(months(from)?)
}

/// The address of a file pinned to a GitHub commit on the default branch.
fn on_default_branch(url: &str) -> Option<String> {
    let parts = url
        .strip_prefix(RAW_GITHUB)?
        .splitn(4, '/')
        .collect::<Vec<_>>();
    let [owner, repository, _, path] = parts.as_slice() else {
        return None;
    };
    Some(format!("{RAW_GITHUB}{owner}/{repository}/HEAD/{path}"))
}

fn fetch_all(urls: &[String]) -> Result<Answers> {
    let scratch = ScratchDir::new("upstream")?;
    let next = AtomicUsize::new(0);
    let answers = Mutex::new(Answers::new());
    std::thread::scope(|scope| {
        for _ in 0..MAX_WORKERS {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(url) = urls.get(index) else {
                        break;
                    };
                    let answer = fetch(url, &scratch.path().join(index.to_string()))
                        .unwrap_or_else(|error| Answer::Failed(error.to_string()));
                    answers
                        .lock()
                        .expect("no worker panics while it holds the lock")
                        .insert(url.clone(), answer);
                }
            });
        }
    });
    Ok(answers.into_inner()?)
}

fn fetch(url: &str, output: &Path) -> Result<Answer> {
    let answer = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
        ])
        .args(["--max-time", "60", "--max-filesize", "50000000"])
        // Hosts fail now and then, and nobody should hear about that.
        .args([
            "--retry",
            "5",
            "--retry-all-errors",
            "--retry-max-time",
            "150",
        ])
        .args(["--write-out", "%{http_code}", "--output"])
        .arg(output)
        .arg(url)
        .output()?;
    if !answer.status.success() {
        let reason = String::from_utf8_lossy(&answer.stderr);
        return Ok(Answer::Failed(
            reason.lines().last().unwrap_or("curl failed").to_string(),
        ));
    }
    match String::from_utf8_lossy(&answer.stdout).as_ref() {
        "200" => {
            let digest = capture(Command::new("sha256sum").arg("--").arg(output))?;
            Ok(Answer::Content {
                sha256: digest.chars().take(64).collect(),
                text: String::from_utf8_lossy(&fs::read(output)?).into_owned(),
            })
        }
        "404" | "410" => Ok(Answer::Missing),
        status => Ok(Answer::Failed(format!("HTTP status {status}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZIP: &str = "https://media.example.org/2026/demo2026.zip";
    const STYLE: &str = "https://raw.githubusercontent.com/demo/kit/0123abc/demo.sty";
    const BRANCH: &str = "https://raw.githubusercontent.com/demo/kit/HEAD/demo.sty";

    fn entry(name: &str, version: &str, url: &str) -> Packages {
        let release = Release {
            version: version.into(),
            revision: 0,
            released: "2026-01-01".into(),
            withdrawn: None,
            artifacts: vec![Download {
                urls: vec![url.into()],
                sha256: "ours".into(),
            }],
        };
        Packages::from([(name.into(), vec![release])])
    }

    fn content(sha256: &str, text: &str) -> Answer {
        Answer::Content {
            sha256: sha256.into(),
            text: text.into(),
        }
    }

    /// Findings when the hosts answer with `answers` and nothing else exists.
    fn check(packages: &Packages, watches: &Watches, answers: &[(&str, Answer)]) -> Vec<String> {
        findings(packages, watches, 2026, &mut |url| {
            answers
                .iter()
                .find(|(known, _)| *known == url)
                .map_or(Answer::Missing, |(_, answer)| answer.clone())
        })
    }

    #[test]
    fn a_changed_missing_or_unreachable_download_is_reported() {
        let packages = entry("demo", "2026", ZIP);
        let check = |answers: &[_]| check(&packages, &Watches::default(), answers);
        assert!(check(&[(ZIP, content("ours", ""))]).is_empty());
        assert_eq!(
            check(&[(ZIP, content("theirs", ""))]),
            [format!("demo 2026: the download changed: {ZIP}")]
        );
        assert_eq!(
            check(&[]),
            [format!("demo 2026: the download is gone: {ZIP}")]
        );
        assert_eq!(
            check(&[(ZIP, Answer::Failed("no route".into()))]),
            [format!("demo 2026: could not check {ZIP}: no route")]
        );

        // A withdrawn release needs no attention any more.
        let mut packages = packages;
        packages.get_mut("demo").unwrap()[0].withdrawn = Some("gone".into());
        assert!(super::tests::check(&packages, &Watches::default(), &[]).is_empty());
    }

    #[test]
    fn a_later_year_is_found_also_after_a_skipped_one() {
        let next = "https://media.example.org/2027/demo2027.zip";
        let current = (ZIP, content("ours", ""));
        let expected = [format!("demo: a style for 2027 is out: {next}")];
        let answers = [current, (next, content("new", ""))];
        let packages = entry("demo", "2026", ZIP);
        assert_eq!(check(&packages, &Watches::default(), &answers), expected);

        let url = "https://media.example.org/2025/demo2025.zip";
        let packages = entry("demo", "2025", url);
        let answers = [(url, content("ours", "")), (next, content("new", ""))];
        assert_eq!(check(&packages, &Watches::default(), &answers), expected);
    }

    #[test]
    fn a_newer_file_on_the_default_branch_is_reported_until_it_is_known() {
        let packages = entry("demo", "1.6", STYLE);
        let mut watches = Watches::default();
        let ours = (STYLE, content("ours", ""));
        assert!(
            check(
                &packages,
                &watches,
                &[ours.clone(), (BRANCH, content("ours", ""))]
            )
            .is_empty()
        );
        assert_eq!(
            check(&packages, &watches, std::slice::from_ref(&ours)),
            [format!("demo: the author moved or removed {BRANCH}")]
        );
        let answers = [ours, (BRANCH, content("new", ""))];
        let found = check(&packages, &watches, &answers);
        assert!(found[0].contains("a newer file than 1.6"), "{found:?}");
        watches.known.insert(BRANCH.into(), "new".into());
        assert!(check(&packages, &watches, &answers).is_empty());
        watches.known.insert(BRANCH.into(), "older".into());
        assert_eq!(check(&packages, &watches, &answers).len(), 1);
    }

    #[test]
    fn a_page_announces_the_next_year_and_a_broken_watch() {
        let packages = entry("demo", "2026", ZIP);
        let watches = Watches {
            pages: vec![Page {
                package: "demo".into(),
                url: "https://example.org/{year}/authors".into(),
                text: "demo{year}.zip".into(),
            }],
            known: BTreeMap::new(),
        };
        let (now, next) = (
            "https://example.org/2026/authors",
            "https://example.org/2027/authors",
        );
        let zip = (ZIP, content("ours", ""));
        let current = (now, content("", "get Demo2026.zip here"));
        let early = (next, content("", "coming soon"));
        assert!(check(&packages, &watches, &[zip.clone(), current.clone(), early]).is_empty());
        let out = (next, content("", "get styles/demo2027.zip here"));
        assert_eq!(
            check(&packages, &watches, &[zip.clone(), current, out]),
            [format!(
                "demo: a style for 2027 is out: {next} mentions demo2027.zip"
            )]
        );
        assert_eq!(
            check(&packages, &watches, &[zip]),
            [format!("demo: {now} no longer mentions demo2026.zip")]
        );
    }

    #[test]
    fn the_age_of_the_texlive_packages_is_counted_in_months() {
        assert_eq!(months_between("2026-12-18", "2026-12-25\n"), Some(0));
        assert_eq!(months_between("2026-12-18", "2027-03-01\n"), Some(3));
        assert_eq!(months_between("2027-01-01", "2026-12-25\n"), None);
        assert_eq!(months_between("latest", "2026-12-25\n"), None);
    }

    #[test]
    fn the_registry_and_its_watches_can_be_read() {
        let root = repo_root().unwrap().join("registry");
        let packages = packages(&root).unwrap();
        let watches: Watches = read_json(&root.join("upstream.json")).unwrap();
        for page in &watches.pages {
            assert!(packages.contains_key(&page.package), "{}", page.package);
        }
    }
}
