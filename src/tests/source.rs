use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::{
    BibliographyKind, LinkMode, MemorySourceTree, TlpdbIndex, VirtualPath, install_locked,
    read_lock, resolve, scan_project_at, scan_project_at_with_roots, scan_source,
};

#[test]
fn installs_the_golden_exact_lock_from_a_preseeded_store() {
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/v1");
    let lock = read_lock(&fixture_root.join("lock-exact.json")).unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let store = root.join("store");
    let out = root.join("texmf");
    let bytes = include_bytes!("../../tests/golden/v1/foo.sty");
    let file_digest = hex::encode(Sha256::digest(bytes));
    assert_eq!(
        file_digest,
        "69a2f5707973bb45fa187858c521bcb30d9ebd84cb2d511b4df66d8ef7ec89c4"
    );
    super::store::single_file_store(&store, bytes);

    install_locked(&lock, &store, &out, LinkMode::Copy).unwrap();
    let installed = out.join("tex/latex/foo/foo.sty");
    assert_eq!(fs::read(&installed).unwrap(), bytes);
    assert!(fs::metadata(installed).unwrap().permissions().readonly());
}

#[test]
fn scans_an_editor_snapshot_without_a_filesystem() {
    let mut source = MemorySourceTree::default();
    source.insert(
        VirtualPath::new("main.tex").unwrap(),
        br"\documentclass{article}
\input{sections/intro}
",
    );
    source.insert(
        VirtualPath::new("sections/intro.tex").unwrap(),
        br"\usepackage{graphicx}",
    );

    let lock = scan_source(&source, VirtualPath::new("main.tex").unwrap()).unwrap();
    assert_eq!(
        lock.sources
            .iter()
            .map(|record| record.path.as_str())
            .collect::<Vec<_>>(),
        vec!["main.tex", "sections/intro.tex"]
    );
    assert_eq!(lock.packages.len(), 1);
    assert_eq!(lock.packages[0].name, "graphicx");
    assert_eq!(lock.packages[0].source.path, "sections/intro.tex");
    assert!(lock.unresolved.is_empty());
}

#[test]
fn a_dot_in_a_name_does_not_make_an_extension() {
    let main = VirtualPath::new("main.tex").unwrap();
    let mut source = MemorySourceTree::default();
    source.insert(
        main.clone(),
        br"\usepackage{my.style}\input{\root/part1.2}\includegraphics{fig.v2}
\input{guide1.2}\includegraphics{logo.v2}\input{exact.def}",
    );
    for path in [
        "my.style.sty",
        "part1.2.tex",
        "fig.v2.pdf",
        "exact.def",
        "exact.def.tex",
    ] {
        source.insert(VirtualPath::new(path).unwrap(), b"");
    }
    let mut lock = scan_source(&source, main).unwrap();
    assert_eq!(
        lock.packages[0].resolved_path.as_deref(),
        Some("my.style.sty")
    );
    assert_eq!(lock.inputs[0].resolved_path.as_deref(), Some("part1.2.tex"));
    assert_eq!(
        lock.graphics[0].resolved_path.as_deref(),
        Some("fig.v2.pdf")
    );
    // The name as it is written still comes first.
    assert_eq!(lock.inputs[2].resolved_path.as_deref(), Some("exact.def"));

    // The registry supplies the two that the project does not have.
    assert_eq!(lock.unresolved.len(), 2);
    let index = TlpdbIndex::parse(
        "name demo\ncategory Package\nrunfiles size=1\n RELOC/tex/latex/demo/guide1.2.tex\n RELOC/tex/latex/demo/logo.v2.pdf\n",
        Path::new("tlpkg/texlive.tlpdb"),
    );
    resolve(&mut lock, &index);
    assert!(lock.unresolved.is_empty(), "{:?}", lock.unresolved);
    assert_eq!(lock.closure[0].runtime_requests.len(), 2);
}

