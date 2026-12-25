//! Project commands against a registry written by hand from the published
//! format, so that the format does not depend on pqty's own builder.
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

struct Project {
    root: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        publish(&root.path().join("registry"));
        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("main.tex"), "\\usepackage{venue_2025}\n").unwrap();
        Self { root }
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.root.path().join("project").join(relative)
    }

    fn run(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_pqty"))
            .current_dir(self.root.path().join("project"))
            // Downloads and the package store belong to this test alone.
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .args(["--offline", "--progress", "json"])
            .args(arguments)
            .output()
            .unwrap()
    }

    fn ok(&self, arguments: &[&str]) -> (String, String) {
        let output = self.run(arguments);
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let (stdout, stderr) = (text(output.stdout), text(output.stderr));
        assert!(
            output.status.success(),
            "{arguments:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        (stdout, stderr)
    }

    fn fails(&self, arguments: &[&str]) -> String {
        let output = self.run(arguments);
        assert!(!output.status.success(), "{arguments:?} succeeded");
        String::from_utf8(output.stderr).unwrap()
    }

    fn lock(&self) -> Value {
        serde_json::from_slice(&fs::read(self.path("pqty.lock")).unwrap()).unwrap()
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn release(registry: &Path, sequence: u64, version: &str, origin: &str, file: &str) -> Value {
    let package = file.split('_').next().unwrap().trim_end_matches(".sty");
    let text = if origin == "community" {
        format!("% {file}\n\\RequirePackage{{base}}\n")
    } else {
        format!("% {file}\n")
    };
    let checksum = digest(text.as_bytes());
    fs::write(registry.join("objects").join(&checksum), &text).unwrap();
    let path = format!("tex/latex/{package}/{file}");
    json!({
        "version": version,
        "sequence": sequence,
        "published": "2026-07-26",
        "origin": origin,
        "description": format!("The {package} package"),
        "license": "MIT",
        "artifacts": [{
            "urls": [format!("objects/{checksum}")],
            "format": "file",
            "checksum": format!("sha256:{checksum}"),
            "size": text.len(),
            "members": { path.as_str(): file },
        }],
        "files": [path],
    })
}

/// Two snapshots; the second one brings version 2026 of `venue`.
fn publish(registry: &Path) {
    for directory in ["objects", "packages", "snapshots", "compat"] {
        fs::create_dir_all(registry.join(directory)).unwrap();
    }
    let base = release(registry, 1, "1.0", "texlive", "base.sty");
    let old = release(registry, 1, "2025", "community", "venue_2025.sty");
    let new = release(registry, 2, "2026", "community", "venue_2026.sty");
    for (name, releases) in [("base", vec![&base]), ("venue", vec![&old, &new])] {
        fs::write(
            registry.join(format!("packages/{name}.json")),
            json!({"schema": "pqty.registry-package/v1", "name": name, "releases": releases})
                .to_string(),
        )
        .unwrap();
    }
    let mut snapshots = serde_json::Map::new();
    for (id, venue, superseded) in [
        ("2026-07-26", &old, json!({})),
        (
            "2026-08-26",
            &new,
            json!({"venue_2025.sty": ["venue@2025"]}),
        ),
    ] {
        let bytes = json!({
            "schema": "pqty.registry-snapshot/v1",
            "registry": "example",
            "snapshot": id,
            "packages": {"base": &base, "venue": venue},
            "superseded": superseded,
        })
        .to_string();
        let file = fs::File::create(registry.join(format!("snapshots/{id}.json.gz"))).unwrap();
        let mut encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        encoder.write_all(bytes.as_bytes()).unwrap();
        encoder.finish().unwrap();
        snapshots.insert(
            id.to_string(),
            json!({"digest": format!("sha256:{}", digest(bytes.as_bytes())), "size": bytes.len()}),
        );
    }
    fs::write(
        registry.join("compat/2026-08-26.json"),
        json!({
            "schema": "pqty.registry-compat/v1",
            "snapshot": "2026-08-26",
            "engines": "pdfTeX",
            "results": [{
                "paper": "venue", "packages": ["venue@2026"], "engine": "pdflatex",
                "passed": false, "reason": "undefined macro",
            }],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        registry.join("registry.json"),
        json!({
            "schema": "pqty.registry-root/v1",
            "id": "example",
            "latest": "2026-08-26",
            "snapshots": snapshots,
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn a_project_selects_locks_installs_and_removes_registry_packages() {
    let project = Project::new();
    let registry = ["--registry", "../registry"];

    // Unselected packages are named, not used.
    let (_, stderr) = project.ok(&[&registry[..], &["lock", "main.tex"]].concat());
    assert!(
        stderr.contains("main.tex:1 needs venue_2025.sty, which is not in the TeX distribution; run `pqty add venue@2025`"),
        "{stderr}"
    );
    assert!(project.lock().get("closure").is_none());

    fs::write(
        project.path("pqty.toml"),
        "# kept\n[store]\npath = \"store\"\n",
    )
    .unwrap();
    let (stdout, _) = project.ok(&[
        &registry[..],
        &["--snapshot", "2026-07-26", "add", "venue", "base"],
    ]
    .concat());
    assert!(stdout.contains("base 1.0 comes with the TeX distribution"));
    assert!(stdout.contains("added venue 2025"));
    let config = fs::read_to_string(project.path("pqty.toml")).unwrap();
    assert_eq!(
        config,
        "# kept\n[store]\npath = \"store\"\n\n[registry]\nindex = \"../registry\"\nsnapshot = \"2026-07-26\"\n\n[packages]\nvenue = \"2025\"\n"
    );

    // From here on pqty.toml names the registry.
    assert!(
        project
            .ok(&["lock", "main.tex"])
            .0
            .contains("wrote pqty.lock")
    );
    let lock = project.lock();
    assert_eq!(lock["schema"], "pqty.lock/v2");
    assert_eq!(lock["registries"][0]["snapshot"], "2026-07-26");
    assert_eq!(lock["selections"][0]["package"], "venue");
    assert_eq!(lock["closure"].as_array().unwrap().len(), 2);
    assert!(project.path("store").is_dir());
    let (stdout, _) = project.ok(&["lock", "main.tex"]);
    assert!(stdout.contains("current pqty.lock"), "{stdout}");

    project.ok(&["install", "--out", "texmf"]);
    assert!(
        project
            .path("texmf/tex/latex/venue/venue_2025.sty")
            .is_file()
    );
    assert!(project.path("texmf/tex/latex/base/base.sty").is_file());
    let environment: Value = serde_json::from_str(&project.ok(&["env"]).0).unwrap();
    assert_eq!(environment["schema"], "pqty.env/v2");

    // A newer snapshot does not move the selected version.
    let (stdout, _) = project.ok(&["update"]);
    assert!(stdout.contains("moved to snapshot 2026-08-26"), "{stdout}");
    assert!(stdout.contains("venue 2026 is available (selected: 2025)"));
    project.ok(&["lock", "main.tex"]);
    let lock = project.lock();
    assert_eq!(lock["registries"][0]["snapshot"], "2026-08-26");
    assert_eq!(lock["selections"][0]["version"], "2025");
    assert!(project.ok(&["update"]).0.contains("already at snapshot"));

    // A command-line version wins over pqty.toml.
    fs::write(project.path("new.tex"), "\\usepackage{venue_2026}\n").unwrap();
    project.ok(&[
        "--package",
        "venue@2026",
        "lock",
        "new.tex",
        "-o",
        "new.lock",
    ]);
    assert!(
        project
            .ok(&["--package", "venue@2026", "tree", "new.tex"])
            .0
            .contains("venue")
    );

    project.ok(&["remove", "venue"]);
    let config = fs::read_to_string(project.path("pqty.toml")).unwrap();
    assert!(!config.contains("venue"), "{config}");
    let error = project.fails(&["remove", "venue"]);
    assert!(error.contains("pqty.toml does not select venue"), "{error}");
}

#[test]
fn an_exact_registry_lock_grows_from_requirements_and_traces() {
    let project = Project::new();
    fs::write(project.path("main.tex"), "Text.\n").unwrap();
    fs::write(
        project.path("pqty.toml"),
        "[registry]\nindex = \"../registry\"\n[packages]\nvenue = \"*\"\n",
    )
    .unwrap();
    project.ok(&["lock", "main.tex"]);
    assert_eq!(project.lock()["selections"][0]["version"], "2026");

    // An older version of a file is still only a suggestion here.
    let error = project.fails(&["require", "--file", "venue_2025.sty"]);
    assert!(error.contains("run `pqty add venue@2025`"), "{error}");

    let environment: Value = serde_json::from_str(&project.ok(&["env"]).0).unwrap();
    fs::write(
        project.path("trace.json"),
        json!({
            "schema": "pqty.trace/v1",
            "producer": "test",
            "environment_fingerprint": environment["fingerprint"],
            "inputs": [{
                "requested": "venue_2026.sty",
                "resolved": "tex/latex/venue/venue_2026.sty",
                "scope": "package",
                "kind": "tex",
            }],
        })
        .to_string(),
    )
    .unwrap();
    let (stdout, _) = project.ok(&["converge", "--trace", "trace.json"]);
    assert!(stdout.contains("\"changed\""), "{stdout}");
    let lock = project.lock();
    assert_eq!(lock["closure"].as_array().unwrap().len(), 2);
    assert_eq!(lock["schema"], "pqty.lock/v2");
}

#[test]
fn packages_can_be_searched_and_inspected() {
    let project = Project::new();
    let registry = ["--registry", "../registry"];
    let run = |arguments: &[&str]| project.ok(&[&registry[..], arguments].concat()).0;
    assert!(run(&["search", "venue_2026"]).starts_with("venue 2026 (pqty add venue)"));
    assert!(run(&["search", "venue_2025"]).contains("venue@2025 (older version)"));
    assert!(run(&["search", "the base"]).starts_with("base 1.0\n"));
    let error = project.fails(&["--registry", "../registry", "search", "absent"]);
    assert!(error.contains("no package matches absent"), "{error}");

    let info = run(&["info", "venue"]);
    for expected in [
        "venue 2026",
        "license:   MIT",
        "2025 published 2026-07-26",
        "venue@2026 with pdflatex: fails (undefined macro)",
    ] {
        assert!(info.contains(expected), "{expected} missing from\n{info}");
    }
}

#[test]
fn contradictory_registry_options_are_explained() {
    let project = Project::new();
    for (arguments, expected) in [
        (
            &["--package", "venue", "lock", "main.tex"][..],
            "--package needs a pqty registry",
        ),
        (&["search", "venue"], "`pqty search` needs a pqty registry"),
        (
            &[
                "--registry",
                "../registry",
                "lock",
                "main.tex",
                "--tlpdb",
                "x",
            ],
            "--registry and --snapshot replace --tlpdb",
        ),
        (
            &["--registry", "../registry", "package", "--provider", "base"],
            "does not support a pqty registry yet",
        ),
        (
            &["--registry", "../registry", "--no-config", "add", "venue"],
            "cannot run with --no-config",
        ),
        (
            &[
                "--registry",
                "../registry",
                "--snapshot",
                "2020-01-01",
                "add",
                "venue",
            ],
            "has no snapshot 2020-01-01; the newest is 2026-08-26",
        ),
        (
            &["registry", "build", "--output", "x"],
            "name the snapshot to publish",
        ),
    ] {
        let error = project.fails(arguments);
        assert!(error.contains(expected), "{arguments:?}: {error}");
    }
    assert!(!project.path("pqty.toml").exists());

    fs::write(project.path("pqty.toml"), "[packages]\nvenue = \"2025\"\n").unwrap();
    let error = project.fails(&["lock", "main.tex"]);
    assert!(
        error.contains("[packages] in pqty.toml needs a pqty registry"),
        "{error}"
    );
    let (stdout, _) = project.ok(&["registry", "check", "../registry"]);
    assert!(stdout.contains("registry is consistent"), "{stdout}");
}
