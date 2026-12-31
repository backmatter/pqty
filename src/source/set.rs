//! Requests that the package set of an engine answers.
use crate::LockFile;

/// Take the requests for all files outside of the project out of a scanned
/// lock, so that no registry has to answer them. The project's own files keep
/// their records.
pub(crate) fn leave_out_requests(lock: &mut LockFile) {
    let own = |path: &Option<String>| path.is_some();
    lock.document_class = lock
        .document_class
        .take()
        .filter(|class| own(&class.resolved_path));
    lock.loaded_classes
        .retain(|class| own(&class.resolved_path));
    lock.packages.retain(|package| own(&package.resolved_path));
    lock.bibliographies.retain(|one| own(&one.resolved_path));
    lock.inputs.retain(|input| own(&input.resolved_path));
    lock.graphics.retain(|graphic| own(&graphic.resolved_path));
    lock.unresolved.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySourceTree, VirtualPath, scan_source};

    #[test]
    fn only_records_of_the_project_stay() {
        let main = VirtualPath::new("main.tex").unwrap();
        let mut source = MemorySourceTree::default();
        source.insert(
            main.clone(),
            br"\documentclass{article}\usepackage{graphicx,local,rare}\setmainfont{Lato}
\input{part}\input{none}\includegraphics{example-image}\bibliographystyle{plain}
\bibliography{own,other}",
        );
        for name in ["local.sty", "part.tex", "own.bib"] {
            source.insert(VirtualPath::new(name).unwrap(), b"");
        }
        let mut lock = scan_source(&source, main).unwrap();
        leave_out_requests(&mut lock);
        assert!(lock.document_class.is_none() && lock.unresolved.is_empty());
        assert_eq!(lock.packages.len(), 1);
        assert_eq!(lock.packages[0].name, "local");
        assert_eq!(lock.inputs.len(), 1);
        assert_eq!(lock.inputs[0].name, "part");
        assert_eq!(lock.bibliographies.len(), 1);
        assert_eq!(lock.bibliographies[0].name, "own");
        assert!(lock.graphics.is_empty());
        assert_eq!(lock.sources.len(), 2);
    }
}
