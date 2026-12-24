//! What the tests of `host-wasm` share: running the program, and waiting.

#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const HOST_WASM: &str = env!("CARGO_BIN_EXE_host-wasm");

/// How long a process may take to compile the component and start.
pub const STARTUP: Duration = Duration::from_secs(60);

/// A running `host-wasm`, killed if the test fails first.
pub struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    pub worker: u64,
    pub addr: String,
}

impl Running {
    pub fn start(package: &Path, data: &Path, join: Option<&str>) -> Self {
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

    /// Forgets the lines seen so far, so that [`Running::expect`] waits
    /// for a new one.
    pub fn forget(&mut self) {
        self.seen.clear();
    }

    pub fn expect(&mut self, prefix: &str, wait: Duration) -> String {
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
    pub fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// Closes standard input, which makes the process leave the group.
    pub fn leave(mut self) {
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

/// Waits until `done`, polling it every 100 ms, and gives the time it took.
pub async fn until<F: Future<Output = bool>>(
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
