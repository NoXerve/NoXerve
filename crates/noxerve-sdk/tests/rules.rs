//! Code that breaks a service rule does not compile, and says which rule:
//! one case per file in `tests/ui`, each with the error it expects. The
//! cases in `tests/pass` are the allowed forms, which compile.
//!
//! After changing a message, regenerate the expected errors with
//! `TRYBUILD=overwrite cargo test --test rules` and review the diff.

#[test]
fn rule_breaking_code_does_not_compile() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
    t.pass("tests/pass/*.rs");
}
