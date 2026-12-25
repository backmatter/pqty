//! Publish a small registry, then read, lock, and install from it.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256, Sha512};

use super::{make_test_tree_writable, temporary_test_root};
use crate::publish::{BuildReport, TexliveImport, build, check, sign};
use crate::registry::SigningKey;
use crate::store::ArtifactCache;
use crate::{
    Artifact, ArtifactFormat, LinkMode, LockFile, MemorySourceTree, PackageByteSource,
    PackageHistory, PackageRegistry as _, PackageRequest, PqtyError, RegistryClient, RegistryKind,
    RegistryLocation, ResolvedEnvironment, TlpdbIndex, VirtualPath, hydrate_lock,
    materialize_from_store, resolve, scan_source, validate_materialized_lock,
};

const SNAPSHOT: &str = "2026-07-26";

/// A registry source tree, its published output, and a seeded download cache.
struct Fixture {
    root: PathBuf,
    tlpdb: String,
}

impl Fixture {
    /// TeX Live ships `base` and `shared`; the registry adds `venue` in two
    /// versions, and `fork`, which replaces a TeX Live file on purpose.
    fn new(label: &str) -> Self {
        let root = temporary_test_root(label);
        fs::create_dir_all(root.join("source/packages")).unwrap();
        fs::write(
            root.join("source/registry.toml"),
            "id = \"fixture\"\n[texlive]\nsnapshot = \"2026-07-26\"\nsha256 = \"\"\n",
        )
        .unwrap();
        fs::write(
            root.join("source/reserved-names.txt"),
            "# CTAN names\nTaken_Name\n",
        )
        .unwrap();
        let mut fixture = Self {
            root,
            tlpdb: String::new(),
        };
        fixture.texlive(
            "base",
            "1.2 beta",
            &[("base.map", "% map\n"), ("base.sty", "% base\n")],
        );
        fixture.texlive("shared", "2.0", &[("shared.sty", "% original\n")]);
        fixture.community(
            "venue",
            "2025",
            "released = \"2025-05-01\"\n",
            &[("venue_2025.sty", "\\RequirePackage{base}\n")],
        );
        fixture.community(
            "venue",
            "2026",
            "released = \"2026-05-01\"\nredistributable = true\n",
            &[("venue_2026.sty", "\\RequirePackage{base}\n")],
        );
        fixture.community(
            "fork",
            "1",
            "released = \"2026-01-01\"\nreplaces = [\"shared.sty\"]\n",
            &[("shared.sty", "% fork\n")],
        );
        fixture
    }

    fn cache(&self) -> ArtifactCache {
        ArtifactCache::at(self.root.join("cache"))
    }

    fn output(&self) -> PathBuf {
        self.root.join("published")
    }

