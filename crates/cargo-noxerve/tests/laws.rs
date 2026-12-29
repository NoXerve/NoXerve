//! The law checks of `cargo noxerve pack`: a component that keeps the laws
//! its manifest declares packs, and one that breaks a law is refused, with
//! the inputs that break it. Every test packs the laws guest
//! (tests/laws-guest), which CI builds from source and names in
//! `NOXERVE_LAWS_GUEST`; `make testdata` builds it for a local run.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const CARGO_NOXERVE: &str = env!("CARGO_BIN_EXE_cargo-noxerve");

/// The prefix of every function key of the guest.
const TALLY: &str = "test:laws/tally@0.1.0#";

/// The manifest without laws or combiners.
const BASE: &str = r#"[service]
id = "org.noxerve.test.laws"
name = "Laws"
version = "0.1.0"
world = "test:laws/guest@0.1.0"

[interfaces]
exports = ["test:laws/tally@0.1.0"]

[state.tallies]
kind = "map"

[workers]
replicas = 1
"#;

/// The laws the guest keeps: `bump` counts and `roll` draws, so each is
/// `once`, and every other function reads or sets.
const KEPT: [(&str, &str); 9] = [
    ("count", "read-only"),
    ("set", "idempotent"),
    ("bump", "once"),
    ("roll", "once"),
    ("most", "read-only"),
    ("join", "read-only"),
    ("less", "read-only"),
    ("plus", "read-only"),
    ("fsum", "read-only"),
];

/// The combiners whose laws the guest keeps.
const COMBINERS: &str = r#"
[combiners.most]
combine = "test:laws/tally@0.1.0#most"
laws = ["associative", "commutative", "idempotent"]

[combiners.join]
combine = "test:laws/tally@0.1.0#join"
laws = ["associative"]

[combiners.plus]
combine = "test:laws/tally@0.1.0#plus"
laws = ["associative", "commutative"]

# Floats added in a fixed order.
[combiners.float-sum]
combine = "test:laws/tally@0.1.0#fsum"

# Floats added in any order, whose bits may differ.
[combiners.any-float-sum]
combine = "test:laws/tally@0.1.0#fsum"
laws = ["associative", "commutative"]
nondeterministic = true
"#;

fn guest() -> Option<PathBuf> {
    match std::env::var_os("NOXERVE_LAWS_GUEST") {
        Some(path) => Some(PathBuf::from(path)),
        None => {
            assert!(
                std::env::var_os("CI").is_none(),
                "NOXERVE_LAWS_GUEST names no component: CI builds it first"
            );
            eprintln!("skipped: NOXERVE_LAWS_GUEST not set; `make testdata` builds the guest");
            None
        }
    }
}

/// The manifest with the kept laws, but for `changed`, and `rest` after
/// them.
fn manifest(changed: &[(&str, &str)], rest: &str) -> String {
    let mut text = format!("{BASE}\n[laws]\n");
    for (f, law) in KEPT {
        let law = changed
            .iter()
            .find(|(g, _)| *g == f)
            .map_or(law, |(_, l)| *l);
        text.push_str(&format!("\"{TALLY}{f}\" = \"{law}\"\n"));
    }
    text.push_str(rest);
    text
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(CARGO_NOXERVE)
        .current_dir(dir)
        .arg("noxerve")
        .args(args)
        .output()
        .expect("cargo-noxerve runs")
}

/// `cargo noxerve pack` of the guest with `manifest`: its output, and
/// whether it packed.
fn pack(guest: &Path, manifest: &str) -> (bool, String, String) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(guest, dir.path().join("service.wasm")).unwrap();
    std::fs::write(dir.path().join("manifest.toml"), manifest).unwrap();
    let out = run(dir.path(), &["pack", ".", "-o", "dist"]);
    let packed = dir
        .path()
        .join("dist/org.noxerve.test.laws-0.1.0.nox")
        .is_file();
    assert_eq!(packed, out.status.success(), "a package only when it packs");
    if !packed {
        assert!(
            !dir.path().join("dist").exists(),
            "a refusal writes nothing"
        );
    }
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (packed, text(out.stdout), text(out.stderr))
}

/// The refusal of `manifest`, which must not pack.
fn refused(guest: &Path, manifest: &str) -> String {
    let (packed, stdout, stderr) = pack(guest, manifest);
    assert!(!packed, "packed:\n{manifest}\n{stdout}");
    stderr
}

