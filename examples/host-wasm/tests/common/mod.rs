//! What the tests of `host-wasm` share: running the program, and waiting.

#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

const HOST_WASM: &str = env!("CARGO_BIN_EXE_host-wasm");

/// How many lines every `host-wasm` of the test has printed, and a wait
/// for the next: what [`next_line`] waits on.
static PRINTED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// Counts a line printed, and wakes those that wait for one.
fn printed() {
    *PRINTED.0.lock().unwrap() += 1;
    PRINTED.1.notify_all();
}

/// How many lines all the processes have printed so far.
pub fn lines_printed() -> u64 {
    *PRINTED.0.lock().unwrap()
}

/// Waits until some process prints a line after the first `seen`.
pub fn next_line(seen: u64) {
    let mut printed = PRINTED.0.lock().unwrap();
    while *printed <= seen {
        printed = PRINTED.1.wait(printed).unwrap();
    }
}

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
            .stderr(Stdio::piped())
            .spawn()
            .expect("host-wasm starts");
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stdin = child.stdin.take();
        let (tx, lines) = mpsc::channel();
        let errors = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
                printed();
            }
            // A process that exits wakes those that wait for its lines,
            // who then find its channel closed.
            drop(tx);
            printed();
        });
        // The component's log lines, which the test may count; they are
        // also shown as the test's own.
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("{line}");
                if errors.send(line).is_err() {
                    break;
                }
                printed();
            }
            drop(errors);
            printed();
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

    /// Waits until this worker's view holds `n` workers, as the last
    /// `event: N worker(s) in view` line it printed says. Only the event
    /// ends the wait.
    pub fn until_view(&mut self, n: usize) {
        loop {
            let last = self.seen.iter().rev().find_map(|line| {
                line.strip_prefix("event: ")?
                    .strip_suffix(" worker(s) in view")?
                    .parse::<usize>()
                    .ok()
            });
            if last == Some(n) {
                return;
            }
            let line = self.lines.recv().expect("host-wasm prints until it exits");
            self.seen.push(line);
        }
    }

    /// How many of the lines printed so far contain `what`. The process
    /// must still run.
    pub fn count(&mut self, what: &str) -> usize {
        loop {
            match self.lines.try_recv() {
                Ok(line) => self.seen.push(line),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("host-wasm prints until it exits, and it exited")
                }
            }
        }
        self.seen.iter().filter(|l| l.contains(what)).count()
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
