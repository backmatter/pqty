use std::fs;

use crate::{LockFile, TlpdbIndex, scan_commands, scan_project};

#[test]
fn ignores_commented_and_escaped() {
    // A commented \usepackage is not seen; an escaped \% is not a comment.
    let commands = scan_commands("\\usepackage{amsmath} % \\usepackage{ignored}\n");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].1.required, vec!["amsmath"]);
    let commands = scan_commands(r"\text{\%} \usepackage{keep}");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].1.required, vec!["keep"]);
}

#[test]
fn parses_packages_and_options() {
    let commands = scan_commands(r"\usepackage[utf8]{inputenc}\RequirePackage{amsmath,graphicx}");
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].1.name, "usepackage");
    assert_eq!(commands[0].1.options, vec!["utf8"]);
    assert_eq!(commands[0].1.required, vec!["inputenc"]);
    assert_eq!(commands[1].1.required, vec!["amsmath,graphicx"]);
}

#[test]
fn local_registry_indexes_only_installed_runfiles() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let tlpdb = root.join("tlpkg/texlive.tlpdb");
    fs::create_dir_all(tlpdb.parent().unwrap()).unwrap();
    let metadata = concat!(
        "name installed\n",
        "category Package\n",
        "revision 1\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/installed/installed.sty\n",
        "\n",
        "name absent\n",
        "category Package\n",
        "revision 2\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/absent/absent.sty\n",
    );
    fs::write(&tlpdb, metadata).unwrap();
    let installed = root.join("texmf-dist/tex/latex/installed/installed.sty");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::write(&installed, b"% installed").unwrap();
    let mut index = TlpdbIndex::load(&tlpdb).unwrap();
    let original_digest = index.metadata_digest().to_string();

    index.retain_installed_runfiles();

    assert_eq!(index.provider_of_file("installed.sty"), Some("installed"));
    assert_eq!(index.provider_of_file("absent.sty"), None);
    assert_ne!(index.metadata_digest(), original_digest);

    let optimized = TlpdbIndex::load_installed(&tlpdb).unwrap();
    assert_eq!(optimized.metadata_digest(), index.metadata_digest());
    assert_eq!(
        optimized.provider_of_file("installed.sty"),
        Some("installed")
    );
    assert_eq!(optimized.provider_of_file("absent.sty"), None);

    // Re-read the installed subset on each load: host package changes must
    // still invalidate the registry even when its tlpdb did not change.
    fs::remove_file(installed).unwrap();
    let removed = TlpdbIndex::load_installed(&tlpdb).unwrap();
    assert_eq!(removed.provider_of_file("installed.sty"), None);
    assert_ne!(removed.metadata_digest(), optimized.metadata_digest());
    let newly_installed = root.join("texmf-dist/tex/latex/absent/absent.sty");
    fs::create_dir_all(newly_installed.parent().unwrap()).unwrap();
    fs::write(&newly_installed, b"% newly installed").unwrap();
    let added = TlpdbIndex::load_installed(&tlpdb).unwrap();
    assert_eq!(added.provider_of_file("absent.sty"), Some("absent"));
    assert_ne!(added.metadata_digest(), removed.metadata_digest());
}

#[test]
fn parses_bare_input_argument() {
    let commands = scan_commands(r"\input sections/intro");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].1.name, "input");
    assert_eq!(commands[0].1.required, vec!["sections/intro"]);
}

#[test]
fn parses_multiline_usepackage_with_line_numbers() {
    // Arguments split across lines, with a comment in the gap.
    let text = "\\documentclass{article}\n\\usepackage[\n  colorlinks\n]% opt\n{hyperref}\n";
    let commands = scan_commands(text);
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[1].1.name, "usepackage");
    assert_eq!(commands[1].1.options, vec!["colorlinks"]);
    assert_eq!(commands[1].1.required, vec!["hyperref"]);
    assert_eq!(commands[1].0, 2, "line of the \\usepackage backslash");
}

#[test]
fn skips_verbatim_and_verb() {
    let text = "\\begin{verbatim}\n\\usepackage{nope}\n\\end{verbatim}\n\
\\verb|\\usepackage{alsonope}|\n\\usepackage{real}\n";
    let commands = scan_commands(text);
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].1.required, vec!["real"]);
}

#[test]
fn finds_nested_command_in_unknown_arg() {
    // \input inside an unknown command's braces must still be discovered.
    let commands = scan_commands(r"\textbf{\input{nested}}");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].1.name, "input");
    assert_eq!(commands[0].1.required, vec!["nested"]);
}

