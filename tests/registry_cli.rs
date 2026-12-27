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

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pqty"));
        command
            .current_dir(self.root.path().join("project"))
            // Downloads and the package store belong to this test alone.
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .env_remove("PQTY_REGISTRY")
            .args(["--offline", "--progress", "json"]);
        command
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.command().args(arguments).output().unwrap()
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
    let write_document = |name: String, document: &Value| {
        let bytes = document.to_string();
        let file = fs::File::create(registry.join("snapshots").join(name)).unwrap();
        let mut encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        encoder.write_all(bytes.as_bytes()).unwrap();
        encoder.finish().unwrap();
        json!({"digest": format!("sha256:{}", digest(bytes.as_bytes())), "size": bytes.len()})
    };
    let mut snapshots = serde_json::Map::new();
    for (id, venue, superseded, older) in [
        ("2026-07-26", &old, json!({}), json!({})),
        (
            "2026-08-26",
            &new,
            json!({"venue_2025.sty": ["venue@2025"], "PhDThesis.cls": ["venue@2025"]}),
            // `json!` keeps object keys sorted, as the digest of a release needs.
            json!({"venue": {"1": {
                "version": "2025",
                "digest": format!("sha256:{}", digest(old.to_string().as_bytes())),
            }}}),
        ),
    ] {
        let mut document = json!({
            "schema": "pqty.registry-snapshot/v1",
            "registry": "example",
            "snapshot": id,
            "packages": {"base": &base, "venue": venue},
            "superseded": superseded,
            "older": older,
        });
        let mut reference = write_document(format!("{id}.json.gz"), &document);
        document["packages"].as_object_mut().unwrap().remove("base");
        reference["community"] = write_document(format!("{id}.community.json.gz"), &document);
        snapshots.insert(id.to_string(), reference);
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
    for query in ["venue_2025", "PhDThesis", "phdthesis.cls"] {
        let found = run(&["search", query]);
        assert!(
            found.contains("venue@2025 (older version)"),
            "{query}: {found}"
        );
    }
    assert!(run(&["search", "the base"]).starts_with("base 1.0\n"));
    let error = project.fails(&["--registry", "../registry", "search", "absent"]);
    assert!(error.contains("no package matches absent"), "{error}");

    let info = run(&["info", "venue"]);
    for expected in [
        "venue 2026",
        "license:   MIT",
        "versions:\n  2026\n  2025\n",
        "venue@2026 with pdflatex: fails (undefined macro)",
    ] {
        assert!(info.contains(expected), "{expected} missing from\n{info}");
    }
}

#[test]
fn wrong_registry_options_are_explained() {
    let project = Project::new();
    for (arguments, expected) in [
        (
            &["--registry", "../registry", "--no-config", "add", "venue"][..],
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
            &["--registry-key", "secret", "search", "venue"],
            "invalid registry key",
        ),
        (
            &["registry", "build", "--output", "x"],
            "name the snapshot to publish",
        ),
        (
            &["registry", "sign", "../registry"],
            "PQTY_REGISTRY_SIGNING_KEY holds no signing key",
        ),
        // Without the network, the built-in registry has nothing to offer yet.
        (
            &["--package", "venue", "lock", "main.tex"],
            "offline mode requires",
        ),
    ] {
        let error = project.fails(arguments);
        assert!(error.contains(expected), "{arguments:?}: {error}");
    }
    assert!(!project.path("pqty.toml").exists());
}

