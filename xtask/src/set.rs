//! Make the package set of a TeX Live date, and the one file that its release has.
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use pqty_set::Index;
use serde::Deserialize;

use crate::command::{capture, cargo, read_json, repo_root, require_tools, run};
use crate::{Result, message};

#[derive(Deserialize)]
struct Set {
    index: String,
}

/// Packs all packages of TeX Live and of the registry at these dates into
/// `target/sets`. What an earlier run has downloaded is used again.
pub(crate) fn make(texlive: &str, registry: &str) -> Result<()> {
    require_tools(&["tar", "zstd", "sha256sum"])?;
    let repo = repo_root()?;
    let sets = repo.join("target/sets");
    let root = sets.join(texlive);
    run(cargo()
        .current_dir(&repo)
        .args(["run", "--quiet", "--locked", "--release", "--bin", "pqty"])
        .args(["--", "--no-config", "--snapshot", registry])
        .args(["set", "--remote", texlive, "--store"])
        .arg(sets.join("store"))
        .arg("--output")
        .arg(&root))?;
    archive(&root, &sets.join(format!("set-{texlive}.tar.zst")))
}

/// Writes a set as one file. The same set always gives the same bytes, with the
/// same version of zstd.
pub(crate) fn archive(root: &Path, output: &Path) -> Result<()> {
    let set: Set = read_json(&root.join("set.json"))?;
    let name = (set.index.strip_prefix("sha256:")).ok_or_else(|| message("no SHA-256 of a set"))?;
    let index = fs::read(root.join("files").join(name))?;
    let index = Index::new(&index)
        .filter(Index::is_sound)
        .ok_or_else(|| message("the index of the set is damaged"))?;
    let list = output.with_extension("list");
    fs::write(&list, members(name, &index))?;
    run(Command::new("tar")
        .args(["--create", "--format=ustar", "--mode=0644", "--mtime=@0"])
        .args(["--owner=0", "--group=0", "--numeric-owner", "--directory"])
        .arg(root)
        .arg("--files-from")
        .arg(&list)
        .arg("--use-compress-program=zstd -15 --long=27 --threads=0")
        .arg("--file")
        .arg(output))?;
    fs::remove_file(&list)?;
    print!(
        "index {name}\n{}",
        capture(Command::new("sha256sum").arg(output))?
    );
    Ok(())
}

/// The files of the archive, a line for each: what a reader needs first and
/// then the parts in the order of the index, where similar files are together.
fn members(name: &str, index: &Index<'_>) -> String {
    let mut members = format!("set.json\nfiles/{name}\n");
    let mut seen = BTreeSet::new();
    for part in (0..index.parts()).filter_map(|part| index.part(part)) {
        if seen.insert(part.sha256) {
            members.push_str("files/");
            for byte in part.sha256 {
                let _ = write!(members, "{byte:02x}");
            }
            members.push('\n');
        }
    }
    members
}