    fn texlive(&mut self, name: &str, version: &str, files: &[(&str, &str)]) {
        let mut tar = tar::Builder::new(Vec::new());
        for (file, text) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o644);
            tar.append_data(
                &mut header,
                format!("tex/latex/{name}/{file}"),
                text.as_bytes(),
            )
            .unwrap();
        }
        let mut bytes = Vec::new();
        lzma_rs::xz_compress(&mut tar.into_inner().unwrap().as_slice(), &mut bytes).unwrap();
        let checksum = hex::encode(Sha512::digest(&bytes));
        self.cache().seed(
            name,
            &artifact(
                ArtifactFormat::TarXz,
                format!("sha512:{checksum}"),
                bytes.len(),
            ),
            &bytes,
        );
        let (mut maps, mut runfiles) = (String::new(), String::new());
        for (file, _) in files {
            if Path::new(file)
                .extension()
                .is_some_and(|kind| kind == "map")
            {
                writeln!(maps, "execute addMap {file}").unwrap();
            }
            writeln!(runfiles, " RELOC/tex/latex/{name}/{file}").unwrap();
        }
        write!(
            self.tlpdb,
            "name {name}\ncategory Package\nrevision 7\nshortdesc The {name} package\ncatalogue-version {version}\ncatalogue-license lppl1.3c\ndepend {name}.x86_64-linux\nexecute AddFormat name={name}\n{maps}containersize {}\ncontainerchecksum {checksum}\nrunfiles size=1\n{runfiles}",
            bytes.len()
        )
        .unwrap();
        self.tlpdb.push('\n');
    }

    /// Add a release whose files arrive in one ZIP archive.
    fn community(&self, name: &str, version: &str, fields: &str, files: &[(&str, &str)]) {
        let bytes = zip_archive(files);
        let checksum = hex::encode(Sha256::digest(&bytes));
        self.cache().seed(
            name,
            &artifact(
                ArtifactFormat::Zip,
                format!("sha256:{checksum}"),
                bytes.len(),
            ),
            &bytes,
        );
        let members = files
            .iter()
            .map(|(file, _)| format!("\"kit/{file}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let license = if name == "unlicensed" {
            "unknown"
        } else {
            "MIT"
        };
        let directory = self.root.join("source/packages").join(name);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join(format!("{version}.toml")),
            format!(
                "version = \"{version}\"\ndescription = \"The {name} style\"\nlicense = \"{license}\"\n{fields}\n[[artifact]]\nurls = [\"https://example.invalid/{name}-{version}.zip\"]\nformat = \"zip\"\nsha256 = \"{checksum}\"\nsize = {}\nfiles = [{members}]\n",
                bytes.len()
            ),
        )
        .unwrap();
    }

    fn publish(&self, snapshot: &str) -> Result<BuildReport, PqtyError> {
        let index = TlpdbIndex::parse(&self.tlpdb, &self.root.join("tlpkg/texlive.tlpdb"));
        build(
            &self.root.join("source"),
            &self.output(),
            snapshot,
            &TexliveImport {
                index: &index,
                text: &self.tlpdb,
                base_url: "https://example.invalid/tlnet",
            },
            &self.cache(),
        )
    }

    fn client(&self) -> RegistryClient {
        client(&self.output().display().to_string(), &self.root, false).unwrap()
    }

    fn index(&self, packages: &[&str]) -> TlpdbIndex {
        self.client().load(None, &requests(packages)).unwrap()
    }

    fn lock(&self, source: &str, packages: &[&str]) -> LockFile {
        let index = self.index(packages);
        let mut lock = scan(source);
        resolve(&mut lock, &index);
        hydrate_lock(
            &mut lock,
            &index,
            &self.byte_source(),
            &self.root.join("store"),
        )
        .unwrap();
        lock
    }

    fn byte_source(&self) -> PackageByteSource {
        PackageByteSource::Artifacts {
            cache_dir: self.root.join("cache"),
            offline: true,
            allow_insecure: false,
        }
    }

    fn history(&self, name: &str) -> PackageHistory {
        self.client().history(name).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            make_test_tree_writable(&self.root);
            fs::remove_dir_all(&self.root).unwrap();
        }
    }
}

fn artifact(format: ArtifactFormat, checksum: String, size: usize) -> Artifact {
    Artifact {
        urls: vec!["https://example.invalid/artifact".to_string()],
        format,
        checksum,
        size: size as u64,
        members: BTreeMap::new(),
    }
}

fn zip_archive(files: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    // Uncompressed and marked as written on Unix, so that the golden digests
    // depend neither on a compressor nor on the system that runs the test.
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(zip::DateTime::default())
        .system(zip::System::Unix);
    for (file, text) in files {
        archive.start_file(format!("kit/{file}"), options).unwrap();
        archive.write_all(text.as_bytes()).unwrap();
    }
    archive.start_file("kit/unused.pdf", options).unwrap();
    archive.finish().unwrap().into_inner()
}

fn requests(packages: &[&str]) -> Vec<PackageRequest> {
    packages
        .iter()
        .map(|package| PackageRequest::parse(package).unwrap())
        .collect()
}

fn client(location: &str, root: &Path, offline: bool) -> Result<RegistryClient, PqtyError> {
    client_at(location, root, offline, NOW)
}

/// A client that trusts [`signer`] and whose clock says `now`.
fn client_at(
    location: &str,
    root: &Path,
    offline: bool,
    now: u64,
) -> Result<RegistryClient, PqtyError> {
    RegistryClient::with_cache(
        RegistryLocation::parse(location, true)?,
        &[signer().public()],
        &root.join("client"),
        offline,
        true,
        now,
    )
    .map(RegistryClient::without_retries)
}

const NOW: u64 = 1_800_000_000;
const DAY: u64 = 24 * 60 * 60;

fn signer() -> SigningKey {
    SigningKey::parse(&"1f".repeat(32)).unwrap()
}

fn scan(source: &str) -> LockFile {
    let mut tree = MemorySourceTree::default();
    tree.insert(VirtualPath::new("main.tex").unwrap(), source.as_bytes());
    scan_source(&tree, VirtualPath::new("main.tex").unwrap()).unwrap()
}

fn providers(lock: &LockFile) -> Vec<&str> {
    lock.closure
        .iter()
        .map(|package| package.provider.as_str())
        .collect()
}