#[test]
fn nested_editor_entrypoint_can_include_within_project_root() {
    let mut source = MemorySourceTree::default();
    source.insert(
        VirtualPath::new("chapters/main.tex").unwrap(),
        br"\input{../shared/preamble}",
    );
    source.insert(
        VirtualPath::new("shared/preamble.tex").unwrap(),
        br"\usepackage{geometry}",
    );

    let lock = scan_source(&source, VirtualPath::new("chapters/main.tex").unwrap()).unwrap();
    assert_eq!(
        lock.inputs[0].resolved_path.as_deref(),
        Some("shared/preamble.tex")
    );
    assert_eq!(lock.packages[0].name, "geometry");
}

#[test]
fn explicit_filesystem_project_root_preserves_nested_lock_paths() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let entry = root.join("paper/main.tex");
    let shared = root.join("shared/preamble.tex");
    fs::create_dir_all(entry.parent().unwrap()).unwrap();
    fs::create_dir_all(shared.parent().unwrap()).unwrap();
    fs::write(
        &entry,
        b"\\input{../shared/preamble}\n\\documentclass{article}",
    )
    .unwrap();
    fs::write(&shared, b"\\usepackage{amsmath}").unwrap();

    let lock = scan_project_at(root, Path::new("paper/main.tex")).unwrap();

    assert_eq!(lock.root, "paper/main.tex");
    assert_eq!(
        lock.sources
            .iter()
            .map(|source| source.path.as_str())
            .collect::<Vec<_>>(),
        vec!["paper/main.tex", "shared/preamble.tex"]
    );
    assert_eq!(
        lock.inputs[0].resolved_path.as_deref(),
        Some("shared/preamble.tex")
    );
}

#[test]
fn explicit_input_roots_resolve_recursive_project_owned_styles() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    fs::create_dir_all(root.join("vendor/natbib/styles")).unwrap();
    fs::write(
        root.join("main.tex"),
        b"\\usepackage{natbib}\n\\bibliographystyle{natbib}\n",
    )
    .unwrap();
    fs::write(root.join("vendor/natbib/styles/natbib.bst"), b"ENTRY{}{}{}").unwrap();

    let lock = scan_project_at_with_roots(
        root,
        Path::new("main.tex"),
        &[PathBuf::from("vendor/natbib")],
    )
    .unwrap();

    assert_eq!(lock.packages[0].resolved_path, None);
    assert_eq!(
        lock.bibliographies[0].resolved_path.as_deref(),
        Some("vendor/natbib/styles/natbib.bst")
    );
    assert!(
        lock.sources
            .iter()
            .any(|source| source.path == "vendor/natbib/styles/natbib.bst")
    );
}

#[test]
fn leading_control_sequence_paths_resolve_confined_project_suffixes() {
    let mut source = MemorySourceTree::default();
    source.insert(
        VirtualPath::new("main.tex").unwrap(),
        br"\input{\projectroot/styles/local}
\bibliographystyle{\projectroot/bib/local}
",
    );
    source.insert(
        VirtualPath::new("styles/local.tex").unwrap(),
        br"\usepackage{xcolor}",
    );
    source.insert(VirtualPath::new("bib/local.bst").unwrap(), b"ENTRY{}{}{}");

    let lock = scan_source(&source, VirtualPath::new("main.tex").unwrap()).unwrap();

    assert_eq!(
        lock.inputs[0].resolved_path.as_deref(),
        Some("styles/local.tex")
    );
    assert_eq!(
        lock.bibliographies[0].resolved_path.as_deref(),
        Some("bib/local.bst")
    );
    assert_eq!(lock.packages[0].name, "xcolor");
    assert!(
        lock.unresolved
            .iter()
            .all(|item| !item.name.contains("projectroot"))
    );
}

