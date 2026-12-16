//! End to end, through the `noxerve` binary: pack the hello service,
//! install it, run a worker and call it over its link; then run three
//! workers that form a group, and route calls, callables and state
//! between them.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const NOXERVE: &str = env!("CARGO_BIN_EXE_noxerve");

/// How long a worker may take to compile and start.
const STARTUP: Duration = Duration::from_secs(120);

fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../noxerve-runtime/testdata")
}

/// Runs `noxerve` with `args` in `dir`, expects success, returns stdout.
fn noxerve(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(NOXERVE)
        .current_dir(dir)
        .args(args)
        .output()
        .expect("noxerve runs");
    assert!(
        out.status.success(),
        "noxerve {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("UTF-8 output")
}

/// A running `noxerve run`, killed if the test fails before stopping it.
struct Running {
    child: Option<Child>,
    lines: mpsc::Receiver<String>,
    worker: u64,
    peer: String,
    addr: String,
}

impl Running {
    fn start(dir: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(NOXERVE)
            .current_dir(dir)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("noxerve run starts");
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut running = Running {
            child: Some(child),
            lines,
            worker: 0,
            peer: String::new(),
            addr: String::new(),
        };
        loop {
            let line = running
                .lines
                .recv_timeout(STARTUP)
                .expect("the worker prints where it listens");
            if let Some(id) = line.strip_prefix("worker: ") {
                running.worker = id.trim().parse().unwrap();
            } else if let Some(peer) = line.strip_prefix("peer: ") {
                running.peer = peer.trim().to_string();
            } else if let Some(addr) = line.strip_prefix("listen: ") {
                running.addr = addr.trim().to_string();
                break;
            }
        }
        assert_ne!(running.worker, 0);
        assert_eq!(running.peer.len(), 64);
        running
    }

    /// Kills the worker at once, as a crash would.
    fn kill(mut self) {
        let mut child = self.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// Stops the worker as Ctrl-C would, and checks that it stopped
    /// cleanly. Where there are no signals to send, it is killed.
    fn stop(mut self) {
        let mut child = self.child.take().unwrap();
        if cfg!(unix) {
            let sent = Command::new("kill")
                .args(["-INT", &child.id().to_string()])
                .status()
                .expect("kill runs");
            assert!(sent.success());
            let status = child.wait().unwrap();
            assert!(status.success(), "the worker exited with {status}");
            let rest: Vec<String> = self.lines.iter().collect();
            assert!(rest.iter().any(|l| l == "stopped"), "{rest:?}");
        } else {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Calls the worker and checks it, over the link at `w.addr`.
fn exercise(dir: &Path, w: &Running) {
    let addr = w.addr.as_str();
    assert_eq!(
        noxerve(dir, &["call", addr, "greet.echo", "\"hello\""]),
        "\"hello\"\n"
    );
    // The full interface name works too, and the worker can be pinned.
    assert_eq!(
        noxerve(
            dir,
            &[
                "call",
                "--peer",
                &w.peer,
                addr,
                "example:hello/greet@0.1.0.echo",
                "\"pinned\""
            ]
        ),
        "\"pinned\"\n"
    );
    let whoami = json(&noxerve(dir, &["call", addr, "greet.whoami"]));
    assert_eq!(
        whoami,
        serde_json::json!({"worker": w.worker, "peers": [w.worker]})
    );
    // A session stays open while the client's connection does.
    assert_eq!(
        noxerve(
            dir,
            &["call", addr, "greet.[constructor]session", "\"ada\""]
        ),
        "{\"ok\":\"session:1\"}\n"
    );
    let functions = noxerve(dir, &["call", addr, "--list"]);
    assert!(functions.lines().any(|f| f == "greet.echo"), "{functions}");

    // A callable prints as an opaque handle, and can be invoked.
    let greeter = noxerve(dir, &["call", addr, "greet.greeter"]);
    assert!(greeter.starts_with("\"callable:"), "{greeter}");
    assert_eq!(
        noxerve(dir, &["call", addr, "greet.greeter", "--invoke", "null"]),
        format!("\"hello from worker {}\"\n", w.worker)
    );

    // Failures go to stderr, with a failing exit status.
    let wrong_peer = "0".repeat(64);
    for args in [
        vec!["call", addr, "greet.nope"],
        vec!["call", addr, "greet.echo", "1"],
        vec!["call", "--peer", &wrong_peer, addr, "greet.echo", "\"x\""],
    ] {
        let out = Command::new(NOXERVE)
            .current_dir(dir)
            .args(&args)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?} should fail");
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("error: "));
    }
}

/// A temporary directory with the hello service's sources in `hello/`.
fn workdir() -> tempfile::TempDir {
    // Unix socket paths are short (about 100 bytes), and the default
    // temporary directory of macOS is long.
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let dir = tempfile::tempdir_in(base).unwrap();
    let src = dir.path().join("hello");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(testdata().join("hello.wasm"), src.join("service.wasm")).unwrap();
    std::fs::copy(testdata().join("hello.toml"), src.join("manifest.toml")).unwrap();
    dir
}

#[test]
fn install_run_and_call_the_hello_service() {
    let dir = workdir();
    let dir = dir.path();
    let package = noxerve(dir, &["pack", "hello", "-o", "dist"]);
    let package = package.trim();
    let installed = noxerve(dir, &["--data-dir", "data", "install", package]);
    assert!(
        installed.starts_with("installed org.noxerve.example.hello 0.1.0\ndigest: blake3:"),
        "{installed}"
    );
    let digest = installed.lines().nth(1).unwrap()["digest: ".len()..].to_string();
    let again = noxerve(dir, &["--data-dir", "data", "install", package]);
    assert_eq!(
        again,
        format!("already installed org.noxerve.example.hello 0.1.0\ndigest: {digest}\n")
    );

    // The default link: a Unix socket on Unix, QUIC elsewhere.
    let w = Running::start(
        dir,
        &["--data-dir", "data", "run", "org.noxerve.example.hello"],
    );
    let expected_scheme = if cfg!(unix) { "unix://" } else { "quic://" };
    assert!(w.addr.starts_with(expected_scheme), "{}", w.addr);
    exercise(dir, &w);
    let (worker, peer) = (w.worker, w.peer.clone());
    w.stop();

    // QUIC, with the service named by its digest. The worker keeps its
    // peer key, and so its id.
    let w = Running::start(
        dir,
        &[
            "--data-dir",
            "data",
            "run",
            &digest,
            "--listen",
            "quic://127.0.0.1:0",
        ],
    );
    assert!(w.addr.starts_with("quic://127.0.0.1:"), "{}", w.addr);
    assert_eq!((w.worker, w.peer.as_str()), (worker, peer.as_str()));
    exercise(dir, &w);
    w.stop();
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{text:?}: {e}"))
}

/// The ids of the workers that the worker at `addr` sees.
fn peers(dir: &Path, addr: &str) -> Vec<u64> {
    let whoami = json(&noxerve(dir, &["call", addr, "greet.whoami"]));
    let mut peers: Vec<u64> = whoami["peers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_u64().unwrap())
        .collect();
    peers.sort_unstable();
    peers
}

/// Polls `done` every 100 ms until it holds; returns how long that took.
fn until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "not within {limit:?}: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
    start.elapsed()
}

/// How long the other workers may take to drop a crashed worker from their
/// views: `2 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` protocol periods of
/// one second, with `n = 3` (docs/placement.md).
const FAILURE_BOUND: Duration = Duration::from_secs(10);

#[test]
fn three_workers_form_a_group_and_route_between_them() {
    let dir = workdir();
    let dir = dir.path();
    let package = noxerve(dir, &["pack", "hello", "-o", "dist"]);
    noxerve(dir, &["--data-dir", "data", "install", package.trim()]);
    let service = "org.noxerve.example.hello";

    // Three workers: the second and third join through the first.
    let w1 = Running::start(dir, &["--data-dir", "data", "run", service]);
    let join = [
        "--data-dir",
        "data",
        "run",
        service,
        "--worker",
        "new",
        "--join",
    ];
    let w2 = Running::start(dir, &[&join[..], &[w1.addr.as_str()]].concat());
    let w3 = Running::start(dir, &[&join[..], &[w1.addr.as_str()]].concat());
    let mut all = vec![w1.worker, w2.worker, w3.worker];
    all.sort_unstable();
    for w in [&w1, &w2, &w3] {
        until("every worker sees three", Duration::from_secs(20), || {
            peers(dir, &w.addr) == all
        });
    }
    for w in [&w1, &w2, &w3] {
        let whoami = json(&noxerve(dir, &["call", &w.addr, "greet.whoami"]));
        assert_eq!(whoami["worker"], w.worker);
    }

    // A session on worker 1 records a visitor in the replicated map;
    // worker 2 reads it.
    assert_eq!(
        noxerve(
            dir,
            &["call", &w1.addr, "greet.[constructor]session", "\"ada\""]
        ),
        "{\"ok\":\"session:1\"}\n"
    );
    until(
        "worker 2 reads the visitor",
        Duration::from_secs(10),
        || noxerve(dir, &["call", &w2.addr, "greet.seen", "\"ada\""]) == format!("{}\n", w1.worker),
    );

    // A key that placement gives to worker 1, called through worker 2.
    let salt = noxerve_runtime::Settings::local().salt();
    let view = noxerve_placement::View::new(0, all.clone());
    let key = (0..)
        .map(|i| format!("key-{i}"))
        .find(|k| {
            noxerve_placement::place(&salt, &view, service.as_bytes(), k.as_bytes(), 1)
                == [w1.worker]
        })
        .unwrap();
    let whoami = json(&noxerve(
        dir,
        &["call", &w2.addr, "--key", &key, "greet.whoami"],
    ));
    assert_eq!(whoami["worker"], w1.worker);

    // Worker 1's greeter, through worker 2: lent to the client by proxy,
    // and invoked through worker 2.
    let greeting = format!("\"hello from worker {}\"\n", w1.worker);
    assert_eq!(
        noxerve(
            dir,
            &[
                "call",
                &w2.addr,
                "--key",
                &key,
                "greet.greeter",
                "--invoke",
                "null"
            ]
        ),
        greeting
    );
    // Worker 2 gets it with a peer call and invokes it itself.
    assert_eq!(
        noxerve(
            dir,
            &["call", &w2.addr, "greet.relay", &w1.worker.to_string()]
        ),
        format!("{{\"ok\":{}}}\n", greeting.trim())
    );

    // Worker 1 crashes. The others drop it within the bound and keep
    // serving, the key included.
    let gone = w1.worker;
    w1.kill();
    let rest: Vec<u64> = all.iter().copied().filter(|&w| w != gone).collect();
    let took = until("both drop worker 1", FAILURE_BOUND, || {
        peers(dir, &w2.addr) == rest && peers(dir, &w3.addr) == rest
    });
    eprintln!("worker 1 left both views {took:?} after it was killed");
    assert_eq!(
        noxerve(dir, &["call", &w3.addr, "greet.echo", "\"still here\""]),
        "\"still here\"\n"
    );
    let whoami = json(&noxerve(
        dir,
        &[
            "call",
            &w3.addr,
            "--key",
            &key,
            "--idempotent",
            "greet.whoami",
        ],
    ));
    assert!(
        rest.contains(&whoami["worker"].as_u64().unwrap()),
        "{whoami}"
    );
    assert_eq!(
        noxerve(dir, &["call", &w3.addr, "greet.seen", "\"ada\""]),
        format!("{gone}\n")
    );
    w2.stop();
    w3.stop();
}