fn message<T>(result: Result<T, PqtyError>) -> String {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn a_published_registry_locks_and_installs_with_the_golden_v2_protocol() {
    let fixture = Fixture::new("registry-golden");
    let report = fixture.publish(SNAPSHOT).unwrap();
    assert_eq!((report.packages, report.community), (4, 2));
    assert_eq!(report.warnings, Vec::<String>::new());
    assert_eq!(check(&fixture.output()).unwrap().digest, report.digest);

    let lock = fixture.lock("\\usepackage{venue_2026}\n", &["venue"]);
    validate_materialized_lock(&lock).unwrap();
    // The style loads `base`, which TeX Live supplies without being selected.
    assert_eq!(providers(&lock), ["base", "venue"]);
    assert_eq!(lock.registries[0].kind, RegistryKind::Pqty);

    let texmf = fixture.root.join("texmf");
    materialize_from_store(&lock, &fixture.root.join("store"), &texmf, LinkMode::Copy).unwrap();
    assert_eq!(
        fs::read_to_string(texmf.join("tex/latex/venue/venue_2026.sty")).unwrap(),
        "\\RequirePackage{base}\n"
    );
    assert_eq!(
        fs::read_to_string(texmf.join("tex/latex/base/base.sty")).unwrap(),
        "% base\n"
    );

    // The registry lives in a temporary directory; give it a fixed address.
    let lock: LockFile = serde_json::from_str(
        &serde_json::to_string(&lock)
            .unwrap()
            .replace(&lock.registries[0].url, "https://registry.example"),
    )
    .unwrap();
    let environment = ResolvedEnvironment::from_lock(&lock).unwrap();
    for (actual, schema, golden) in [
        (
            serde_json::to_value(&lock).unwrap(),
            include_str!("../../schemas/pqty.lock.v2.schema.json"),
            include_str!("../../tests/golden/v2/lock-exact.json"),
        ),
        (
            serde_json::to_value(&environment).unwrap(),
            include_str!("../../schemas/pqty.env.v2.schema.json"),
            include_str!("../../tests/golden/v2/environment.json"),
        ),
    ] {
        validate(schema, &actual);
        let mut golden: serde_json::Value = serde_json::from_str(golden).unwrap();
        if let Some(producer) = actual.get("generated_with") {
            golden["generated_with"] = producer.clone();
        }
        let printed = serde_json::to_string_pretty(&actual).unwrap();
        assert_eq!(actual, golden, "{printed}");
    }
}

fn validate(schema: &str, value: &serde_json::Value) {
    let schema: serde_json::Value = serde_json::from_str(schema).unwrap();
    jsonschema::draft202012::meta::validate(&schema).unwrap();
    jsonschema::draft202012::validate(&schema, value).unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn published_documents_match_their_schemas() {
    let fixture = Fixture::new("registry-schemas");
    fixture.publish(SNAPSHOT).unwrap();
    let read = |path: &str| fs::read(fixture.output().join(path)).unwrap();
    let root: serde_json::Value = serde_json::from_slice(&read("registry.json")).unwrap();
    validate(
        include_str!("../../schemas/pqty.registry-root.schema.json"),
        &root,
    );
    sign(&fixture.output(), &signer(), NOW).unwrap();
    let signed: serde_json::Value = serde_json::from_slice(&read("registry.json")).unwrap();
    validate(
        include_str!("../../schemas/pqty.registry-signed.schema.json"),
        &signed,
    );
    let text: serde_json::Value = serde_json::from_str(signed["signed"].as_str().unwrap()).unwrap();
    validate(
        include_str!("../../schemas/pqty.registry-root.schema.json"),
        &text,
    );
    let mut snapshot = Vec::new();
    flate2::read::GzDecoder::new(read("snapshots/2026-07-26.json.gz").as_slice())
        .read_to_end(&mut snapshot)
        .unwrap();
    let snapshot: serde_json::Value = serde_json::from_slice(&snapshot).unwrap();
    validate(
        include_str!("../../schemas/pqty.registry-snapshot.schema.json"),
        &snapshot,
    );
    let base = &snapshot["packages"]["base"];
    assert_eq!(base["version"], "1.2-beta");
    assert_eq!(base["license"], "lppl1.3c");
    // Formats belong to engines, and binary dependencies are not packages.
    assert_eq!(base["actions"], serde_json::json!(["addMap base.map"]));
    assert!(base.get("dependencies").is_none());
    for name in ["base", "venue", "fork"] {
        validate(
            include_str!("../../schemas/pqty.registry-package.schema.json"),
            &serde_json::from_slice(&read(&format!("packages/{name}.json"))).unwrap(),
        );
    }
    let urls = &snapshot["packages"]["venue"]["artifacts"][0]["urls"];
    let mirrored = urls[1].as_str().unwrap();
    assert!(fixture.output().join(mirrored).is_file(), "{mirrored}");
    // `fork` states no licence that allows a copy, so it stays a link.
    assert_eq!(
        snapshot["packages"]["fork"]["artifacts"][0]["urls"],
        serde_json::json!(["https://example.invalid/fork-1.zip"])
    );
}

#[test]
fn packages_from_outside_the_distribution_are_suggested_until_selected() {
    let fixture = Fixture::new("registry-consent");
    fixture.publish(SNAPSHOT).unwrap();

    let index = fixture.index(&[]);
    let mut lock = scan("\\usepackage{venue_2026}\\usepackage{shared}\n");
    resolve(&mut lock, &index);
    assert_eq!(providers(&lock), ["shared"]);
    assert_eq!(lock.unresolved[0].name, "venue_2026");
    assert_eq!(index.suggestions("venue_2026.sty"), ["venue"]);
    // Only an older release ships this file, so the suggestion names it.
    assert_eq!(index.suggestions("venue_2025.sty"), ["venue@2025"]);
    assert_eq!(index.suggestions("shared.sty"), [""; 0]);

    let lock = fixture.lock("\\usepackage{venue_2025}\n", &["venue@2025"]);
    assert_eq!(providers(&lock), ["base", "venue"]);
    assert_eq!(lock.selections[0].version, "2025");
    assert_eq!(lock.closure[1].version, "2025#1");

    // Only selecting the fork replaces the file TeX Live owns.
    let lock = fixture.lock("\\usepackage{shared}\n", &["fork"]);
    assert_eq!(providers(&lock), ["fork"]);

    for (package, expected) in [
        ("absent", "no package absent"),
        ("venue@2020", "no version 2020; available: 2026, 2025"),
    ] {
        let error = message(fixture.client().load(None, &requests(&[package])));
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn publishing_appends_and_never_changes_what_was_published() {
    let mut fixture = Fixture::new("registry-append");
    let first = fixture.publish(SNAPSHOT).unwrap();
    let again = fixture.publish(SNAPSHOT).unwrap();
    assert_eq!((again.digest, again.new_releases), (first.digest, 0));

    // Published releases stay publishable without their downloads.
    let downloads = fixture.root.join("cache");
    fs::rename(&downloads, fixture.root.join("elsewhere")).unwrap();
    assert!(fixture.publish("2026-07-27").unwrap().unchanged);
    fs::rename(fixture.root.join("elsewhere"), &downloads).unwrap();

    // The same author version with other content needs a new revision.
    let style = &[("venue_2026.sty", "% corrected\n")];
    fixture.community("venue", "2026", "released = \"2026-05-01\"\n", style);
    let error = message(fixture.publish("2026-07-27"));
    assert!(error.contains("add a file with `revision = 2`"), "{error}");
    let packages = fixture.root.join("source/packages/venue");
    let corrected = fs::read_to_string(packages.join("2026.toml")).unwrap();
    fixture.community(
        "venue",
        "2026",
        "released = \"2026-05-01\"\nredistributable = true\nwithdrawn = \"broken margins\"\n",
        &[("venue_2026.sty", "\\RequirePackage{base}\n")],
    );
    fs::write(
        packages.join("2026-2.toml"),
        format!("revision = 2\n{corrected}"),
    )
    .unwrap();
    let error = message(fixture.publish(SNAPSHOT));
    assert!(error.contains("publish a new date"), "{error}");
    fixture.publish("2026-07-27").unwrap();

    let history = fixture.history("venue");
    assert_eq!(history.releases.len(), 3);
    assert_eq!(history.withdrawn[&2], "broken margins");
    assert_eq!(history.current().unwrap().sequence, 3);
    let release = |snapshot| {
        let client = fixture.client();
        let document = client.open(Some(snapshot)).unwrap();
        let requested = PackageRequest::parse("venue@2026").unwrap();
        client.release(&document, &requested).unwrap().sequence
    };
    assert_eq!((release(SNAPSHOT), release("2026-07-27")), (2, 3));
    let document = fixture.client().open(None).unwrap();
    let withdrawn = &document.older["venue"][&2];
    assert_eq!(withdrawn.withdrawn.as_deref(), Some("broken margins"));

    // Another day without changes needs no snapshot.
    let report = fixture.publish("2026-07-30").unwrap();
    assert!(report.unchanged);
    assert_eq!(report.snapshot, "2026-07-27");
    assert!(message(fixture.client().open(Some("2026-07-30"))).contains("has no snapshot"));

    // A new TeX Live release joins the history; the old snapshot keeps the old.
    fixture.tlpdb.clear();
    fixture.texlive("base", "1.3", &[("base.sty", "% newer\n")]);
    fixture.texlive("shared", "2.0", &[("shared.sty", "% original\n")]);
    fixture.publish("2026-08-01").unwrap();
    let versions = |snapshot| {
        let document = fixture.client().open(Some(snapshot)).unwrap();
        document.packages["base"].label()
    };
    assert_eq!(versions(SNAPSHOT), "1.2-beta#1");
    assert_eq!(versions("2026-08-01"), "1.3#2");
    assert_eq!(fixture.history("shared").releases.len(), 1);
    check(&fixture.output()).unwrap();
    let error = message(fixture.publish("2026-07-28"));
    assert!(error.contains("older than the published"), "{error}");
}

#[test]
fn an_older_version_added_or_corrected_late_does_not_become_the_default() {
    let fixture = Fixture::new("registry-late");
    fixture.publish(SNAPSHOT).unwrap();
    fixture.community(
        "venue",
        "2024",
        "released = \"2024-05-01\"\n",
        &[("venue_2024.sty", "% late\n")],
    );
    let path = fixture.root.join("source/packages/venue/2025.toml");
    let original = fs::read_to_string(&path).unwrap();
    fixture.community(
        "venue",
        "2025",
        "released = \"2025-05-01\"\n",
        &[("venue_2025.sty", "% corrected\n")],
    );
    let corrected = fs::read_to_string(&path).unwrap();
    fs::write(&path, original).unwrap();
    fs::write(
        path.with_file_name("2025-2.toml"),
        format!("revision = 2\n{corrected}"),
    )
    .unwrap();
    fixture.publish("2026-07-27").unwrap();
    check(&fixture.output()).unwrap();

    let client = fixture.client();
    let document = client.open(None).unwrap();
    let selected = |request| {
        let request = PackageRequest::parse(request).unwrap();
        client.release(&document, &request).unwrap().label()
    };
    assert_eq!(selected("venue"), "2026#2");
    assert_eq!(selected("venue@2024"), "2024#3");
    assert_eq!(selected("venue@2025"), "2025#4");
    assert_eq!(document.suppliers("venue_2024.sty"), ["venue@2024"]);
}

#[test]
fn a_package_that_texlive_dropped_leaves_new_snapshots_only() {
    let mut fixture = Fixture::new("registry-dropped");
    fixture.publish(SNAPSHOT).unwrap();
    // `base` moved into another package, as l3backend did into l3kernel.
    fixture.tlpdb.clear();
    fixture.texlive("kernel", "3", &[("base.sty", "% moved\n")]);
    fixture.texlive("shared", "2.0", &[("shared.sty", "% original\n")]);
    fixture.publish("2026-08-01").unwrap();
    check(&fixture.output()).unwrap();

    let owner = |snapshot| {
        let index = fixture.client().load(Some(snapshot), &[]).unwrap();
        let mut lock = scan("\\usepackage{base}\n");
        resolve(&mut lock, &index);
        providers(&lock).join(" ")
    };
    assert_eq!(owner(SNAPSHOT), "base");
    assert_eq!(owner("2026-08-01"), "kernel");
    let newest = fixture.client().open(None).unwrap();
    assert!(!newest.packages.contains_key("base"));
    assert!(newest.packages.contains_key("venue"));
    assert_eq!(fixture.history("base").releases.len(), 1);

    fixture.tlpdb = fixture.tlpdb.replace("shortdesc", "comment");
    let error = message(fixture.publish("2026-08-02"));
    assert!(error.contains("no package descriptions"), "{error}");
}

#[test]
fn an_interrupted_build_can_be_repeated() {
    let fixture = Fixture::new("registry-interrupted");
    let packages = fixture.output().join("packages");
    fs::create_dir_all(&packages).unwrap();
    fs::write(packages.join(".base.json.pqty-write-1"), b"{").unwrap();
    fixture.publish(SNAPSHOT).unwrap();
    fs::remove_file(fixture.output().join("registry.json")).unwrap();
    assert_eq!(fixture.publish(SNAPSHOT).unwrap().new_releases, 0);
}

#[test]
fn publishing_protects_names_and_files_that_belong_to_others() {
    let released = "released = \"2026-01-01\"\n";
    for (name, fields, file, expected) in [
        (
            "base",
            released,
            "own.sty",
            "reserved for the CTAN package base",
        ),
        (
            "taken-name",
            released,
            "own.sty",
            "reserved for the CTAN package Taken_Name",
        ),
        ("Upper", released, "own.sty", "must use lowercase letters"),
        (
            "other",
            released,
            "shared.sty",
            "ships shared.sty, which belongs to shared",
        ),
        (
            "other",
            released,
            "venue_2026.sty",
            "ships venue_2026.sty, which belongs to venue",
        ),
        (
            "other",
            released,
            "tool.exe",
            "must say where kit/tool.exe is installed",
        ),
        ("other", "released = 1\n", "own.sty", "invalid type"),
        (
            "unlicensed",
            "released = \"2026-01-01\"\nredistributable = true\n",
            "own.sty",
            "cannot be `redistributable` while its license is unknown",
        ),
    ] {
        let fixture = Fixture::new("registry-ownership");
        // Published in name order, so `other` comes before `venue`.
        let name = if file == "venue_2026.sty" {
            "zzz"
        } else {
            name
        };
        fixture.community(name, "1", fields, &[(file, "% style\n")]);
        let error = message(fixture.publish(SNAPSHOT));
        assert!(error.contains(expected), "{error}");
        assert!(!fixture.output().join("registry.json").exists());
    }
}

#[test]
fn unprovided_requests_are_reported_to_the_maintainer() {
    let fixture = Fixture::new("registry-missing");
    fixture.community(
        "other",
        "1",
        "released = \"2026-01-01\"\n",
        &[("other.sty", "\\RequirePackage{nowhere}\n")],
    );
    assert_eq!(
        fixture.publish(SNAPSHOT).unwrap().warnings,
        ["other 1: other.sty loads nowhere.sty, which no package provides"]
    );
}

#[test]
fn libraries_and_fonts_are_found_by_name_and_missing_fonts_are_reported() {
    let mut fixture = Fixture::new("registry-requests");
    fixture.texlive(
        "tcolorbox",
        "6",
        &[
            ("tcolorbox.sty", "\\tcbset{}\n"),
            ("tcbskins.code.tex", "\\RequirePackage{fill.image}\n"),
        ],
    );
    fixture.texlive("fill", "1", &[("fill.image.sty", "% image\n")]);
    fixture.texlive("sans", "1", &[("SourceSans3-Light.otf", "font")]);
    fixture.texlive("serif", "1", &[("Serif-Regular.otf", "font")]);
    fixture.community(
        "resume",
        "1",
        "released = \"2026-01-01\"\n",
        &[(
            "resume.cls",
            "\\RequirePackage[skins]{tcolorbox}\n\\setmainfont{Source Sans 3}[UprightFont=*-Light]\n\\setsansfont{Office Sans}\n",
        )],
    );
    fixture.publish(SNAPSHOT).unwrap();

    // The class asks for the library and the font.
    let lock = fixture.lock("\\documentclass{resume}\n", &["resume"]);
    assert_eq!(providers(&lock), ["fill", "resume", "sans", "tcolorbox"]);

    // So can the document. Only its own missing font has a place in the lock.
    let lock = fixture.lock(
        "\\usepackage{tcolorbox}\\tcbuselibrary{skins}\n\\setmainfont{Serif}\n\\setsansfont{Absent Sans}\n",
        &[],
    );
    assert_eq!(providers(&lock), ["fill", "serif", "tcolorbox"]);
    assert_eq!(lock.unresolved.len(), 1);
    assert_eq!(lock.unresolved[0].kind, "font");
    assert_eq!(lock.unresolved[0].name, "Absent Sans");
    assert_eq!(lock.unresolved[0].source.line, 3);
    validate_materialized_lock(&lock).unwrap();
    validate(
        include_str!("../../schemas/pqty.lock.v2.schema.json"),
        &serde_json::to_value(&lock).unwrap(),
    );
}

/// Serve a directory over loopback HTTP until the listener is dropped.
fn serve(directory: PathBuf) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut request = [0_u8; 4096];
            let length = socket.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..length]).into_owned();
            let path = request.split_whitespace().nth(1).unwrap_or("/");
            let (status, body) = match fs::read(directory.join(path.trim_start_matches('/'))) {
                Ok(body) => ("200 OK", body),
                Err(_) => ("404 Not Found", Vec::new()),
            };
            let _ = write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(&body);
        }
    });
    format!("http://{address}")
}

