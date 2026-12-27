use std::fs;
use std::process::{Command, Stdio};

use sha2::{Digest as _, Sha256};

const PACKAGE: &[u8] = br"\ProvidesPackage{foo}";

#[test]
fn concurrent_cli_processes_share_one_store_without_overwrite() {
    let temporary = tempfile::tempdir().expect("temporary directory");
    let root = temporary.path();
    let tlpdb = root.join("tlpkg/texlive.tlpdb");
    let package = root.join("texmf-dist/tex/latex/foo/foo.sty");
    fs::create_dir_all(tlpdb.parent().expect("tlpdb parent")).expect("tlpdb directory");
    fs::create_dir_all(package.parent().expect("package parent")).expect("package directory");
    fs::write(root.join("main.tex"), br"\usepackage{foo}").expect("source");
    fs::write(&package, PACKAGE).expect("package");
    fs::write(
        &tlpdb,
        concat!(
            "name 00texlive.config\n",
            "category TLCore\n",
            "depend release/2026\n",
            "\n",
            "name foo\n",
            "category Package\n",
            "revision 1\n",
            "runfiles size=1\n",
            " texmf-dist/tex/latex/foo/foo.sty\n",
        ),
    )
    .expect("tlpdb");

    let store = root.join("store");
    let mut children = Vec::new();
    for worker in 0..6 {
        let output = root.join(format!("worker-{worker}.lock"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_pqty"));
        command
            .current_dir(root)
            .arg("--no-config")
            .arg("lock")
            .arg("main.tex")
            .arg("--tlpdb")
            .arg(&tlpdb)
            .arg("--store")
            .arg(&store)
            .arg("--output")
            .arg(output)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        children.push(command.spawn().expect("spawn pqty"));
    }

    for child in children {
        let output = child.wait_with_output().expect("wait for pqty");
        assert!(
            output.status.success(),
            "pqty failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let expected = fs::read(root.join("worker-0.lock")).expect("first lock");
    for worker in 1..6 {
        assert_eq!(
            fs::read(root.join(format!("worker-{worker}.lock"))).expect("worker lock"),
            expected
        );
    }
    let objects = fs::read_dir(&store)
        .expect("store")
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.len() == 2 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .flat_map(|entry| fs::read_dir(entry.path()).expect("object shard"))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    let digest = hex::encode(Sha256::digest(PACKAGE));
    assert_eq!(objects, [store.join(&digest[..2]).join(&digest)]);
    assert_eq!(fs::read(&objects[0]).expect("object"), PACKAGE);
    assert!(
        fs::metadata(&objects[0])
            .expect("object metadata")
            .permissions()
            .readonly()
    );
    // A damaged object would have been replaced, with a message on stderr only.
    assert!(!store.join("quarantine").exists());
}
