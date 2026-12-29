//! Tests of `[combiners]` and `[unchecked]`, each refusal of a manifest
//! and of a component's functions.

use std::collections::BTreeMap;

use crate::Manifest;

const BASE: &str = r#"
[service]
id = "org.noxerve.combine"
name = "Combine"
version = "0.1.0"
world = "test:combine/service@0.1.0"

[interfaces]
exports = ["test:combine/merge@0.1.0"]

[laws]
"test:combine/merge@0.1.0#most" = "read-only"
"test:combine/merge@0.1.0#bump" = "idempotent"
"test:combine/merge@0.1.0#once" = "once"
"test:combine/merge@0.1.0#three" = "read-only"

[workers]
replicas = 1
"#;

const MOST: &str = "test:combine/merge@0.1.0#most";

fn parse(rest: &str) -> Result<Manifest, String> {
    Manifest::parse(&format!("{BASE}{rest}")).map_err(|e| e.to_string())
}

fn refused(rest: &str) -> String {
    match parse(rest) {
        Ok(_) => panic!("accepted:\n{rest}"),
        Err(e) => e,
    }
}

/// The problems of `rest` against a component that exports `most(a, b)`,
/// `bump(a, b)`, `once(a, b)` and `three(a, b, c)`.
fn problems(rest: &str) -> Vec<String> {
    let m = parse(rest).unwrap();
    let functions: BTreeMap<String, Vec<String>> =
        [("most", 2), ("bump", 2), ("once", 2), ("three", 3)]
            .into_iter()
            .map(|(f, n)| {
                (
                    format!("test:combine/merge@0.1.0#{f}"),
                    (0..n).map(|i| format!("p{i}")).collect(),
                )
            })
            .collect();
    let mut problems = Vec::new();
    super::check_functions(&m, &functions, &mut problems);
    problems
}

fn combiner(name: &str, combine: &str, laws: &str) -> String {
    format!("\n[combiners.{name}]\ncombine = \"{combine}\"\nlaws = [{laws}]\n")
}

#[test]
fn a_combiner_with_its_laws_and_an_unchecked_reason_is_accepted() {
    let rest = format!(
        "{}\n[unchecked]\n\"combiners.most\" = \"checked by hand\"\n",
        combiner("most", MOST, "\"associative\", \"commutative\"")
    );
    let m = parse(&rest).unwrap();
    assert_eq!(m.combiners["most"].laws.len(), 2);
    assert_eq!(m.unchecked["combiners.most"], "checked by hand");
    assert!(problems(&rest).is_empty());
}

#[test]
fn a_combiner_name_is_kebab_case() {
    let err = refused(&combiner("Most", MOST, ""));
    assert!(err.contains("a combiner's name is lowercase"), "{err}");
}

#[test]
fn a_combiner_names_each_law_once() {
    let err = refused(&combiner("most", MOST, "\"associative\", \"associative\""));
    assert!(err.contains("names a law twice"), "{err}");
}

#[test]
fn nondeterministic_needs_an_order_law() {
    let err = refused(&format!(
        "{}nondeterministic = true\n",
        combiner("most", MOST, "\"idempotent\"")
    ));
    assert!(err.contains("declares neither `associative` nor"), "{err}");
}

#[test]
fn unchecked_names_a_declared_combiner_and_gives_a_reason() {
    let err = refused("\n[unchecked]\n\"combiners.most\" = \"by hand\"\n");
    assert!(
        err.contains("names a combiner that [combiners] does not declare"),
        "{err}"
    );
    let err = refused(&format!(
        "{}\n[unchecked]\n\"combiners.most\" = \"  \"\n",
        combiner("most", MOST, "")
    ));
    assert!(err.contains("gives no reason"), "{err}");
}

#[test]
fn a_combiner_combines_with_an_exported_function() {
    let p = problems(&combiner(
        "most",
        "test:combine/merge@0.1.0#gone",
        "\"associative\"",
    ));
    assert!(
        p.iter()
            .any(|p| p.contains("which the component does not export")),
        "{p:?}"
    );
}

#[test]
fn a_combiner_takes_two_values() {
    let p = problems(&combiner(
        "most",
        "test:combine/merge@0.1.0#three",
        "\"associative\"",
    ));
    assert!(
        p.iter()
            .any(|p| p.contains("which takes 3 parameters, not two")),
        "{p:?}"
    );
}

#[test]
fn a_combiner_is_read_only() {
    let p = problems(&combiner(
        "most",
        "test:combine/merge@0.1.0#bump",
        "\"associative\"",
    ));
    assert!(
        p.iter()
            .any(|p| p.contains("whose law is `idempotent`, but a combiner changes nothing")),
        "{p:?}"
    );
}

#[test]
fn unchecked_names_an_exported_function_that_is_not_once() {
    let p = problems("\n[unchecked]\n\"test:combine/merge@0.1.0#gone\" = \"by hand\"\n");
    assert!(
        p.iter()
            .any(|p| p.contains("which the component does not export")),
        "{p:?}"
    );
    let p = problems("\n[unchecked]\n\"test:combine/merge@0.1.0#once\" = \"by hand\"\n");
    assert!(p.iter().any(|p| p.contains("whose law is `once`")), "{p:?}");
}
