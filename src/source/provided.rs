//! Requests that an engine answers from the files it brings itself.
use std::collections::BTreeSet;
use std::path::Path;

use crate::source::requests::{font_key, is_font_file};
use crate::{BibliographyKind, InputKind, InputRecord, LockFile};

/// Take the requests for `provided` files out of a scanned lock, so that no
/// registry has to answer them. Files of the project keep their records.
pub(crate) fn omit_provided(lock: &mut LockFile, provided: &BTreeSet<String>) {
    let has = |name: &str, extension: &str| provided.contains(&format!("{name}.{extension}"));
    if lock
        .document_class
        .as_ref()
        .is_some_and(|class| class.resolved_path.is_none() && has(&class.name, "cls"))
    {
        lock.document_class = None;
    }
    lock.loaded_classes
        .retain(|class| class.resolved_path.is_some() || !has(&class.name, "cls"));
    lock.packages
        .retain(|package| package.resolved_path.is_some() || !has(&package.name, "sty"));
    lock.bibliographies.retain(|record| {
        record.resolved_path.is_some()
            || !matches!(record.kind, BibliographyKind::BibliographyStyle)
            || !has(&record.name, "bst")
    });
    let is_provided = |input: &InputRecord| {
        let name = input.name.trim();
        match input.kind {
            InputKind::Library => provided.contains(name),
            InputKind::Input => provided.contains(name) || has(name, "tex"),
            InputKind::Font => {
                let key = font_key(name);
                provided.iter().any(|file| is_font_file(file, &key))
            }
            InputKind::Include | InputKind::IncludeOnly => false,
        }
    };
    let unresolved = &mut lock.unresolved;
    lock.inputs.retain(|input| {
        let omit = input.resolved_path.is_none() && is_provided(input);
        if omit {
            unresolved.retain(|record| record.kind != "input" || record.name != input.name);
        }
        !omit
    });
    let formats = ["pdf", "png", "jpg", "jpeg", "mps"];
    lock.graphics.retain(|graphic| {
        let name = graphic.name.trim();
        let omit = graphic.resolved_path.is_none()
            && if Path::new(name).extension().is_some() {
                provided.contains(name)
            } else {
                formats.iter().any(|format| has(name, format))
            };
        if omit {
            unresolved.retain(|record| record.kind != "graphic" || record.name != graphic.name);
        }
        !omit
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySourceTree, VirtualPath, scan_source};

    #[test]
    fn the_lock_leaves_out_what_the_engine_brings() {
        let main = VirtualPath::new("main.tex").unwrap();
        let mut source = MemorySourceTree::default();
        source.insert(
            main.clone(),
            br"\documentclass{article}\usepackage{graphicx,local,rare}
\usepackage[skins]{tcolorbox}\setmainfont{Lato}\setsansfont{Rare}
\input{lipsum.ltd}\input{none}\includegraphics{example-image}\includegraphics{mine}
\bibliographystyle{plain}\bibliographystyle{rare}",
        );
        source.insert(VirtualPath::new("local.sty").unwrap(), b"");
        let provided = [
            "article.cls",
            "graphicx.sty",
            "local.sty",
            "tcolorbox.sty",
            "tcbskins.code.tex",
            "Lato-Regular.ttf",
            "lipsum.ltd.tex",
            "example-image.pdf",
            "plain.bst",
        ];
        let mut lock = scan_source(&source, main).unwrap();
        omit_provided(&mut lock, &provided.map(String::from).into());
        assert!(lock.document_class.is_none());
        let packages = lock.packages.iter().map(|package| package.name.as_str());
        assert_eq!(packages.collect::<Vec<_>>(), ["local", "rare"]);
        let inputs = lock.inputs.iter().map(|input| input.name.as_str());
        assert_eq!(inputs.collect::<Vec<_>>(), ["Rare", "none"]);
        assert_eq!(lock.graphics.len(), 1);
        assert_eq!(lock.bibliographies.len(), 1);
        let unresolved = lock.unresolved.iter().map(|record| record.name.as_str());
        assert_eq!(unresolved.collect::<Vec<_>>(), ["none", "mine"]);
    }
}