#[test]
fn local_classes_and_styles_are_scanned_but_not_registry_resolved() {
    let mut source = MemorySourceTree::default();
    source.insert(
        VirtualPath::new("main.tex").unwrap(),
        br"\documentclass{commonarticle}
\usepackage{localstyle}
\bibliographystyle{localstyle}
",
    );
    source.insert(
        VirtualPath::new("commonarticle.cls").unwrap(),
        br"\LoadClass{article}
\RequirePackage{geometry}
",
    );
    source.insert(
        VirtualPath::new("localstyle.sty").unwrap(),
        br"\RequirePackage{xcolor}",
    );
    source.insert(VirtualPath::new("localstyle.bst").unwrap(), b"ENTRY{}{}{}");

    let mut lock = scan_source(&source, VirtualPath::new("main.tex").unwrap()).unwrap();
    assert_eq!(
        lock.document_class
            .as_ref()
            .and_then(|class| class.resolved_path.as_deref()),
        Some("commonarticle.cls")
    );
    assert_eq!(
        lock.packages
            .iter()
            .find(|package| package.name == "localstyle")
            .and_then(|package| package.resolved_path.as_deref()),
        Some("localstyle.sty")
    );
    assert_eq!(
        lock.bibliographies
            .iter()
            .find(|record| matches!(record.kind, BibliographyKind::BibliographyStyle))
            .and_then(|record| record.resolved_path.as_deref()),
        Some("localstyle.bst")
    );
    assert_eq!(
        lock.sources
            .iter()
            .map(|source| source.path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "commonarticle.cls",
            "localstyle.bst",
            "localstyle.sty",
            "main.tex"
        ]
    );

    let sample = concat!(
        "name latex\n",
        "revision 1\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/base/article.cls\n",
        "\n",
        "name geometry\n",
        "revision 1\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/geometry/geometry.sty\n",
        "\n",
        "name xcolor\n",
        "revision 1\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/xcolor/xcolor.sty\n",
    );
    let index = TlpdbIndex::parse(sample, Path::new("/usr/share/tlpkg/texlive.tlpdb"));
    resolve(&mut lock, &index);
    assert_eq!(
        lock.closure
            .iter()
            .map(|package| package.provider.as_str())
            .collect::<Vec<_>>(),
        vec!["geometry", "latex", "xcolor"]
    );
    assert!(lock.unresolved.is_empty());
}

#[test]
fn project_files_are_found_ignoring_ascii_case_after_an_exact_miss() {
    // arXiv 2302.13971 loads `\usepackage{ACL2023}` and ships `acl2023.sty`:
    // TeX Live's kpathsea finds it on a case-sensitive disk once an exact
    // search failed (`texmf_casefold_search`, on by default), and so does pqty.
    let mut source = MemorySourceTree::default();
    source.insert(
        VirtualPath::new("main.tex").unwrap(),
        br"\documentclass{article}
\usepackage{ACL2023}
\usepackage{Exact}
\input{Chapters/Intro}
\input{chapters/Outro}
",
    );
    source.insert(VirtualPath::new("acl2023.sty").unwrap(), b"");
    source.insert(VirtualPath::new("Exact.sty").unwrap(), b"");
    source.insert(VirtualPath::new("exact.sty").unwrap(), b"");
    source.insert(VirtualPath::new("Chapters/intro.tex").unwrap(), b"");
    source.insert(VirtualPath::new("Chapters/outro.tex").unwrap(), b"");

    let lock = scan_source(&source, VirtualPath::new("main.tex").unwrap()).unwrap();
    let resolved = |name: &str| {
        lock.packages
            .iter()
            .find(|package| package.name == name)
            .and_then(|package| package.resolved_path.clone())
    };
    assert_eq!(resolved("ACL2023").as_deref(), Some("acl2023.sty"));
    // An exact match still wins over a case variant.
    assert_eq!(resolved("Exact").as_deref(), Some("Exact.sty"));
    // Only the file name folds, as in kpathsea: the directory must match.
    let sources = lock
        .sources
        .iter()
        .map(|source| source.path.as_str())
        .collect::<Vec<_>>();
    assert!(sources.contains(&"Chapters/intro.tex"));
    assert!(!sources.contains(&"Chapters/outro.tex"));

    // The filesystem tree behaves the same.
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    fs::write(root.join("main.tex"), r"\usepackage{ACL2023}").unwrap();
    fs::write(root.join("acl2023.sty"), "").unwrap();
    let lock = scan_project_at(root, root.join("main.tex")).unwrap();
    // A case-insensitive disk (macOS, Windows) already finds it exactly, under
    // the requested spelling.
    let resolved = lock
        .packages
        .iter()
        .find(|package| package.name == "ACL2023")
        .and_then(|package| package.resolved_path.clone());
    assert!(resolved.is_some_and(|path| path.eq_ignore_ascii_case("acl2023.sty")));
}
