//! `cargo nox pack`, `inspect` and `place`, as cargo runs them.

use std::path::Path;
use std::process::Command;

const CARGO_NOX: &str = env!("CARGO_BIN_EXE_cargo-nox");

fn nox(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(CARGO_NOX)
        .current_dir(dir)
        .arg("nox")
        .args(args)
        .output()
        .expect("cargo-nox runs");
    assert!(
        out.status.success(),
        "cargo nox {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("UTF-8 output")
}

#[test]
fn packs_inspects_and_places() {
    let testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("../noxerve-runtime/testdata");
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hello");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(testdata.join("hello.wasm"), src.join("service.wasm")).unwrap();
    std::fs::copy(testdata.join("hello.toml"), src.join("manifest.toml")).unwrap();

    let package = nox(dir.path(), &["pack", "hello", "-o", "dist"]);
    let package = package.trim();
    assert!(
        package.ends_with("org.noxerve.example.hello-0.1.0.nox"),
        "{package}"
    );
    let shown = nox(dir.path(), &["inspect", package]);
    assert!(
        shown.starts_with("org.noxerve.example.hello 0.1.0 (Hello)\n"),
        "{shown}"
    );
    assert!(shown.contains("\ndigest: blake3:"), "{shown}");
    assert!(shown.contains("  visitors (Map)"), "{shown}");

    let placed = nox(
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

    let out = Command::new(CARGO_NOX)
        .args(["nox", "inspect", "missing.nox"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("error: "));
}

fn noxerve_placement_salt(seed: &str) -> noxerve_placement::ClusterSalt {
    noxerve_placement::ClusterSalt::derive(seed.as_bytes())
}