#[test]
fn finds_commands_in_the_branches_of_a_file_check() {
    let text = "\\IfFileExists{upquote.sty}{%\n  \\usepackage{upquote}}{\\usepackage{textcomp}}\n\
\\InputIfFileExists{local.cfg}{}{\\input{default.cfg}}";
    let commands = scan_commands(text);
    assert_eq!(
        commands
            .iter()
            .map(|(line, command)| (*line, command.required.join(" ")))
            .collect::<Vec<_>>(),
        [
            (1, "upquote.sty".to_string()),
            (2, "upquote".to_string()),
            (2, "textcomp".to_string()),
            (3, "local.cfg".to_string()),
            (3, "default.cfg".to_string()),
        ]
    );
}

#[test]
fn a_bare_begin_does_not_take_a_later_group_as_its_argument() {
    let commands = scan_commands("\\let\\oldbegin\\begin\n\\RequirePackage{foo}");
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert_eq!(commands[0].1.required, ["foo"]);
}

#[test]
fn argument_scan_stops_at_blank_line() {
    // A blank line between command and brace means no argument is taken.
    let commands = scan_commands("\\usepackage\n\n{toolate}");
    assert_eq!(commands.len(), 1);
    assert!(
        commands[0].1.required.is_empty(),
        "{:?}",
        commands[0].1.required
    );
    let commands = scan_commands("\\input\n\ntoolate");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].1.required, [""; 0]);
}

#[test]
fn short_verbatim_delimiters_skip_examples_and_can_be_deleted() {
    let text = r"\usepackage{shortvrb}
{\MakeShortVerb*{\|}}
\MakeShortVerb{\+}
|\usepackage[|option|]{|\thestyle|}|
+\input{not-a-file}+
\DeleteShortVerb{\|}
|\usepackage{real}|
\DeleteShortVerb{\+}
+\input{real-input}+
\MakeShortVerb{\%}
%\usepackage{hidden}%
\DeleteShortVerb{\%}
% \usepackage{commented}
\usepackage{last}";
    let commands = scan_commands(text);
    assert_eq!(
        commands
            .iter()
            .map(|(line, command)| (*line, command.required[0].as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "shortvrb"),
            (7, "real"),
            (9, "real-input"),
            (14, "last")
        ]
    );
}

#[test]
fn short_verbatim_does_not_cross_lines_or_interpret_verbatim_definitions() {
    let text = r"\verb|\MakeShortVerb{\+}|
+\usepackage{real}+
\begin{verbatim}
\MakeShortVerb{\|}
\end{verbatim}
|\usepackage{also-real}|
\MakeShortVerb{\|}
|unfinished
\usepackage{after-newline}";
    let commands = scan_commands(text);
    assert_eq!(
        commands
            .iter()
            .map(|(_, command)| command.required[0].as_str())
            .collect::<Vec<_>>(),
        ["real", "also-real", "after-newline"]
    );
}

#[test]
fn beamer_themes_are_packages_only_in_beamer_documents() {
    let scan = |files: &[(&str, &str)]| {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        for (path, contents) in files {
            fs::write(root.join(path), contents).unwrap();
        }
        scan_project(root.join("main.tex")).unwrap()
    };
    let names = |lock: &LockFile| {
        lock.packages
            .iter()
            .map(|package| package.name.clone())
            .collect::<Vec<_>>()
    };
    let body = "\\usetheme[sectionpage=none]{metropolis}\\usecolortheme{seahorse,rose}";

    // A wrapper class is only known to load Beamer after the theme was read,
    // and a local theme is project source with dependencies of its own.
    let lock = scan(&[
        (
            "main.tex",
            &format!("\\documentclass{{talk}}{body}\\usetheme{{local}}"),
        ),
        ("talk.cls", "\\LoadClass{beamer}"),
        (
            "beamerthemelocal.sty",
            "\\RequirePackage{tikz}\\usefonttheme{serif}",
        ),
    ]);
    assert_eq!(
        names(&lock),
        [
            "beamercolorthemerose",
            "beamercolorthemeseahorse",
            "beamerfontthemeserif",
            "beamerthemelocal",
            "beamerthememetropolis",
            "tikz",
        ]
    );
    assert_eq!(lock.packages[4].options, ["sectionpage=none"]);
    assert_eq!(
        lock.packages[3].resolved_path.as_deref(),
        Some("beamerthemelocal.sty")
    );

    // tikzposter defines an unrelated \usetheme.
    let lock = scan(&[("main.tex", &format!("\\documentclass{{tikzposter}}{body}"))]);
    assert_eq!(names(&lock), [""; 0]);
}
