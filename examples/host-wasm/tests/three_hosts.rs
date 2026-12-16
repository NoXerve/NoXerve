//! Three `host-wasm` processes host the hello component and form its
//! group. A client drives them through the client library: every worker
//! sees three, a session written on one is read on another, calls route by
//! key, a callable is invoked through another worker and relayed; then one
//! process is killed, the others drop it within the bound and keep serving.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use noxerve_runtime::client::{Client, Connect, Options, Returned};
use noxerve_runtime::{CALL_DEADLINE, Value};

const HOST_WASM: &str = env!("CARGO_BIN_EXE_host-wasm");
const SERVICE: &str = "org.noxerve.example.hello";

/// How long a process may take to compile the component and start.
const STARTUP: Duration = Duration::from_secs(60);

/// How long the others may take to drop a killed worker from their views:
/// `2 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` protocol periods of one
/// second, with `n = 3` (docs/placement.md).
const FAILURE_BOUND: Duration = Duration::from_secs(10);

/// A running `host-wasm`, killed if the test fails first.
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    worker: u64,
    addr: String,
}

impl Running {
    fn start(package: &Path, data: &Path, join: Option<&str>) -> Self {
        let mut command = Command::new(HOST_WASM);
        command.arg(package).arg("--data").arg(data);
        if let Some(addr) = join {
            command.args(["--join", addr]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("host-wasm starts");
        let stdout = child.stdout.take().unwrap();
        let stdin = child.stdin.take();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut running = Running {
            child,
            stdin,
            lines,
            seen: Vec::new(),
            worker: 0,
            addr: String::new(),
        };
        let worker = running.expect("worker: ", STARTUP);
        running.worker = worker["worker: ".len()..].parse().unwrap();
        let listen = running.expect("listen: ", STARTUP);
        running.addr = listen["listen: ".len()..].to_string();
        running
    }

    fn expect(&mut self, prefix: &str, wait: Duration) -> String {
        if let Some(line) = self.seen.iter().find(|l| l.starts_with(prefix)) {
            return line.clone();
        }
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if line.starts_with(prefix) {
                        return line;
                    }
                }
                Err(_) => panic!("no line {prefix:?}; saw {:#?}", self.seen),
            }
        }
    }

    /// Kills the process at once, as a crash would.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// Closes standard input, which makes the process leave the group.
    fn leave(mut self) {
        drop(self.stdin.take());
        self.expect("left the group", Duration::from_secs(10));
        let status = self.child.wait().unwrap();
        assert!(status.success(), "host-wasm exited with {status}");
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Packs the hello component that the runtime's tests use.
fn package(dir: &Path) -> PathBuf {
    let testdata =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/noxerve-runtime/testdata");
    let src = dir.join("hello");
    std::fs::create_dir(&src).unwrap();
    std::fs::copy(testdata.join("hello.wasm"), src.join("service.wasm")).unwrap();
    std::fs::copy(testdata.join("hello.toml"), src.join("manifest.toml")).unwrap();
    noxerve_pkg::pack(&src, &dir.join("dist")).unwrap()
}

async fn call_with(addr: &str, function: &str, args: Vec<Value>, options: &Options) -> Returned {
    let mut c = Client::connect(addr, &Connect::default()).await.unwrap();
    let r = c.call_with(function, args, &[], options).await.unwrap();
    c.close().await;
    r
}

async fn call(addr: &str, function: &str, args: Vec<Value>) -> Value {
    call_with(addr, function, args, &Options::default())
        .await
        .value
}

/// The worker that answered, and the workers it sees.
async fn whoami(addr: &str, options: &Options) -> (u64, Vec<u64>) {
    let Value::Map(info) = call_with(addr, "greet.whoami", vec![], options).await.value else {
        panic!("whoami returns a record")
    };
    let id = |v: &Value| match v {
        Value::Int(n) => *n as u64,
        other => panic!("not an id: {other:?}"),
    };
    let Value::List(peers) = &info["peers"] else {
        panic!("peers is a list")
    };
    let mut peers: Vec<u64> = peers.iter().map(id).collect();
    peers.sort_unstable();
    (id(&info["worker"]), peers)
}

async fn until<F: Future<Output = bool>>(
    what: &str,
    limit: Duration,
    mut done: impl FnMut() -> F,
) -> Duration {
    let start = Instant::now();
    while !done().await {
        assert!(start.elapsed() < limit, "not within {limit:?}: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    start.elapsed()
}

#[tokio::test(flavor = "multi_thread")]
async fn three_hosts_form_hello_group() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let package = package(dir.path());

    // Three processes: the second and third join through the first.
    let w1 = Running::start(&package, &dir.path().join("h1"), None);
    let w2 = Running::start(&package, &dir.path().join("h2"), Some(&w1.addr));
    let mut w3 = Running::start(&package, &dir.path().join("h3"), Some(&w1.addr));
    let mut all = vec![w1.worker, w2.worker, w3.worker];
    all.sort_unstable();
    for w in [&w1, &w2, &w3] {
        until(
            "every worker sees three",
            Duration::from_secs(20),
            || async { whoami(&w.addr, &Options::default()).await == (w.worker, all.clone()) },
        )
        .await;
    }
    w3.expect("event: 3 worker(s) in view", Duration::from_secs(5));

    // A session on worker 1 records a visitor in the replicated map;
    // worker 2 reads it.
    let session = call(
        &w1.addr,
        "greet.[constructor]session",
        vec![Value::Text("ada".into())],
    )
    .await;
    assert_eq!(
        session,
        Value::Map([("ok".to_string(), Value::Text("session:1".into()))].into())
    );
    until(
        "worker 2 reads the visitor",
        Duration::from_secs(10),
        || async {
            call(&w2.addr, "greet.seen", vec![Value::Text("ada".into())]).await
                == Value::Int(w1.worker as i64)
        },
    )
    .await;

    // A key that placement gives to worker 1, called through worker 2. The
    // group's seed is the service id: the first worker started it without
    // another.
    let salt = noxerve_placement::ClusterSalt::derive(SERVICE.as_bytes());
    let view = noxerve_placement::View::new(0, all.clone());
    let key = (0..)
        .map(|i| format!("key-{i}"))
        .find(|k| {
            noxerve_placement::place(&salt, &view, SERVICE.as_bytes(), k.as_bytes(), 1)
                == [w1.worker]
        })
        .unwrap();
    let by_key = Options {
        key: Some(key.clone().into_bytes()),
        ..Options::default()
    };
    assert_eq!(whoami(&w2.addr, &by_key).await.0, w1.worker);

    // Worker 1's greeter, through worker 2: lent to the client by proxy,
    // and invoked through worker 2.
    let greeting = Value::Text(format!("hello from worker {}", w1.worker));
    let mut c = Client::connect(&w2.addr, &Connect::default())
        .await
        .unwrap();
    let greeter = c
        .call_with("greet.greeter", vec![], &[], &by_key)
        .await
        .unwrap();
    let [lent] = greeter.callables[..] else {
        panic!("{greeter:?}")
    };
    assert_eq!(lent.name.owner, w1.worker);
    let got = c
        .invoke(&lent, Value::Null, &[], CALL_DEADLINE)
        .await
        .unwrap();
    assert_eq!(got.value, greeting);
    c.close().await;
    // Worker 2 gets it with a call to worker 1 and invokes it itself.
    assert_eq!(
        call(&w2.addr, "greet.relay", vec![Value::Int(w1.worker as i64)]).await,
        Value::Map([("ok".to_string(), greeting)].into())
    );

    // Worker 1 crashes. The others drop it within the bound and keep
    // serving, the key included.
    let gone = w1.worker;
    w1.kill();
    let rest: Vec<u64> = all.iter().copied().filter(|&w| w != gone).collect();
    let took = until("both drop worker 1", FAILURE_BOUND, || async {
        whoami(&w2.addr, &Options::default()).await.1 == rest
            && whoami(&w3.addr, &Options::default()).await.1 == rest
    })
    .await;
    eprintln!("worker 1 left both views {took:?} after it was killed");
    w3.expect(&format!("event: failed {gone}"), Duration::from_secs(1));
    assert_eq!(
        call(
            &w3.addr,
            "greet.echo",
            vec![Value::Text("still here".into())]
        )
        .await,
        Value::Text("still here".into())
    );
    let idempotent = Options {
        idempotent: true,
        ..by_key
    };
    let (answered, _) = whoami(&w3.addr, &idempotent).await;
    assert!(rest.contains(&answered), "{answered}");
    assert_eq!(
        call(&w3.addr, "greet.seen", vec![Value::Text("ada".into())]).await,
        Value::Int(gone as i64)
    );
    w2.leave();
    w3.expect(
        &format!(
            "event: left {}",
            rest.iter().find(|&&w| w != w3.worker).unwrap()
        ),
        Duration::from_secs(5),
    );
    w3.leave();
    eprintln!("took {:?}", started.elapsed());
}
