//! Two `pair` processes, end to end: admission refuses a wrong secret, the
//! two join, call each other both ways, lend callables, share a map and a
//! register, announce an update, and one leaves. A client drives them
//! through the client library.

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use noxerve_runtime::client::{Client, ClientError, Connect};
use noxerve_runtime::{RefusedReason, SharedSecret, Value};

const PAIR: &str = env!("CARGO_BIN_EXE_pair");
const SECRET: &str = "open sesame, the shared secret";

/// A running `pair`, killed if the test fails first.
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    worker: u64,
    addr: String,
}

impl Running {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new(PAIR)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("pair starts");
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
        let worker = running.expect("worker: ");
        running.worker = worker["worker: ".len()..].parse().unwrap();
        let listen = running.expect("listen: ");
        running.addr = listen["listen: ".len()..].to_string();
        running
    }

    /// Waits for a line that starts with `prefix`, and returns it.
    fn expect(&mut self, prefix: &str) -> String {
        if let Some(line) = self.seen.iter().find(|l| l.starts_with(prefix)) {
            return line.clone();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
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

    /// Closes standard input, which makes the process leave the group, and
    /// waits for it to exit cleanly.
    fn leave(mut self) {
        drop(self.stdin.take());
        self.expect("left the group");
        let status = self.child.wait().unwrap();
        assert!(status.success(), "pair exited with {status}");
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn client(addr: &str) -> Client {
    Client::connect(
        addr,
        &Connect {
            secret: Some(SharedSecret::new(SECRET).unwrap()),
            ..Connect::default()
        },
    )
    .await
    .unwrap()
}

async fn call(addr: &str, function: &str, args: Vec<Value>) -> Value {
    let mut c = client(addr).await;
    let value = c.call(function, args).await.unwrap().value;
    c.close().await;
    value
}

#[tokio::test(flavor = "multi_thread")]
async fn two_processes_pair() {
    let started = Instant::now();
    let mut ada = Running::start(&["--name", "ada", "--secret", SECRET]);

    // A wrong secret: the worker refuses, and the process exits with why.
    let eve = Command::new(PAIR)
        .args([
            "--name",
            "eve",
            "--secret",
            "a wrong guess of the secret",
            "--join",
            &ada.addr,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!eve.status.success());
    let why = String::from_utf8_lossy(&eve.stderr);
    assert!(
        why.contains("refused the join (denied): wrong secret"),
        "{why}"
    );
    ada.expect("refuse worker ");

    let mut bob = Running::start(&["--name", "bob", "--secret", SECRET, "--join", &ada.addr]);
    bob.expect("joined through ");
    let (a, b) = (ada.worker, bob.worker);

    // Both see the join, call each other, borrow each other's counter,
    // and read each other's note; then each sees the other's update.
    for (me, peer, peer_name, my_name) in [(&mut ada, b, "bob", "ada"), (&mut bob, a, "ada", "bob")]
    {
        me.expect(&format!("event: joined {peer} name={peer_name}"));
        me.expect(&format!(
            "call {peer} pair.hello: hello {my_name}, from {peer_name}"
        ));
        me.expect(&format!("invoke callable:{peer}/1: 1, 2"));
        me.expect(&format!(
            "map notes[{peer_name}] = \"{peer_name} was here\""
        ));
        me.expect("register topic = \"set by ");
        me.expect(&format!(
            "event: updated {peer} name={peer_name} status=ready"
        ));
    }

    // A client without the secret is refused; with it, it calls both.
    let mut stranger = Client::connect(&ada.addr, &Connect::default())
        .await
        .unwrap();
    let refused = stranger.call("pair.peers", vec![]).await.unwrap_err();
    assert!(
        matches!(
            refused,
            ClientError::Refused {
                reason: RefusedReason::Denied,
                ..
            }
        ),
        "{refused}"
    );
    let both = Value::List(
        [a.min(b), a.max(b)]
            .into_iter()
            .map(|w| Value::Int(w as i64))
            .collect(),
    );
    assert_eq!(call(&ada.addr, "pair.peers", vec![]).await, both);
    assert_eq!(call(&bob.addr, "pair.peers", vec![]).await, both);

    // Calls go both ways, through each worker.
    assert_eq!(
        call(&ada.addr, "pair.ask", vec![Value::Int(b as i64)]).await,
        Value::Text("hello ada, from bob".into())
    );
    assert_eq!(
        call(&bob.addr, "pair.ask", vec![Value::Int(a as i64)]).await,
        Value::Text("hello bob, from ada".into())
    );

    // Callables: a worker borrows the other's counter; a client borrows
    // one and invokes it.
    assert_eq!(
        call(&ada.addr, "pair.borrow", vec![Value::Int(b as i64)]).await,
        Value::Int(3)
    );
    let mut c = client(&bob.addr).await;
    let counter = c.call("pair.counter", vec![]).await.unwrap();
    let [lent] = counter.callables[..] else {
        panic!("{counter:?}")
    };
    assert_eq!(lent.name.owner, b);
    let got = c
        .invoke(&lent, Value::Null, &[], Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(got.value, Value::Int(4));
    c.close().await;

    // State: each reads the other's note in the map, and the register.
    assert_eq!(
        call(&ada.addr, "pair.note", vec![Value::Text("bob".into())]).await,
        Value::Text("bob was here".into())
    );
    assert_eq!(
        call(&bob.addr, "pair.note", vec![Value::Text("ada".into())]).await,
        Value::Text("ada was here".into())
    );
    let topic = call(&ada.addr, "pair.topic", vec![]).await;
    assert_eq!(topic, call(&bob.addr, "pair.topic", vec![]).await);
    assert!(
        matches!(&topic, Value::Text(t) if t.starts_with("set by ")),
        "{topic:?}"
    );

    // Bob leaves; Ada sees it.
    bob.leave();
    ada.expect(&format!("event: left {b}"));
    assert_eq!(
        call(&ada.addr, "pair.peers", vec![]).await,
        Value::List(vec![Value::Int(a as i64)])
    );
    ada.leave();
    eprintln!("took {:?}", started.elapsed());
}
