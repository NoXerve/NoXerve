//! The components that the runtime library's tests run: the hello and
//! files examples and the level-1 guest, built from source and never kept
//! as binaries. CI builds them before the tests and names each file in an
//! environment variable; `make testdata` builds them for a run on a
//! developer's machine and prints the variables to set. The examples'
//! manifests stay in `testdata/`.
//!
//! A test that runs one starts with [`skip`]: without the files it is
//! skipped, with a note, unless it runs in CI, where a missing file fails
//! it.

use std::sync::OnceLock;

/// The variable that names the hello component.
pub(crate) const HELLO: &str = "NOXERVE_HELLO_WASM";
/// The variable that names the files component.
pub(crate) const FILES: &str = "NOXERVE_FILES_WASM";
/// The variable that names the level-1 guest (tests/level-one-guest).
pub(crate) const LEVEL_ONE: &str = "NOXERVE_LEVEL_ONE_WASM";

/// Whether a test that runs the components is to be skipped: they were
/// not built, and the test does not run in CI. In CI a missing component
/// fails the test.
pub(crate) fn skip() -> bool {
    let missing: Vec<&str> = [HELLO, FILES, LEVEL_ONE]
        .into_iter()
        .filter(|var| std::env::var_os(var).is_none())
        .collect();
    if missing.is_empty() {
        return false;
    }
    if std::env::var_os("CI").is_some() {
        panic!(
            "{} names no component: CI builds them first",
            missing.join(", ")
        );
    }
    eprintln!(
        "skipped: {} not set; `make testdata` builds the components and prints them",
        missing.join(", ")
    );
    true
}

/// The hello component.
pub(crate) fn hello() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| read(HELLO))
}

/// The files component.
pub(crate) fn files() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| read(FILES))
}

/// The level-1 guest, built without the SDK.
pub(crate) fn level_one() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| read(LEVEL_ONE))
}

fn read(var: &str) -> Vec<u8> {
    let path = std::env::var_os(var)
        .unwrap_or_else(|| panic!("{var} names no component: `make testdata` builds it"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{var}: {}: {e}", path.to_string_lossy()))
}