/// Selected packages join the TeX Live database that a consumer names, and the
/// environment variable replaces the address of the built-in registry.
#[test]
fn registry_packages_join_a_named_texlive_database() {
    let project = Project::new();
    let root = project.root.path();
    let style = root.join("texlive/texmf-dist/tex/latex/base/base.sty");
    fs::create_dir_all(style.parent().unwrap()).unwrap();
    fs::write(&style, "% distribution\n").unwrap();
    fs::create_dir_all(root.join("texlive/tlpkg")).unwrap();
    fs::write(
        root.join("texlive/tlpkg/texlive.tlpdb"),
        "name base\ncategory Package\nrevision 9\nrunfiles size=1\n texmf-dist/tex/latex/base/base.sty\n",
    )
    .unwrap();
    let texlive = ["--tlpdb", "../texlive/tlpkg/texlive.tlpdb"];
    let run = |arguments: &[&str]| {
        let output = project
            .command()
            .env("PQTY_REGISTRY", root.join("registry"))
            .args(arguments)
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let (stdout, stderr) = (text(output.stdout), text(output.stderr));
        assert!(output.status.success(), "{arguments:?}\n{stdout}\n{stderr}");
        (stdout, stderr)
    };

    // Nothing is selected yet: the lock is an ordinary one, with a hint.
    let (_, stderr) = run(&[&["--no-config", "lock", "main.tex"][..], &texlive].concat());
    assert!(stderr.contains("run `pqty add venue@2025`"), "{stderr}");
    assert_eq!(project.lock()["schema"], "pqty.lock/v1");
    let (stdout, _) = run(&["suggest", "venue_2025.sty", "venue_2026.sty", "none.sty"]);
    assert_eq!(
        serde_json::from_str::<Value>(&stdout).unwrap(),
        json!({"schema": "pqty.suggestions/v1", "files": {
            "none.sty": [], "venue_2025.sty": ["venue@2025"], "venue_2026.sty": ["venue"],
        }})
    );

    let selected = ["--no-config", "--package", "venue@2025"];
    run(&[&selected[..], &["lock", "main.tex"], &texlive].concat());
    let lock = project.lock();
    assert_eq!(lock["schema"], "pqty.lock/v2");
    assert_eq!(lock["registries"][0]["kind"], "tlnet");
    assert_eq!(lock["registries"][1]["snapshot"], "2026-08-26");
    let sources = lock["closure"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["source"]["registry"])
        .collect::<Vec<_>>();
    assert_eq!(sources, ["texlive-local", "example"]);

    // The lock is enough to install and to grow.
    run(&["install", "--out", "texmf"]);
    let base = fs::read_to_string(project.path("texmf/tex/latex/base/base.sty")).unwrap();
    assert_eq!(base, "% distribution\n");
    run(&["require", "--file", "base.sty"]);
    assert_eq!(project.lock()["registries"], lock["registries"]);

    // Lazy clients get the metadata of a selected package the same way.
    let (stdout, _) = run(&[
        &selected[..],
        &["package", "--file", "venue_2025.sty"],
        &texlive,
    ]
    .concat());
    let package: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(package["registry"]["id"], "example");
    assert_eq!(package["files"].as_array().unwrap().len(), 1);

    // The download plan counts the TeX Live containers and the release files.
    let mut remote = lock.clone();
    remote["registries"][0]["url"] = json!("https://example.invalid/tlnet");
    remote["closure"][0]["source"]["container_checksum"] = json!("ab".repeat(64));
    remote["closure"][0]["source"]["container_size"] = json!(7);
    fs::write(project.path("remote.lock"), remote.to_string()).unwrap();
    fs::remove_dir_all(root.join("cache/pqty/store")).unwrap();
    let stderr = project.fails(&["install", "--lock", "remote.lock", "--out", "remote"]);
    let planned = stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["event"] == "download-plan")
        .map(|event| event["items_total"].as_u64().unwrap())
        .sum::<u64>();
    assert_eq!(planned, 2, "{stderr}");

    // A named database also replaces the one that pqty.toml names.
    fs::write(
        project.path("pqty.toml"),
        "[registry]\nremote = \"2026-07-26\"\n[packages]\nvenue = \"2025\"\n",
    )
    .unwrap();
    run(&[&["lock", "main.tex"][..], &texlive].concat());
    assert_eq!(project.lock()["registries"], lock["registries"]);
}

/// Keys come from pqty itself, sign what `registry build` wrote, and only the
/// public half is ever printed.
#[test]
fn a_registry_is_signed_with_a_generated_key() {
    let project = Project::new();
    let (public, _) = project.ok(&["registry", "key", "--output", "key"]);
    assert!(public.starts_with("ed25519:"), "{public}");
    let secret = fs::read_to_string(project.path("key")).unwrap();
    assert!(!public.contains(secret.trim()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(project.path("key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // An existing key is never overwritten.
    project.fails(&["registry", "key", "--output", "key"]);
    assert_eq!(fs::read_to_string(project.path("key")).unwrap(), secret);

    let output = project
        .command()
        .env("PQTY_REGISTRY_SIGNING_KEY", &secret)
        .args(["registry", "sign", "../registry"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let printed = [output.stdout, output.stderr].concat();
    let printed = String::from_utf8(printed).unwrap();
    assert!(printed.contains(public.trim()) && !printed.contains(secret.trim()));
    let index = fs::read(project.root.path().join("registry/registry.json")).unwrap();
    let index: Value = serde_json::from_slice(&index).unwrap();
    assert_eq!(index["schema"], "pqty.registry-signed/v1");
    // A directory of one's own is usable whether it is signed or not.
    project.ok(&["--registry", "../registry", "search", "venue"]);
}
