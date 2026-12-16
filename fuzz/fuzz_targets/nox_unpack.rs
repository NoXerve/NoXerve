//! Unpacking the tar stream of a package (protocol section 8.2): any bytes
//! a package carries. Whatever the entries say, nothing may be written
//! outside the destination, and only files and folders are left inside
//! it: no link to a path outside, no second name for a file outside.
#![no_main]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;

const SENTINEL: &[u8] = b"sentinel";

fn base() -> &'static Path {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    BASE.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("noxerve-fuzz-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base.canonicalize().unwrap()
    })
}

/// Only files and folders are left in the destination: a package holds
/// nothing else, so no link can lead out of it.
fn check_inside(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let kind = std::fs::symlink_metadata(&path).unwrap().file_type();
        if kind.is_dir() {
            check_inside(&path);
        } else {
            assert!(kind.is_file(), "{} is a {kind:?}", path.display());
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let base = base();
    let outside = base.join("outside");
    let dest = base.join("dest");
    let _ = std::fs::remove_dir_all(&dest);
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("sentinel"), SENTINEL).unwrap();

    let _ = noxerve_pkg::unpack_tar(data, &dest);

    let mut names: Vec<_> = std::fs::read_dir(base)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert!(
        names.iter().all(|n| n == "dest" || n == "outside"),
        "unpacking wrote {names:?} next to the destination"
    );
    let around: Vec<_> = std::fs::read_dir(&outside)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        around,
        ["sentinel"],
        "unpacking wrote outside the destination"
    );
    let sentinel = outside.join("sentinel");
    let meta = std::fs::symlink_metadata(&sentinel).unwrap();
    assert!(meta.is_file(), "the file outside was replaced");
    assert_eq!(
        std::fs::read(&sentinel).unwrap(),
        SENTINEL,
        "the file outside changed"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(meta.nlink(), 1, "the file outside got a name inside");
    }
    if dest.exists() {
        check_inside(&dest);
    }
});