#[test]
fn a_hosted_registry_is_cached_and_may_not_change_what_it_published() {
    let fixture = Fixture::new("registry-http");
    fixture.publish(SNAPSHOT).unwrap();
    let path = fixture.output().join("registry.json");
    let unsigned = fs::read_to_string(&path).unwrap();
    sign(&fixture.output(), &signer(), NOW).unwrap();
    let url = serve(fixture.output());
    let online = client(&url, &fixture.root, false).unwrap();
    let selected = requests(&["venue@2025"]);
    let error = message(
        client(&url, &fixture.root, true)
            .unwrap()
            .load(Some(SNAPSHOT), &selected),
    );
    assert!(error.contains("offline mode requires"), "{error}");
    let index = online.load(Some("latest"), &selected).unwrap();
    let mut lock = scan("\\usepackage{venue_2025}\n");
    resolve(&mut lock, &index);

    // Everything a lock needs is now cached.
    let offline = client(&url, &fixture.root, true).unwrap();
    offline
        .load_locked(None, &lock.registries[0], &lock.selections)
        .unwrap();
    offline.load(Some(SNAPSHOT), &selected).unwrap();

    // A release that differs from the locked record is refused.
    let path = fixture.output().join("packages/venue.json");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        original.replace("The venue style", "Another venue style"),
    )
    .unwrap();
    // The genuine record is cached, so its host is not asked again.
    online
        .load_locked(None, &lock.registries[0], &lock.selections)
        .unwrap();
    let fresh = client(&url, &fixture.root.join("unaware"), false).unwrap();
    let error = message(fresh.load_locked(None, &lock.registries[0], &lock.selections));
    assert!(
        error.contains("changed the published release venue@2025"),
        "{error}"
    );
    fs::write(&path, &original).unwrap();

    // So is a snapshot whose recorded identity moved, whoever signed that.
    let path = fixture.output().join("registry.json");
    let digest = unsigned.split("sha256:").nth(1).unwrap()[..64].to_string();
    fs::write(&path, unsigned.replace(&digest, &"0".repeat(64))).unwrap();
    sign(&fixture.output(), &signer(), NOW + 1).unwrap();
    let error = message(online.load(None, &[]));
    assert!(
        error.contains("changed the published snapshot 2026-07-26"),
        "{error}"
    );
    let fresh = client(&url, &fixture.root.join("fresh"), false).unwrap();
    let error = message(fresh.load(None, &[]));
    assert!(error.contains("checksum mismatch"), "{error}");
}

