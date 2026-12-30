//! Code that breaks a service rule does not compile, and says which rule:
//! one case per file in `tests/ui`, each with the error it expects. The
//! cases in `tests/pass` are the allowed forms, which compile.
//!
//! The expected errors are rustc's own text, which changes from one Rust
//! release to the next, so they are written for the release named in
//! `tests/ui/rustc-version`, and the cases run only under that release:
//!
//! ```text
//! cargo +1.100 test --test rules
//! ```
//!
//! Under another release the test says so and passes, unless
//! `NOXERVE_UI_TESTS=1` is set, as CI sets it; then it fails. To move to a
//! new release, change `rustc-version`, regenerate the expected errors with
//! `TRYBUILD=overwrite cargo +<release> test --test rules` and review the
//! diff.

use std::process::Command;

/// The Rust release the expected errors are written for: `major.minor`.
const RUSTC: &str = include_str!("ui/rustc-version");

#[test]
fn rule_breaking_code_does_not_compile() {
    let want = RUSTC.trim();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let out = Command::new(&rustc)
        .arg("--version")
        .output()
        .expect("rustc runs");
    // `rustc 1.100.1 (20ddd0171 2026-11-25)`
    let version = String::from_utf8_lossy(&out.stdout).into_owned();
    let release = version
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.rsplit_once('.'))
        .map(|(release, _patch)| release);
    if release != Some(want) {
        let message = format!(
            "the expected errors are rustc {want}'s; this is {}: \
             run `cargo +{want} test --test rules`",
            version.trim()
        );
        assert!(std::env::var_os("NOXERVE_UI_TESTS").is_none(), "{message}");
        eprintln!("skipped: {message}");
        return;
    }
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
    // Cases that call each other's functions share the service in
    // tests/ui/calls.
    t.compile_fail("tests/ui/calls/*.rs");
    // A function that changes something with an effect key, in
    // tests/ui/keyed.
    t.pass("tests/ui/keyed/pass/*.rs");
    // A manifest below platform level 2, in tests/ui/level_one.
    t.compile_fail("tests/ui/level_one/*.rs");
    t.pass("tests/pass/*.rs");
    t.pass("tests/ui/calls/pass/*.rs");
    // An interface written in WIT, with named types, in tests/ui/shared.
    t.pass("tests/ui/shared/pass/*.rs");
    // An interface written in WIT first, whose functions have the names of
    // the view's primitives and of the SDK's own items, in tests/ui/names.
    t.pass("tests/ui/names/pass/*.rs");
}
