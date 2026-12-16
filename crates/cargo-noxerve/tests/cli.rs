//! `cargo noxerve pack`, `inspect` and `place`, as cargo runs them.

use std::path::Path;
use std::process::Command;

const CARGO_NOXERVE: &str = env!("CARGO_BIN_EXE_cargo-noxerve");

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(CARGO_NOXERVE)
        .current_dir(dir)
        .arg("noxerve")
        .args(args)
        .output()
        .expect("cargo-noxerve runs")
}

fn cargo_noxerve(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(
        out.status.success(),
        "cargo noxerve {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("UTF-8 output")
}

/// `cargo noxerve pack` of the hello component with `manifest`; the error it
/// prints.
fn pack_refused(manifest: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        testdata().join("hello.wasm"),
        dir.path().join("service.wasm"),
    )
    .unwrap();
    std::fs::write(dir.path().join("manifest.toml"), manifest).unwrap();
    let out = run(dir.path(), &["pack", ".", "-o", "dist"]);
    assert!(!out.status.success(), "packed:\n{manifest}");
    assert!(!dir.path().join("dist").exists());
    String::from_utf8(out.stderr).unwrap()
}

fn testdata() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../noxerve-runtime/testdata")
}

/// The hello component's manifest, with LF line endings whatever the
/// checkout has: the tests edit it line by line.
fn hello_manifest() -> String {
    std::fs::read_to_string(testdata().join("hello.toml"))
        .unwrap()
        .replace("\r\n", "\n")
}

const ECHO: &str = "\"example:hello/greet@0.1.0#echo\" = \"read-only\"\n";

#[test]
fn pack_refuses_a_function_without_a_law() {
    let manifest = hello_manifest();
    assert!(manifest.contains(ECHO));
    let err = pack_refused(&manifest.replace(ECHO, ""));
    assert!(
        err.contains("exports `example:hello/greet@0.1.0#echo` without a law"),
        "{err}"
    );

    // Every missing law is named.
    let start = manifest.find("[laws]").unwrap();
    let end = start + manifest[start..].find("\n\n").unwrap();
    let err = pack_refused(&format!("{}{}", &manifest[..start], &manifest[end..]));
    for f in [
        "echo",
        "whoami",
        "[constructor]session",
        "[method]session.count",
    ] {
        assert!(
            err.contains(&format!(
                "exports `example:hello/greet@0.1.0#{f}` without a law"
            )),
            "{f}: {err}"
        );
    }
}

#[test]
fn pack_refuses_a_law_for_an_unknown_function() {
    let manifest = hello_manifest().replace(
        ECHO,
        &format!("{ECHO}\"example:hello/greet@0.1.0#shout\" = \"once\"\n"),
    );
    let err = pack_refused(&manifest);
    assert!(
        err.contains(
            "[laws] declares `example:hello/greet@0.1.0#shout`, which the component does not export"
        ),
        "{err}"
    );
}

#[test]
fn pack_refuses_an_unknown_law() {
    let manifest = hello_manifest().replace(
        ECHO,
        "\"example:hello/greet@0.1.0#echo\" = \"usually-safe\"\n",
    );
    let err = pack_refused(&manifest);
    assert!(err.contains("unknown law `usually-safe`"), "{err}");
}

#[test]
fn packs_inspects_and_places() {
    let testdata = testdata();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hello");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(testdata.join("hello.wasm"), src.join("service.wasm")).unwrap();
    std::fs::copy(testdata.join("hello.toml"), src.join("manifest.toml")).unwrap();

    let package = cargo_noxerve(dir.path(), &["pack", "hello", "-o", "dist"]);
    let package = package.trim();
    assert!(
        package.ends_with("org.noxerve.example.hello-0.1.0.nox"),
        "{package}"
    );
    let shown = cargo_noxerve(dir.path(), &["inspect", package]);
    assert!(
        shown.starts_with("org.noxerve.example.hello 0.1.0 (Hello)\n"),
        "{shown}"
    );
    assert!(shown.contains("\ndigest: blake3:"), "{shown}");
    assert!(shown.contains("\nmode:   user\n"), "{shown}");
    assert!(shown.contains("  visitors (Map)"), "{shown}");
    assert!(
        shown.contains("\nlaws:\n  example:hello/greet@0.1.0#[constructor]session: once\n"),
        "{shown}"
    );
    assert!(
        shown.contains("\n  example:hello/greet@0.1.0#echo: read-only\n"),
        "{shown}"
    );

    let placed = cargo_noxerve(
        dir.path(),
        &[
            "place",
            "bob",
            "--service",
            "org.example.a",
            "-w",
            "1,2,3",
            "-k",
            "2",
        ],
    );
    let salt = noxerve_placement_salt("org.example.a");
    let view = noxerve_placement::View::new(0, [1, 2, 3]);
    let expected = noxerve_placement::place(&salt, &view, b"org.example.a", b"bob", 2);
    assert_eq!(placed, format!("{expected:?}\n"));

    let out = Command::new(CARGO_NOXERVE)
        .args(["noxerve", "inspect", "missing.nox"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("error: "));
}

fn noxerve_placement_salt(seed: &str) -> noxerve_placement::ClusterSalt {
    noxerve_placement::ClusterSalt::derive(seed.as_bytes())
}
