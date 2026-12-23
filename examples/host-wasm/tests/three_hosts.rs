//! Three `host-wasm` processes host the hello component and form its
//! group. A client drives them through the client library: every worker
//! sees three, a session written on one is read on another, calls route by
//! key, a callable is invoked through another worker and relayed, workers
//! take turns at a contended hold, and the runtime library keeps an assigned
//! hold on one worker, whose certificate a sink checks with the hosts' keys;
//! then one process is killed, the others drop it within the bound, keep
//! serving, and the assigned hold moves on.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use noxerve_runtime::client::{Client, Connect, Options, Returned};
use noxerve_runtime::replication::hold::Instance;
use noxerve_runtime::{
    CALL_DEADLINE, Fence, PeerKey, Token, Value, VoterSet, certificate_from_cbor,
};

const HOST_WASM: &str = env!("CARGO_BIN_EXE_host-wasm");
const SERVICE: &str = "org.noxerve.example.hello";

/// How long a process may take to compile the component and start.
const STARTUP: Duration = Duration::from_secs(60);

/// How long the others may take to drop a killed worker from their views:
/// `4 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` membership rounds of one
/// second, with `n = 3` (docs/placement.md).
const FAILURE_BOUND: Duration = Duration::from_secs(12);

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

/// A tenure of a hold, as `greet.leader` and `greet.take-turn` return it:
/// its token, its holder and its certificate's bytes.
fn tenure(v: &Value) -> (Token, u64, Vec<u8>) {
    let Value::Map(t) = v else {
        panic!("a tenure is a record: {v:?}")
    };
    let int = |k: &str| match &t[k] {
        Value::Int(n) => *n as u64,
        other => panic!("{k}: {other:?}"),
    };
    let Value::Bytes(certificate) = &t["certificate"] else {
        panic!("certificate: {:?}", t["certificate"])
    };
    (
        Token {
            epoch: int("epoch"),
            sequence: int("sequence"),
        },
        int("holder"),
        certificate.clone(),
    )
}

/// The tenure of `leader` that the worker at `addr` holds, if it does.
async fn leader(addr: &str) -> Option<(Token, u64, Vec<u8>)> {
    match call(addr, "greet.leader", vec![]).await {
        Value::Null => None,
        v => Some(tenure(&v)),
    }
}

/// One attempt at `turn` that a majority of the voters answered.
async fn take_turn(addr: &str) -> Result<(Token, u64, Vec<u8>), String> {
    loop {
        let Value::Map(r) = call(addr, "greet.take-turn", vec![]).await else {
            panic!("take-turn returns a result")
        };
        match (r.get("ok"), r.get("err")) {
            (Some(t), _) => return Ok(tenure(t)),
            (_, Some(Value::Text(e))) if e.contains("NoMajority") || e.contains("Recovering") => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            (_, Some(Value::Text(e))) => return Err(e.clone()),
            other => panic!("{other:?}"),
        }
    }
}

/// The public key of a host's worker, from its data directory.
fn public_key(data: &Path, worker: u64) -> [u8; 32] {
    let dir = data.join("workers").join(SERVICE).join(worker.to_string());
    PeerKey::load(dir.join("peer.key")).unwrap().public_key()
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

    // A sink outside the group pins the voters of `leader` and `turn`: all
    // three hosts, by their public keys.
    let data = |i: usize| dir.path().join(format!("h{i}"));
    let keys = [
        public_key(&data(1), w1.worker),
        public_key(&data(2), w2.worker),
        public_key(&data(3), w3.worker),
    ];
    let voters = |hold: &str| VoterSet::new(Instance::new(SERVICE, hold, "group", None), keys);

    // `leader` is assigned: the runtime library keeps it on one worker,
    // and tells that worker through its `holds` export.
    let start = Instant::now();
    let (holder, (token, named, bytes)) = loop {
        let mut held = Vec::new();
        for w in [&w1, &w2, &w3] {
            if let Some(t) = leader(&w.addr).await {
                held.push((w.worker, t));
            }
        }
        if held.len() == 1 {
            break held.pop().unwrap();
        }
        // While the hold settles on its first candidate, a former holder
        // may not have heard yet that it lost it: wait for one.
        assert!(start.elapsed() < STARTUP, "nobody holds leader");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(named, holder);
    let certificate = certificate_from_cbor(&bytes).expect("a certificate in CBOR");
    let mut sink: Fence<u64> = Fence::new(voters("leader"));
    assert_eq!(sink.accept(token, &certificate, 1), Ok(()));
    assert!(
        Fence::<u64>::new(voters("turn"))
            .accept(token, &certificate, 1)
            .is_err()
    );

    // Workers contend for `turn`: one holds it at a time, and the next
    // epoch goes to the next worker once the first ends its turn.
    let (t2, h2, _) = take_turn(&w2.addr).await.unwrap();
    assert_eq!(h2, w2.worker);
    let refused = take_turn(&w3.addr).await.unwrap_err();
    assert!(refused.contains(&w2.worker.to_string()), "{refused}");
    assert_eq!(
        call(&w2.addr, "greet.end-turn", vec![]).await,
        Value::Map([("ok".to_string(), Value::Null)].into())
    );
    let (t3, h3, c3) = take_turn(&w3.addr).await.unwrap();
    assert_eq!(h3, w3.worker);
    assert!(t3 > t2, "{t3:?} after {t2:?}");
    let mut turns: Fence<u64> = Fence::new(voters("turn"));
    assert_eq!(
        turns.accept(t3, &certificate_from_cbor(&c3).unwrap(), 3),
        Ok(())
    );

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
    let salt = noxerve_placement::GroupSalt::derive(SERVICE.as_bytes());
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
    // Worker 2 gets it with a call by the key, which reaches worker 1, and
    // invokes it itself.
    assert_eq!(
        call(&w2.addr, "greet.relay", vec![Value::Text(key.clone())]).await,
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
    // `leader` is on a live worker, under the first epoch or a newer one.
    let start = Instant::now();
    'moved: loop {
        for w in [&w2, &w3] {
            if let Some((t, _, bytes)) = leader(&w.addr).await {
                let c = certificate_from_cbor(&bytes).unwrap();
                assert!(t >= token, "{t:?} after {token:?}");
                assert_eq!(sink.raise(t, &c), Ok(()));
                break 'moved;
            }
        }
        assert!(start.elapsed() < STARTUP, "no live worker holds leader");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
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
