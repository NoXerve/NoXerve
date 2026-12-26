//! `cargo noxerve threshold sign` never signs twice with one pair of
//! nonces, even when their file comes back after it removed it.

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

/// The hello package, with `description` in its manifest: one package per
/// description, each with a digest of its own.
fn package(dir: &Path, name: &str, description: &str) -> String {
    let testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("../noxerve-runtime/testdata");
    let src = dir.join(name);
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(hello_wasm(), src.join("service.wasm")).unwrap();
    let manifest = std::fs::read_to_string(testdata.join("hello.toml"))
        .unwrap()
        .replace("\r\n", "\n");
    let at = manifest.find("description = ").unwrap();
    let end = at + manifest[at..].find('\n').unwrap();
    let manifest = format!(
        "{}description = \"{description}\"{}",
        &manifest[..at],
        &manifest[end..]
    );
    std::fs::write(src.join("manifest.toml"), manifest).unwrap();
    let out = format!("dist-{name}");
    cargo_noxerve(dir, &["pack", name, "-o", &out])
        .trim()
        .to_string()
}

fn sign(dir: &Path, share: &str, nonces: &str, request: &str, out: &str) -> std::process::Output {
    run(
        dir,
        &[
            "threshold",
            "sign",
            "--share",
            share,
            "--nonces",
            nonces,
            "--request",
            request,
            "-o",
            out,
        ],
    )
}

/// A holder signs one request; its nonces file then comes back, as a crash
/// or a backup could bring it, and a coordinator puts the same commitment
/// into a request for another package. A new run of the tool, which reads
/// only what is on disk, refuses to sign it.
#[test]
fn nonces_that_come_back_are_refused_after_a_restart() {
    if skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let first = package(d, "first", "The first package.");
    let second = package(d, "second", "The second package.");
    cargo_noxerve(d, &["threshold", "deal", "-k", "2", "-n", "3", "-o", "pub"]);
    for (share, nonces, commitment) in [
        ("pub/holder-1.share", "n1", "c1"),
        ("pub/holder-2.share", "n2", "c2"),
    ] {
        cargo_noxerve(
            d,
            &[
                "threshold",
                "commit",
                "--share",
                share,
                "--nonces",
                nonces,
                "-o",
                commitment,
            ],
        );
    }
    let saved = std::fs::read(d.join("n1")).unwrap();
    for (package, request) in [(&first, "r1"), (&second, "r2")] {
        cargo_noxerve(
            d,
            &[
                "threshold",
                "request",
                "--record",
                "pub/key.record",
                "--package",
                package,
                "--commitment",
                "c1",
                "--commitment",
                "c2",
                "-o",
                request,
            ],
        );
    }

    let signed = sign(d, "pub/holder-1.share", "n1", "r1", "z1");
    assert!(
        signed.status.success(),
        "{}",
        String::from_utf8_lossy(&signed.stderr)
    );
    assert!(!d.join("n1").exists());
    let log = std::fs::read_to_string(d.join("pub/holder-1.share.used")).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(d.join("pub/holder-1.share.used")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    // The nonces come back.
    std::fs::write(d.join("n1"), &saved).unwrap();
    let again = sign(d, "pub/holder-1.share", "n1", "r2", "z1b");
    assert!(
        !again.status.success(),
        "signed twice with one pair of nonces"
    );
    let refusal = String::from_utf8_lossy(&again.stderr);
    assert!(
        refusal.contains("used for a signature already"),
        "{refusal}"
    );
    assert!(!d.join("z1b").exists());

    // Fresh nonces sign the second package.
    cargo_noxerve(
        d,
        &[
            "threshold",
            "commit",
            "--share",
            "pub/holder-1.share",
            "--nonces",
            "n1b",
            "-o",
            "c1b",
        ],
    );
    cargo_noxerve(
        d,
        &[
            "threshold",
            "request",
            "--record",
            "pub/key.record",
            "--package",
            &second,
            "--commitment",
            "c1b",
            "--commitment",
            "c2",
            "-o",
            "r3",
        ],
    );
    let signed = sign(d, "pub/holder-1.share", "n1b", "r3", "z1c");
    assert!(
        signed.status.success(),
        "{}",
        String::from_utf8_lossy(&signed.stderr)
    );
    let log = std::fs::read_to_string(d.join("pub/holder-1.share.used")).unwrap();
    assert_eq!(log.lines().count(), 2, "{log}");
}

/// A line that a crash cut short does not count, and the next line starts
/// on a line of its own.
#[test]
fn a_line_cut_short_is_ignored() {
    if skip() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let first = package(d, "first", "The first package.");
    cargo_noxerve(d, &["threshold", "deal", "-k", "2", "-n", "3", "-o", "pub"]);
    std::fs::write(d.join("pub/holder-1.share.used"), "0123abc").unwrap();
    for (share, nonces, commitment) in [
        ("pub/holder-1.share", "n1", "c1"),
        ("pub/holder-2.share", "n2", "c2"),
    ] {
        cargo_noxerve(
            d,
            &[
                "threshold",
                "commit",
                "--share",
                share,
                "--nonces",
                nonces,
                "-o",
                commitment,
            ],
        );
    }
    cargo_noxerve(
        d,
        &[
            "threshold",
            "request",
            "--record",
            "pub/key.record",
            "--package",
            &first,
            "--commitment",
            "c1",
            "--commitment",
            "c2",
            "-o",
            "r1",
        ],
    );
    let signed = sign(d, "pub/holder-1.share", "n1", "r1", "z1");
    assert!(
        signed.status.success(),
        "{}",
        String::from_utf8_lossy(&signed.stderr)
    );
    let log = std::fs::read_to_string(d.join("pub/holder-1.share.used")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert_eq!(lines[0], "0123abc");
    assert_eq!(lines[1].len(), 64, "{log}");
}

/// The hello component, which CI builds from source and names in
/// `NOXERVE_HELLO_WASM`; `make testdata` builds it for a local run.
fn hello_wasm() -> std::path::PathBuf {
    std::env::var_os("NOXERVE_HELLO_WASM")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            panic!("NOXERVE_HELLO_WASM names no component: `make testdata` builds it")
        })
}

/// Whether a test of the hello component is skipped: it was not built,
/// and the test does not run in CI, where a missing component fails it.
fn skip() -> bool {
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