#[test]
fn a_component_that_keeps_its_laws_packs_and_one_seed_gives_one_report() {
    let Some(guest) = guest() else { return };
    let manifest = manifest(&[], COMBINERS);
    let (packed, report, stderr) = pack(&guest, &manifest);
    assert!(packed, "{stderr}");
    assert!(report.contains("law checks: seed "), "{report}");
    for (f, law) in KEPT.iter().filter(|(_, l)| *l != "once") {
        assert!(
            report.contains(&format!("checked {TALLY}{f}: {law}")),
            "{f}:\n{report}"
        );
    }
    for line in [
        "checked combiners.most: associative, commutative, idempotent",
        "checked combiners.join: associative",
        "checked combiners.plus: associative, commutative",
        "checked combiners.float-sum: in a fixed order",
        "checked combiners.any-float-sum: associative, commutative",
    ] {
        assert!(report.contains(line), "{line}:\n{report}");
    }
    assert!(!report.contains("not checked"), "{report}");
    // `once` functions are never run.
    assert!(!report.contains("bump"), "{report}");

    // The seed is the component's, so the same component gives the same
    // checks, call for call.
    let (_, again, _) = pack(&guest, &manifest);
    let checks = |r: &str| {
        r.lines()
            .filter(|l| !l.ends_with(".nox"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(checks(&report), checks(&again));
}

#[test]
fn pack_refuses_a_read_only_function_that_answers_two_ways() {
    let Some(guest) = guest() else { return };
    let err = refused(&guest, &manifest(&[("roll", "read-only")], ""));
    for part in [
        &format!(
            "`{TALLY}roll` is declared read-only, but two runs on one state gave different results"
        ),
        "arguments:  ()",
        "first run:  ",
        "second run: ",
        "law checks, seed ",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
}

#[test]
fn pack_refuses_an_idempotent_function_that_counts() {
    let Some(guest) = guest() else { return };
    let err = refused(&guest, &manifest(&[("bump", "idempotent")], ""));
    for part in [
        &format!("`{TALLY}bump` is declared idempotent, but two runs leave another state than one"),
        "arguments:      (\"",
        "where:          map `tallies` at key \"",
        "after one run:  ",
        "after two runs: ",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
}

/// The manifest with the kept laws and one combiner, `name`, of `combine`.
fn with_combiner(combine: &str, laws: &str, more: &str) -> String {
    manifest(
        &[],
        &format!("\n[combiners.c]\ncombine = \"{TALLY}{combine}\"\nlaws = [{laws}]\n{more}"),
    )
}

#[test]
fn pack_refuses_a_combiner_that_is_not_associative() {
    let Some(guest) = guest() else { return };
    let err = refused(&guest, &with_combiner("less", "\"associative\"", ""));
    for part in [
        &format!(
            "combiner `c` ({TALLY}less) is declared associative, but (a ⊕ b) ⊕ c differs from a ⊕ (b ⊕ c)"
        ),
        "a = ",
        ", c = ",
        "(a ⊕ b) ⊕ c = ",
        "a ⊕ (b ⊕ c) = ",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
}

#[test]
fn pack_refuses_a_combiner_that_is_not_commutative() {
    let Some(guest) = guest() else { return };
    let err = refused(
        &guest,
        &with_combiner("join", "\"associative\", \"commutative\"", ""),
    );
    for part in [
        &format!(
            "combiner `c` ({TALLY}join) is declared commutative, but a ⊕ b differs from b ⊕ a"
        ),
        "a ⊕ b = \"",
        "b ⊕ a = \"",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
}

#[test]
fn pack_refuses_a_combiner_that_is_not_idempotent() {
    let Some(guest) = guest() else { return };
    let laws = "\"associative\", \"commutative\", \"idempotent\"";
    let err = refused(&guest, &with_combiner("plus", laws, ""));
    for part in [
        &format!("combiner `c` ({TALLY}plus) is declared idempotent, but a ⊕ a differs from a"),
        "a ⊕ a = ",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
}

#[test]
fn floats_combined_in_any_order_are_refused_unless_nondeterministic() {
    let Some(guest) = guest() else { return };
    let laws = "\"associative\", \"commutative\"";
    let err = refused(&guest, &with_combiner("fsum", laws, ""));
    for part in [
        &format!("combiner `c` ({TALLY}fsum) is declared associative"),
        "(bits 0x",
        "declare it `nondeterministic`",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
    let (packed, report, stderr) = pack(
        &guest,
        &with_combiner("fsum", laws, "nondeterministic = true\n"),
    );
    assert!(packed, "{stderr}");
    assert!(
        report.contains("checked combiners.c: associative, commutative"),
        "{report}"
    );
}

#[test]
fn an_unchecked_law_needs_its_reason_and_travels_in_the_package() {
    let Some(guest) = guest() else { return };
    let reason = "counts once per request id, which the edge keeps";
    let unchecked = format!("\n[unchecked]\n\"{TALLY}bump\" = \"{reason}\"\n");
    let (packed, report, stderr) = pack(&guest, &manifest(&[("bump", "idempotent")], &unchecked));
    assert!(packed, "{stderr}");
    assert!(
        report.contains(&format!("unchecked {TALLY}bump: {reason}")),
        "{report}"
    );

    // The package keeps it, and inspect shows it.
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(&guest, dir.path().join("service.wasm")).unwrap();
    std::fs::write(
        dir.path().join("manifest.toml"),
        manifest(&[("bump", "idempotent")], &unchecked),
    )
    .unwrap();
    assert!(
        run(dir.path(), &["pack", ".", "-o", "dist"])
            .status
            .success()
    );
    let inspected = run(
        dir.path(),
        &["inspect", "dist/org.noxerve.test.laws-0.1.0.nox"],
    );
    let inspected = String::from_utf8(inspected.stdout).unwrap();
    assert!(
        inspected.contains(&format!("unchecked:\n  {TALLY}bump: {reason}")),
        "{inspected}"
    );

    // No reason, no escape; and nothing to leave out of a `once` function.
    let err = refused(
        &guest,
        &manifest(
            &[("bump", "idempotent")],
            &format!("\n[unchecked]\n\"{TALLY}bump\" = \" \"\n"),
        ),
    );
    assert!(err.contains("gives no reason"), "{err}");
    let err = refused(&guest, &manifest(&[], &unchecked));
    assert!(err.contains("whose law is `once`"), "{err}");
}
