//! The law checks of `cargo noxerve pack`. A component that keeps the laws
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

[state.marks]
kind = "register"

[storage.data]
size-mb = 1

[workers]
replicas = 1
"#;

/// The laws the guest keeps. `bump`, `next`, `mark` and `note` add, `roll`
/// draws, `stale` lags and `spin` never ends, so each is `once`, as are a
/// tab's functions, which the checks cannot run. Every other function
/// reads or sets.
const KEPT: [(&str, &str); 18] = [
    ("count", "read-only"),
    ("set", "idempotent"),
    ("bump", "once"),
    ("roll", "once"),
    ("most", "read-only"),
    ("join", "read-only"),
    ("less", "read-only"),
    ("plus", "read-only"),
    ("fsum", "read-only"),
    ("fmost", "read-only"),
    ("scale", "read-only"),
    ("next", "once"),
    ("stale", "once"),
    ("spin", "once"),
    ("mark", "once"),
    ("note", "once"),
    ("[constructor]tab", "once"),
    ("[method]tab.peek", "once"),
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

/// `cargo noxerve pack` of the guest with `manifest`, whether it packed,
/// its stdout, which names the package, and its stderr, which holds the
/// report of the law checks or the refusal.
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
    let (packed, _, stderr) = pack(guest, manifest);
    assert!(!packed, "packed:\n{manifest}\n{stderr}");
    stderr
}

