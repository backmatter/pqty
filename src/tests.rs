use std::fs;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::Path;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{
    LockFile, MemorySourceTree, PackageByteSource, TlpdbIndex, VirtualPath, hydrate_lock, resolve,
    scan_source,
};

#[cfg(unix)]
pub(crate) fn make_test_writable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let metadata = fs::metadata(path).unwrap();
    let mut permissions = metadata.permissions();
    permissions.set_mode(permissions.mode() | 0o200);
    fs::set_permissions(path, permissions).unwrap();
}

#[cfg(windows)]
#[allow(
    clippy::permissions_set_readonly_false,
    reason = "this Windows-only test helper must clear FILE_ATTRIBUTE_READONLY during cleanup"
)]
pub(crate) fn make_test_writable(path: &Path) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions).unwrap();
}

pub(crate) fn make_test_tree_writable(path: &Path) {
    if !path.exists() {
        return;
    }
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            make_test_tree_writable(&entry.unwrap().path());
        }
    } else {
        make_test_writable(path);
    }
}

/// Scan a project that consists of `main.tex` alone.
pub(crate) fn scan_main(source: impl Into<Vec<u8>>) -> LockFile {
    let main = VirtualPath::new("main.tex").unwrap();
    let mut tree = MemorySourceTree::default();
    tree.insert(main.clone(), source);
    scan_source(&tree, main).unwrap()
}

pub(crate) fn assert_schema(schema: &str, artifact: &impl serde::Serialize) {
    let schema = serde_json::from_str(schema).unwrap();
    jsonschema::draft202012::meta::validate(&schema).unwrap();
    jsonschema::draft202012::validate(&schema, &serde_json::to_value(artifact).unwrap())
        .unwrap_or_else(|error| panic!("{error}"));
}

/// Answer `connections` loopback connections, each with what `answer` returns
/// for the requested path.
pub(crate) fn serve(
    connections: usize,
    mut answer: impl FnMut(&str) -> Vec<u8> + Send + 'static,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = std::thread::spawn(move || {
        for socket in listener.incoming().take(connections) {
            let mut socket = socket.unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = [0_u8; 4096];
            let length = socket.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..length]);
            let response = answer(request.split_whitespace().nth(1).unwrap());
            // A client that refuses the response may hang up early.
            let _ = socket.write_all(&response);
        }
    });
    (url, task)
}

/// `status` may carry further header lines.
pub(crate) fn http_response(status: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

pub(crate) fn tar_bytes(entries: &[(impl AsRef<Path>, &[u8])]) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    for (path, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(bytes.len() as u64);
        archive.append_data(&mut header, path, *bytes).unwrap();
    }
    archive.into_inner().unwrap()
}

pub(crate) fn tar_xz(entries: &[(impl AsRef<Path>, &[u8])]) -> Vec<u8> {
    let mut compressed = Vec::new();
    lzma_rs::xz_compress(&mut tar_bytes(entries).as_slice(), &mut compressed).unwrap();
    compressed
}

fn convergence_fixture() -> (tempfile::TempDir, TlpdbIndex, LockFile) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let tlpdb = root.join("tlpkg/texlive.tlpdb");
    fs::create_dir_all(tlpdb.parent().unwrap()).unwrap();
    let metadata = concat!(
        "name 00texlive.config\n",
        "category TLCore\n",
        "depend release/2026\n",
        "\n",
        "name alpha\n",
        "category Package\n",
        "revision 1\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/alpha/alpha.sty\n",
        "\n",
        "name beta\n",
        "category Package\n",
        "revision 2\n",
        "depend gamma\n",
        "depend engine-core\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/beta/beta.sty\n",
        "\n",
        "name gamma\n",
        "category Package\n",
        "revision 3\n",
        "runfiles size=1\n",
        " texmf-dist/tex/latex/gamma/gamma.sty\n",
        "\n",
        "name tex-gyre\n",
        "category Package\n",
        "revision 3\n",
        "runfiles size=1\n",
        " texmf-dist/fonts/opentype/public/tex-gyre/texgyreheros-regular.otf\n",
        "\n",
        "name lato\n",
        "category Package\n",
        "revision 3\n",
        "runfiles size=1\n",
        " texmf-dist/fonts/truetype/typoland/lato/Lato-Regular.ttf\n",
        "\n",
        "name engine-core\n",
        "category TLCore\n",
        "revision 4\n",
        "binfiles arch=test size=1\n",
        " bin/test/engine\n",
    );
    fs::write(&tlpdb, metadata).unwrap();
    for (path, bytes) in [
        (
            "texmf-dist/tex/latex/alpha/alpha.sty",
            b"% alpha".as_slice(),
        ),
        ("texmf-dist/tex/latex/beta/beta.sty", b"% beta".as_slice()),
        (
            "texmf-dist/tex/latex/gamma/gamma.sty",
            b"% gamma".as_slice(),
        ),
        (
            "texmf-dist/fonts/opentype/public/tex-gyre/texgyreheros-regular.otf",
            b"test font".as_slice(),
        ),
        (
            "texmf-dist/fonts/truetype/typoland/lato/Lato-Regular.ttf",
            b"test true type font".as_slice(),
        ),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    let mut index = TlpdbIndex::load(&tlpdb).unwrap();
    index.retain_installed_runfiles();
    let mut lock = scan_main(br"\usepackage{alpha}");
    resolve(&mut lock, &index);
    hydrate_lock(
        &mut lock,
        &index,
        &PackageByteSource::local_texlive(root),
        &root.join("store"),
    )
    .unwrap();
    (temporary, index, lock)
}

mod environment;
mod hydration;
mod language;
mod package_data;
mod pqty_registry;
mod protocol;
mod registry;
mod scanner;
mod source;
mod store;

mod font_map;
mod streaming;
