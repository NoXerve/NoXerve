//! `cargo noxerve pack`, `inspect`, `keygen`, `sign`, `verify`, `revoke` and
//! `place`, as cargo runs them.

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
    std::fs::copy(hello_wasm(), dir.path().join("service.wasm")).unwrap();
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
    if skip() {
        return;
    }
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
    if skip() {
        return;
    }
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
    if skip() {
        return;
    }
    let manifest = hello_manifest().replace(
        ECHO,
        "\"example:hello/greet@0.1.0#echo\" = \"usually-safe\"\n",
    );
    let err = pack_refused(&manifest);
    assert!(err.contains("unknown law `usually-safe`"), "{err}");
}

#[test]
fn packs_inspects_and_places() {
    if skip() {
        return;
    }
    let testdata = testdata();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hello");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(hello_wasm(), src.join("service.wasm")).unwrap();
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

/// The public key `keygen` printed.
fn public_key(keygen_output: &str) -> String {
    keygen_output
        .strip_prefix("public key: ")
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn signs_verifies_and_revokes() {
    if skip() {
        return;
    }
    let testdata = testdata();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("hello");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(hello_wasm(), src.join("service.wasm")).unwrap();
    std::fs::copy(testdata.join("hello.toml"), src.join("manifest.toml")).unwrap();

    let publisher = public_key(&cargo_noxerve(dir.path(), &["keygen", "publisher.key"]));
    let revoker = public_key(&cargo_noxerve(dir.path(), &["keygen", "revoker.key"]));
    let stranger = public_key(&cargo_noxerve(dir.path(), &["keygen", "stranger.key"]));
    assert_eq!(publisher.len(), 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("publisher.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // keygen never replaces a key.
    assert!(
        !run(dir.path(), &["keygen", "publisher.key"])
            .status
            .success()
    );

    // Unsigned at first.
    let package = cargo_noxerve(dir.path(), &["pack", "hello", "-o", "dist"]);
    let package = package.trim().to_string();
    let shown = cargo_noxerve(dir.path(), &["inspect", &package]);
    assert!(shown.contains("\nsigner: none (unsigned)\n"), "{shown}");
    let out = run(dir.path(), &["verify", &package, "--publisher", &publisher]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("refused (unsigned)"),
        "{out:?}"
    );

    // pack --sign writes the signature next to the package.
    let packed = cargo_noxerve(
        dir.path(),
        &["pack", "hello", "-o", "dist", "--sign", "publisher.key"],
    );
    assert_eq!(packed, format!("{package}\n{package}.sig\n"));
    let shown = cargo_noxerve(dir.path(), &["inspect", &package]);
    assert!(
        shown.contains(&format!("\nsigner: {publisher}\n")),
        "{shown}"
    );
    let digest = shown
        .lines()
        .find_map(|l| l.strip_prefix("digest: "))
        .unwrap()
        .to_string();
    let verified = cargo_noxerve(dir.path(), &["verify", &package, "--publisher", &publisher]);
    assert_eq!(verified, format!("{digest}\nsigned by {publisher}\n"));
    let out = run(dir.path(), &["verify", &package, "--publisher", &stranger]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("refused (unknown-publisher)"),
        "{out:?}"
    );

    // sign replaces the signature.
    let signed = cargo_noxerve(dir.path(), &["sign", &package, "--key", "stranger.key"]);
    assert_eq!(signed, format!("{package}.sig\nsigned by {stranger}\n"));
    cargo_noxerve(dir.path(), &["sign", &package, "--key", "publisher.key"]);

    // A revocation list of the package.
    let written = cargo_noxerve(
        dir.path(),
        &[
            "revoke",
            "--key",
            "revoker.key",
            "--epoch",
            "1",
            "--package",
            &digest,
            "-o",
            "revocations.nxv",
        ],
    );
    assert!(
        written.ends_with(&format!(
            "epoch 1: 1 package(s), 0 key(s), signed by {revoker}\n"
        )),
        "{written}"
    );
    let out = run(
        dir.path(),
        &[
            "verify",
            &package,
            "--publisher",
            &publisher,
            "--revocations",
            "revocations.nxv",
            "--revoker",
            &revoker,
        ],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("refused (package-revoked)"),
        "{out:?}"
    );
    // A list signed by a key that is not a revocation key is refused.
    let out = run(
        dir.path(),
        &[
            "verify",
            &package,
            "--publisher",
            &publisher,
            "--revocations",
            "revocations.nxv",
            "--revoker",
            &stranger,
        ],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("revocation list refused"),
        "{out:?}"
    );
    // A list that revokes only another key.
    cargo_noxerve(
        dir.path(),
        &[
            "revoke",
            "--key",
            "revoker.key",
            "--epoch",
            "2",
            "--revoke-key",
            &stranger,
            "-o",
            "revocations.nxv",
        ],
    );
    let verified = cargo_noxerve(
        dir.path(),
        &[
            "verify",
            &package,
            "--publisher",
            &publisher,
            "--revocations",
            "revocations.nxv",
            "--revoker",
            &revoker,
        ],
    );
    assert!(verified.ends_with("not revoked at epoch 2\n"), "{verified}");
}

fn noxerve_placement_salt(seed: &str) -> noxerve_placement::GroupSalt {
    noxerve_placement::GroupSalt::derive(seed.as_bytes())
}

/// The value after `prefix` on the line of `output` that starts with it.
fn line_value(output: &str, prefix: &str) -> String {
    output
        .lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no `{prefix}` in:\n{output}"))
        .to_string()
}

/// Signs `subject` (`--package <p>`, ...) with the holders `signers` of
/// the key in `keys/`, as each holder and the coordinator run it; returns
/// what `aggregate` printed.
fn threshold_sign(
    dir: &Path,
    record: &str,
    shares: &[&str],
    subject: &[&str],
    out: &[&str],
) -> String {
    let mut request = vec!["threshold", "request", "--record", record];
    request.extend(subject);
    let names: Vec<(String, String, String)> = (0..shares.len())
        .map(|i| (format!("n{i}"), format!("c{i}"), format!("z{i}")))
        .collect();
    for (share, (nonces, commitment, _)) in shares.iter().zip(&names) {
        cargo_noxerve(
            dir,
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
        request.extend(["--commitment", commitment]);
    }
    request.extend(["-o", "request"]);
    cargo_noxerve(dir, &request);
    let mut aggregate = vec![
        "threshold",
        "aggregate",
        "--record",
        record,
        "--request",
        "request",
    ];
    for (share, (nonces, _, signature)) in shares.iter().zip(&names) {
        let signed = cargo_noxerve(
            dir,
            &[
                "threshold",
                "sign",
                "--share",
                share,
                "--nonces",
                nonces,
                "--request",
                "request",
                "-o",
                signature,
            ],
        );
        assert!(signed.contains(" signed "), "{signed}");
        // The nonces are used up.
        assert!(!dir.join(nonces).exists());
        aggregate.extend(["--signature-share", signature]);
    }
    aggregate.extend(subject);
    aggregate.extend(out);
    cargo_noxerve(dir, &aggregate)
}

#[test]
fn threshold_keys_sign_packages_lists_and_credentials() {
    if skip() {
        return;
    }
    let testdata = testdata();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let src = d.join("hello");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(hello_wasm(), src.join("service.wasm")).unwrap();
    std::fs::copy(testdata.join("hello.toml"), src.join("manifest.toml")).unwrap();
    let package = cargo_noxerve(d, &["pack", "hello", "-o", "dist"])
        .trim()
        .to_string();

    // A publisher key of 2 of 3 holders, from a dealer.
    let dealt = cargo_noxerve(d, &["threshold", "deal", "-k", "2", "-n", "3", "-o", "pub"]);
    let publisher = line_value(&dealt, "public key: ");
    assert!(dealt.contains("threshold: 2 of 3\n"), "{dealt}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(d.join("pub/holder-1.share"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let shown = cargo_noxerve(d, &["threshold", "show", "pub/holder-2.share"]);
    assert!(shown.starts_with("key share of holder 2\n"), "{shown}");

    // Holders 1 and 3 sign the package.
    let signed = threshold_sign(
        d,
        "pub/key.record",
        &["pub/holder-1.share", "pub/holder-3.share"],
        &["--package", &package],
        &[],
    );
    assert!(signed.starts_with(&format!("{package}.sig\n")), "{signed}");
    assert!(signed.contains("with holders [1, 3]"), "{signed}");
    let verified = cargo_noxerve(d, &["verify", &package, "--publisher", "pub/key.record"]);
    assert!(
        verified.ends_with(&format!("signed by {publisher} (2 of 3)\n")),
        "{verified}"
    );
    // The signature is an ordinary one: the bare key verifies it too.
    let verified = cargo_noxerve(d, &["verify", &package, "--publisher", &publisher]);
    assert!(
        verified.ends_with(&format!("signed by {publisher}\n")),
        "{verified}"
    );
    let shown = cargo_noxerve(d, &["inspect", &package]);
    assert!(
        shown.contains(&format!("\nsigner: {publisher}\n")),
        "{shown}"
    );

    // k - 1 holders cannot make a request.
    cargo_noxerve(
        d,
        &[
            "threshold",
            "commit",
            "--share",
            "pub/holder-1.share",
            "--nonces",
            "n1",
            "-o",
            "c1",
        ],
    );
    let out = run(
        d,
        &[
            "threshold",
            "request",
            "--record",
            "pub/key.record",
            "--package",
            &package,
            "--commitment",
            "c1",
            "-o",
            "r1",
        ],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("1 holder(s) take part; the key needs 2"),
        "{out:?}"
    );
    // A share from a holder outside the request is refused, and a missing
    // one is named.
    cargo_noxerve(
        d,
        &[
            "threshold",
            "commit",
            "--share",
            "pub/holder-2.share",
            "--nonces",
            "n2",
            "-o",
            "c2",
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
            &package,
            "--commitment",
            "c1",
            "--commitment",
            "c2",
            "-o",
            "r12",
        ],
    );
    cargo_noxerve(
        d,
        &[
            "threshold",
            "sign",
            "--share",
            "pub/holder-1.share",
            "--nonces",
            "n1",
            "--request",
            "r12",
            "-o",
            "z1",
        ],
    );
    // Nonces are never used twice.
    let out = run(
        d,
        &[
            "threshold",
            "sign",
            "--share",
            "pub/holder-1.share",
            "--nonces",
            "n1",
            "--request",
            "r12",
            "-o",
            "z1b",
        ],
    );
    assert!(!out.status.success());
    cargo_noxerve(
        d,
        &[
            "threshold",
            "commit",
            "--share",
            "pub/holder-3.share",
            "--nonces",
            "n3",
            "-o",
            "c3",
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
            &package,
            "--commitment",
            "c1",
            "--commitment",
            "c3",
            "-o",
            "r13",
        ],
    );
    cargo_noxerve(
        d,
        &[
            "threshold",
            "sign",
            "--share",
            "pub/holder-3.share",
            "--nonces",
            "n3",
            "--request",
            "r13",
            "-o",
            "z3",
        ],
    );
    let out = run(
        d,
        &[
            "threshold",
            "aggregate",
            "--record",
            "pub/key.record",
            "--request",
            "r12",
            "--signature-share",
            "z1",
            "--signature-share",
            "z3",
            "--package",
            &package,
        ],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("holder 3 has no commitment in the request"),
        "{out:?}"
    );
    let out = run(
        d,
        &[
            "threshold",
            "aggregate",
            "--record",
            "pub/key.record",
            "--request",
            "r12",
            "--signature-share",
            "z1",
            "--package",
            &package,
        ],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no signature share from holder 2"),
        "{out:?}"
    );
    // A holder signs nothing but a package, a list or a credential.
    cargo_noxerve(
        d,
        &[
            "threshold",
            "commit",
            "--share",
            "pub/holder-2.share",
            "--nonces",
            "n2b",
            "-o",
            "c2b",
        ],
    );

    // An existing revocation key split 2 of 2 keeps its public key.
    let revoker = public_key(&cargo_noxerve(d, &["keygen", "revoker.key"]));
    let split = cargo_noxerve(
        d,
        &[
            "threshold",
            "split",
            "revoker.key",
            "-k",
            "2",
            "-n",
            "2",
            "-o",
            "rev",
        ],
    );
    assert_eq!(line_value(&split, "public key: "), revoker);
    let digest = line_value(&shown, "digest: ");
    let unsigned = cargo_noxerve(
        d,
        &[
            "revoke",
            "--signer",
            "rev/key.record",
            "--epoch",
            "1",
            "--package",
            &digest,
            "-o",
            "list.unsigned",
        ],
    );
    assert!(
        unsigned.contains(&format!("to be signed by {revoker} (2 of 2)")),
        "{unsigned}"
    );
    threshold_sign(
        d,
        "rev/key.record",
        &["rev/holder-1.share", "rev/holder-2.share"],
        &["--revocations", "list.unsigned"],
        &["-o", "list.nxv"],
    );
    let out = run(
        d,
        &[
            "verify",
            &package,
            "--publisher",
            "pub/key.record",
            "--revocations",
            "list.nxv",
            "--revoker",
            "rev/key.record",
        ],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("refused (package-revoked)"),
        "{out:?}"
    );

    // An issuer key made without a dealer, by three holders.
    for h in ["1", "2", "3"] {
        cargo_noxerve(
            d,
            &[
                "threshold",
                "dkg-start",
                "--holder",
                h,
                "-k",
                "2",
                "-n",
                "3",
                "--state",
                &format!("s{h}"),
                "-o",
                &format!("p{h}"),
            ],
        );
    }
    for h in ["1", "2", "3"] {
        cargo_noxerve(
            d,
            &[
                "threshold",
                "dkg-shares",
                "--state",
                &format!("s{h}"),
                "--round1",
                "p1",
                "--round1",
                "p2",
                "--round1",
                "p3",
                "--next-state",
                &format!("t{h}"),
                "-o",
                "dkg",
            ],
        );
    }
    let mut fingerprints = Vec::new();
    for h in [1, 2, 3] {
        let mut args: Vec<String> = [
            "threshold",
            "dkg-finish",
            "--state",
            &format!("t{h}"),
            "--round1",
            "p1",
            "--round1",
            "p2",
            "--round1",
            "p3",
        ]
        .map(String::from)
        .to_vec();
        for from in [1, 2, 3].into_iter().filter(|f| *f != h) {
            args.extend(["--round2".into(), format!("dkg/round2-{from}-to-{h}")]);
        }
        args.extend([
            "--share".into(),
            format!("issuer-{h}.share"),
            "--record".into(),
            format!("issuer-{h}.record"),
        ]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let done = cargo_noxerve(d, &args);
        fingerprints.push(line_value(&done, "record: "));
    }
    assert!(
        fingerprints.windows(2).all(|w| w[0] == w[1]),
        "{fingerprints:?}"
    );

    let prepared = cargo_noxerve(
        d,
        &[
            "credential",
            "prepare",
            "--issuer",
            "issuer-1.record",
            "--subject",
            "alice",
            "--group",
            "ops",
            "--epoch",
            "4",
            "-o",
            "alice.unsigned",
        ],
    );
    assert!(prepared.contains("subject(\"alice\")"), "{prepared}");
    threshold_sign(
        d,
        "issuer-1.record",
        &["issuer-2.share", "issuer-3.share"],
        &["--credential", "alice.unsigned"],
        &["-o", "alice.credential"],
    );
    let record = noxerve_credential::KeyRecord::from_bytes(
        &std::fs::read(d.join("issuer-1.record")).unwrap(),
    )
    .unwrap();
    let checker = noxerve_credential::Checker::new(
        noxerve_credential::TrustSet::from_roots([noxerve_credential::TrustRoot::from(&record)])
            .at_epoch(4),
        noxerve_credential::Policy::default(),
    );
    let verified = checker
        .verify(&std::fs::read(d.join("alice.credential")).unwrap())
        .unwrap();
    assert_eq!(verified.issuer(), record.key());

    // A request for the wrong key's message is refused.
    let out = run(
        d,
        &[
            "threshold",
            "request",
            "--record",
            "pub/key.record",
            "--credential",
            "alice.unsigned",
            "--commitment",
            "c2b",
            "--commitment",
            "c1",
            "-o",
            "bad",
        ],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("it is to be signed by"),
        "{out:?}"
    );
}

/// `pack --previous` and `inspect --previous`: a version that changes the
/// API or the declared state needs a version high enough for the change.
#[test]
fn pack_checks_the_previous_version() {
    if skip() {
        return;
    }
    let testdata = testdata();
    let dir = tempfile::tempdir().unwrap();
    let source = |name: &str, manifest: &str| {
        let src = dir.path().join(name);
        std::fs::create_dir(&src).unwrap();
        std::fs::copy(hello_wasm(), src.join("service.wasm")).unwrap();
        std::fs::write(src.join("manifest.toml"), manifest).unwrap();
    };
    let manifest = hello_manifest();
    source("v1", &manifest);
    let previous = cargo_noxerve(dir.path(), &["pack", "v1", "-o", "v1-dist"]);
    let previous = previous.trim();
    let version =
        |v: &str, m: &str| m.replace("version = \"0.1.0\"", &format!("version = \"{v}\""));
    let refused = |name: &str| {
        let out = run(
            dir.path(),
            &[
                "pack",
                name,
                "-o",
                &format!("{name}-dist"),
                "--previous",
                previous,
            ],
        );
        assert!(!out.status.success(), "{name} packed");
        assert!(!dir.path().join(format!("{name}-dist")).exists());
        String::from_utf8(out.stderr).unwrap()
    };

    // Removing the state is breaking: a new major version, which is 0.2.0
    // below 1.0.0.
    let without_state = manifest.replace("[state.visitors]\nkind = \"map\"\n", "");
    assert_ne!(without_state, manifest);
    source("drop-0.1.1", &version("0.1.1", &without_state));
    assert!(refused("drop-0.1.1").contains(
        "org.noxerve.example.hello: a breaking change needs a new major version, \
             and 0.1.0 to 0.1.1 is a new feature version"
    ));
    source("drop-0.2.0", &version("0.2.0", &without_state));
    let packed = cargo_noxerve(
        dir.path(),
        &["pack", "drop-0.2.0", "-o", "dist", "--previous", previous],
    );
    assert!(
        packed
            .starts_with("since 0.1.0: breaking change\n  breaking at state `visitors`: removed\n"),
        "{packed}"
    );
    assert!(
        packed
            .trim_end()
            .ends_with("org.noxerve.example.hello-0.2.0.nox")
    );

    // Adding state is compatible: a new feature version.
    let more_state = format!("{manifest}\n[state.greeted]\nkind = \"counter\"\n");
    source("add-0.1.0", &more_state);
    assert!(refused("add-0.1.0").contains(
        "a compatible change needs a new feature version, and 0.1.0 to 0.1.0 is the same version"
    ));
    source("add-0.1.1", &version("0.1.1", &more_state));
    let packed = cargo_noxerve(
        dir.path(),
        &["pack", "add-0.1.1", "-o", "dist", "--previous", previous],
    );
    assert!(
        packed.contains("compatible at state `greeted`: added"),
        "{packed}"
    );

    // A weaker law breaks the interface's callers. Its own version stays
    // 0.1.0 in the component, so no service version allows it.
    let weaker = version(
        "1.0.0",
        &manifest.replace(
            "\"example:hello/greet@0.1.0#echo\" = \"read-only\"",
            "\"example:hello/greet@0.1.0#echo\" = \"idempotent\"",
        ),
    );
    source("weaker", &weaker);
    let error = refused("weaker");
    assert!(
        error.contains(
            "example:hello/greet@0.1.0: a breaking change needs a new major version, \
             and 0.1.0 to 0.1.0 is the same version"
        ),
        "{error}"
    );

    // `inspect --previous` shows the change, and fails when it is refused.
    let package = dir.path().join("dist/org.noxerve.example.hello-0.2.0.nox");
    let package = package.to_str().unwrap();
    let shown = cargo_noxerve(dir.path(), &["inspect", package, "--previous", previous]);
    assert!(
        shown.contains("\nsince 0.1.0: breaking change\n  breaking at state `visitors`: removed\n"),
        "{shown}"
    );
    let out = run(dir.path(), &["inspect", previous, "--previous", package]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("version 0.1.0 is lower than 0.2.0"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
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