#[test]
fn tampered_unsigned_and_outdated_indexes_are_refused() {
    let fixture = Fixture::new("registry-trust");
    fixture.publish(SNAPSHOT).unwrap();
    let path = fixture.output().join("registry.json");
    let unsigned = fs::read_to_string(&path).unwrap();
    let url = serve(fixture.output());
    let fresh = |name: &str, now| {
        client_at(&url, &fixture.root.join(name), false, now)
            .unwrap()
            .load(None, &requests(&["venue"]))
    };

    let error = message(fresh("unsigned", NOW));
    assert!(error.contains("is not signed"), "{error}");

    let stranger = SigningKey::parse(&"2e".repeat(32)).unwrap();
    sign(&fixture.output(), &stranger, NOW).unwrap();
    let error = message(fresh("stranger", NOW));
    assert!(error.contains("no valid signature"), "{error}");

    sign(&fixture.output(), &signer(), NOW).unwrap();
    let first = fs::read_to_string(&path).unwrap();
    fresh("client", NOW).unwrap();
    fs::write(&path, first.replace(SNAPSHOT, "2026-07-27")).unwrap();
    let error = message(fresh("tampered", NOW));
    assert!(error.contains("no valid signature"), "{error}");

    // A host that keeps serving a genuine index cannot do so forever.
    fs::write(&path, &first).unwrap();
    fresh("day-59", NOW + 59 * DAY).unwrap();
    let error = message(fresh("day-61", NOW + 61 * DAY));
    assert!(
        error.contains("is outdated: it expired 1 day(s) ago"),
        "{error}"
    );

    // Nor can it go back to one that is older than what a client has seen.
    fs::write(&path, &unsigned).unwrap();
    fixture.community(
        "venue",
        "2027",
        "released = \"2027-05-01\"\n",
        &[("venue_2027.sty", "% new\n")],
    );
    fixture.publish("2026-08-26").unwrap();
    sign(&fixture.output(), &signer(), NOW + DAY).unwrap();
    let load = |now, offline, snapshot| {
        client_at(&url, &fixture.root.join("seen"), offline, now)
            .unwrap()
            .load(snapshot, &requests(&["venue"]))
    };
    let index = load(NOW + DAY, false, None).unwrap();
    fs::write(&path, &first).unwrap();
    let rolled_back = load(NOW + DAY, false, None).unwrap();
    assert_eq!(rolled_back.selections()[0].version, "2027");

    // When the host is gone, the cached index serves until it expires. A lock,
    // and a snapshot the project names, need no index at all.
    fs::remove_file(&path).unwrap();
    load(NOW + 30 * DAY, false, None).unwrap();
    let error = message(load(NOW + 90 * DAY, false, None));
    assert!(error.contains("404"), "{error}");
    load(NOW + 90 * DAY, true, None).unwrap();
    load(NOW + 90 * DAY, false, Some("2026-08-26")).unwrap();
    client_at(&url, &fixture.root.join("seen"), false, NOW + 900 * DAY)
        .unwrap()
        .load_locked(None, &index.registry(), index.selections())
        .unwrap();
}

