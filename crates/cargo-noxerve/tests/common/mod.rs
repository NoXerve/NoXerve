//! What the tests share: the hello component, which CI builds from source
//! and names in `NOXERVE_HELLO_WASM`; `make testdata` builds it for a
//! local run. No component is checked in.

/// The hello component's file.
pub fn hello_wasm() -> std::path::PathBuf {
    std::env::var_os("NOXERVE_HELLO_WASM")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            panic!("NOXERVE_HELLO_WASM names no component: `make testdata` builds it")
        })
}

/// Whether a test of the hello component is skipped: it was not built,
/// and the test does not run in CI, where a missing component fails it.
pub fn skip() -> bool {
    if std::env::var_os("NOXERVE_HELLO_WASM").is_some() {
        return false;
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "NOXERVE_HELLO_WASM names no component: CI builds it first"
    );
    eprintln!("skipped: NOXERVE_HELLO_WASM not set; `make testdata` builds the component");
    true
}