#[test]
fn a_component_that_keeps_its_laws_packs_and_one_seed_gives_one_report() {
    let Some(guest) = guest() else { return };
    let manifest = manifest(&[], COMBINERS);
    let (packed, _, report) = pack(&guest, &manifest);
    assert!(packed, "{report}");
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
        "no laws combiners.float-sum: none declared, so NoXerve combines it in a fixed order",
        "checked combiners.any-float-sum: associative, commutative",
    ] {
        assert!(report.contains(line), "{line}:\n{report}");
    }
    assert!(!report.contains("unchecked"), "{report}");
    // `once` functions are never run.
    for f in ["bump", "spin"] {
        assert!(!report.contains(f), "{report}");
    }

    // The seed is the component's, so the same component gives the same
    // checks, call for call.
    let (_, _, again) = pack(&guest, &manifest);
    assert_eq!(report, again);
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
fn pack_refuses_a_read_that_answers_two_ways_after_a_write_and_blames_it() {
    let Some(guest) = guest() else { return };
    // `stale` gives one answer twice in a row, so its own check passes,
    // and lags behind each write. Two runs of `bump` leave another state
    // than one, and the read that answers two ways on one state is blamed.
    let err = refused(
        &guest,
        &manifest(&[("stale", "read-only"), ("bump", "idempotent")], ""),
    );
    for part in [
        &format!(
            "`{TALLY}stale` is declared read-only, but two runs on one state gave different results"
        ),
        "arguments:  ()",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
}

#[test]
fn pack_refuses_an_idempotent_function_whose_second_run_answers_otherwise() {
    let Some(guest) = guest() else { return };
    let err = refused(&guest, &manifest(&[("next", "idempotent")], ""));
    for part in [
        &format!(
            "`{TALLY}next` is declared idempotent, but its second run gave another result than its first"
        ),
        "arguments:  (\"",
        "first run:  ",
        "second run: ",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
}

#[test]
fn pack_refuses_an_idempotent_function_that_counts_in_a_register_or_a_file() {
    let Some(guest) = guest() else { return };
    for (f, at) in [
        ("mark", "where:          register `marks` at key \""),
        ("note", "where:          file /data/notes"),
    ] {
        let err = refused(&guest, &manifest(&[(f, "idempotent")], ""));
        for part in [
            &format!(
                "`{TALLY}{f}` is declared idempotent, but two runs leave another state than one"
            ),
            at,
        ] {
            assert!(err.contains(part), "{part}:\n{err}");
        }
    }
}

#[test]
fn pack_refuses_what_it_cannot_check_unless_unchecked_gives_the_reason() {
    let Some(guest) = guest() else { return };
    // The checks make no tab, since its constructor is `once`, so they
    // cannot run its read.
    let peek = [("[method]tab.peek", "read-only")];
    let err = refused(&guest, &manifest(&peek, ""));
    for part in [
        "the law checks could not check every law the component declares",
        &format!("{TALLY}[method]tab.peek: it is a resource's function"),
        "[unchecked] is the one way to leave a law out",
    ] {
        assert!(err.contains(part), "{part}:\n{err}");
    }
    let reason = format!("\n[unchecked]\n\"{TALLY}[method]tab.peek\" = \"it gives 0\"\n");
    let (packed, _, report) = pack(&guest, &manifest(&peek, &reason));
    assert!(packed, "{report}");
    assert!(
        report.contains(&format!("unchecked {TALLY}[method]tab.peek: it gives 0")),
        "{report}"
    );
}

#[test]
fn pack_ends_with_a_refusal_when_a_call_never_ends() {
    let Some(guest) = guest() else { return };
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(&guest, dir.path().join("service.wasm")).unwrap();
    std::fs::write(
        dir.path().join("manifest.toml"),
        manifest(&[("spin", "read-only")], ""),
    )
    .unwrap();
    let mut child = Command::new(CARGO_NOXERVE)
        .current_dir(dir.path())
        .args(["noxerve", "pack", ".", "-o", "dist"])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The call ends by its deadline, and the worker of the checks is shut
    // down after it. Waiting is bounded here only so that a pack that
    // hangs fails this test instead of the whole run.
    let mut waited = 0;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if waited == 120 {
            child.kill().unwrap();
            panic!("pack did not end within {waited} s of a call that never ends");
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        waited += 1;
    };
    let mut err = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
    assert!(!status.success(), "{err}");
    assert!(!dir.path().join("dist").exists(), "{err}");
    for part in [
        &format!("{TALLY}spin: the worker of the checks could not run it (timeout)"),
        &format!("the checks stopped at `{TALLY}spin` before they were done with it"),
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
fn a_combiner_of_the_wrong_shape_is_refused_even_when_unchecked() {
    let Some(guest) = guest() else { return };
    let unchecked = "\n[unchecked]\n\"combiners.c\" = \"checked by hand\"\n";
    let err = refused(
        &guest,
        &with_combiner("scale", "\"associative\"", unchecked),
    );
    assert!(
        err.contains(&format!(
            "[combiners] `c` combines with `{TALLY}scale`, which does not take two values of one type"
        )),
        "{err}"
    );
    let err = refused(
        &guest,
        &with_combiner("most", "\"associative\"", "nondeterministic = true\n"),
    );
    assert!(
        err.contains("is declared `nondeterministic`, but its values hold no floats"),
        "{err}"
    );
    // With the right shape, [unchecked] leaves the laws out.
    let (packed, _, report) = pack(&guest, &with_combiner("less", "\"associative\"", unchecked));
    assert!(packed, "{report}");
    assert!(
        report.contains("unchecked combiners.c: checked by hand"),
        "{report}"
    );
}

#[test]
fn a_nondeterministic_combiner_must_still_keep_its_order_laws_on_exact_floats() {
    let Some(guest) = guest() else { return };
    // Which zero, and whether a NaN, comes back depends on the order.
    let err = refused(
        &guest,
        &with_combiner("fmost", "\"commutative\"", "nondeterministic = true\n"),
    );
    assert!(
        err.contains(&format!(
            "combiner `c` ({TALLY}fmost) is declared commutative, but a ⊕ b differs from b ⊕ a"
        )),
        "{err}"
    );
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
    let (packed, _, report) = pack(
        &guest,
        &with_combiner("fsum", laws, "nondeterministic = true\n"),
    );
    assert!(packed, "{report}");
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
    let (packed, _, report) = pack(&guest, &manifest(&[("bump", "idempotent")], &unchecked));
    assert!(packed, "{report}");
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
