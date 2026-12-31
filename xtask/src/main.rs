//! Repository maintenance and TeX integration checks for pqty.

mod command;
mod registry;
mod set;
mod tex;
mod upstream;

use std::error::Error;
use std::io;
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() {
    if let Err(error) = run() {
        eprintln!("xtask: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    match arguments.as_slice() {
        [command] if command == "tex" => tex::verify_all(),
        [command, case] if command == "tex" && case == "common" => tex::verify_common(),
        [command, case] if command == "tex" && case == "convergence" => tex::verify_convergence(),
        [command, case, selected @ ..] if command == "tex" && case == "corpus" => {
            tex::verify_corpus(selected)
        }
        [command, case, selected @ ..] if command == "registry" && case == "arxiv" => {
            registry::verify_arxiv(selected)
        }
        [command, case] if command == "registry" && case == "upstream" => upstream::verify(),
        [command, selected @ ..] if command == "registry" => registry::verify(selected),
        [command, step, root, output] if command == "set" && step == "archive" => {
            set::archive(Path::new(root), Path::new(output))
        }
        [command, texlive, registry] if command == "set" => set::make(texlive, registry),
        _ => Err(message(
            "usage:\n  cargo xtask tex\n  cargo xtask tex common\n  cargo xtask tex convergence\n  cargo xtask tex corpus [CASE...]\n  cargo xtask registry [--changed-since REF] [--published DIR] [PAPER...]\n  cargo xtask registry arxiv [ID...]\n  cargo xtask registry upstream\n  cargo xtask set TEXLIVE-DATE REGISTRY-DATE\n  cargo xtask set archive ROOT FILE",
        )),
    }
}

fn message(text: impl Into<String>) -> Box<dyn Error> {
    Box::new(io::Error::other(text.into()))
}