#[test]
fn registry_packages_can_join_a_texlive_database() {
    let mut fixture = Fixture::new("registry-layered");
    fixture.publish(SNAPSHOT).unwrap();
    // The project's database is newer than the one the snapshot imported.
    fixture.tlpdb.clear();
    fixture.texlive("base", "1.3", &[("base.sty", "% newer\n")]);
    fixture.texlive("shared", "2.0", &[("shared.sty", "% original\n")]);
    let texlive = || {
        let mut index = TlpdbIndex::parse(&fixture.tlpdb, Path::new("texlive.tlpdb"));
        index.origin = Some("https://texlive.example/tlnet".into());
        index
    };
    let load = |packages: &[&str]| {
        fixture
            .client()
            .load_over(texlive(), None, &requests(packages))
    };

    let index = load(&["venue@2025"]).unwrap();
    let mut lock = scan("\\usepackage{venue_2025,shared}\n");
    resolve(&mut lock, &index);
    let source = PackageByteSource::Layered {
        texlive: Box::new(PackageByteSource::Remote {
            base_url: "https://texlive.example/tlnet".into(),
            cache_dir: fixture.root.join("cache"),
            offline: true,
            allow_insecure: false,
        }),
        artifacts: Box::new(fixture.byte_source()),
    };
    hydrate_lock(&mut lock, &index, &source, &fixture.root.join("store")).unwrap();
    validate_materialized_lock(&lock).unwrap();
    validate(
        include_str!("../../schemas/pqty.lock.v2.schema.json"),
        &serde_json::to_value(&lock).unwrap(),
    );
    validate(
        include_str!("../../schemas/pqty.env.v2.schema.json"),
        &serde_json::to_value(ResolvedEnvironment::from_lock(&lock).unwrap()).unwrap(),
    );
    let origins = lock
        .closure
        .iter()
        .map(|entry| {
            let registry = entry.source.registry.as_deref().unwrap();
            (entry.provider.as_str(), registry, entry.version.as_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        origins,
        [
            ("base", "tlnet", "tlrev:7"),
            ("shared", "tlnet", "tlrev:7"),
            ("venue", "fixture", "2025#1"),
        ]
    );
    assert_eq!(lock.registries.len(), 2);
    let texmf = fixture.root.join("texmf");
    let store = fixture.root.join("store");
    materialize_from_store(&lock, &store, &texmf, LinkMode::Copy).unwrap();
    assert_eq!(
        fs::read_to_string(texmf.join("tex/latex/base/base.sty")).unwrap(),
        "% newer\n"
    );

    // The lock alone finds the same packages again.
    let locked = fixture
        .client()
        .load_locked(Some(texlive()), &lock.registries[1], &lock.selections)
        .unwrap();
    assert_eq!(locked.registries(), lock.registries);
    let mut again = scan("\\usepackage{venue_2025,shared}\n");
    resolve(&mut again, &locked);
    assert_eq!(providers(&again), ["shared", "venue"]);

    // Selecting is still explicit, and still replaces files on purpose.
    let index = load(&[]).unwrap();
    assert_eq!(index.suggestions("venue_2026.sty"), ["venue"]);
    let mut lock = scan("\\usepackage{shared}\n");
    resolve(&mut lock, &load(&["fork"]).unwrap());
    assert_eq!(providers(&lock), ["fork"]);
    let error = message(load(&["base"]));
    assert!(error.contains("no package base"), "{error}");
}

#[test]
fn readers_ignore_new_fields_but_refuse_unknown_required_features() {
    let fixture = Fixture::new("registry-forward");
    fixture.publish(SNAPSHOT).unwrap();
    let path = fixture.output().join("packages/venue.json");
    let mut history: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    history["future"] = serde_json::json!({"anything": 1});
    history["releases"][0]["signatures"] = serde_json::json!(["example"]);
    fs::write(&path, history.to_string()).unwrap();
    let release = fixture.history("venue").releases[0].clone();
    assert_eq!(
        release.extensions["signatures"],
        serde_json::json!(["example"])
    );
    // An unknown field still counts towards the identity of a release.
    let mut plain = release.clone();
    plain.extensions.clear();
    assert_ne!(release.digest().unwrap(), plain.digest().unwrap());

    history["requires"] = serde_json::json!(["signatures"]);
    fs::write(&path, history.to_string()).unwrap();
    let error = message(fixture.client().history("venue"));
    assert!(error.contains("signatures"), "{error}");
}
