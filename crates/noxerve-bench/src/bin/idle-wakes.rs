//! How often an idle worker wakes a processor, by thread.
//!
//! ```text
//! # One worker by itself, one with the WebAssembly engine, one of a group of 30
//! cargo run --release -p noxerve-bench --bin idle-wakes
//! cargo run --release -p noxerve-bench --bin idle-wakes -- --engine
//! cargo run --release -p noxerve-bench --bin idle-wakes -- --workers 30
//! ```
//!
//! Each worker is a process of its own, with one thread for its tasks, one
//! object of each kind of state, and a hold that nobody asks for. Nobody
//! calls it. A thread that has nothing to do sleeps, so the times it gave
//! its processor away by itself are the times it was woken. Linux counts
//! them for each thread (`voluntary_ctxt_switches`); elsewhere the program
//! only runs, for the tools of that system to look at.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use noxerve_runtime::Worker;
use noxerve_runtime::host::Host;

const SERVICE: &str = "org.noxerve.bench.idle";

/// How long the group is left alone before the count: its joins are over,
/// and what they set off.
const SETTLE: Duration = Duration::from_secs(40);

#[derive(Default)]
struct Args {
    workers: usize,
    engine: bool,
    seconds: u64,
    /// The worker to join through, for a process that is not measured.
    join: Option<String>,
}

fn args() -> Args {
    let mut found = Args {
        workers: 1,
        seconds: 60,
        ..Args::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().expect("a value");
        match flag.as_str() {
            "--workers" => found.workers = value().parse().expect("a number of workers"),
            "--seconds" => found.seconds = value().parse().expect("a number of seconds"),
            "--engine" => found.engine = true,
            "--join" => found.join = Some(value()),
            other => panic!("unknown argument {other}"),
        }
    }
    found
}

fn main() {
    let args = args();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("tasks")
        .enable_all()
        .build()
        .expect("a runtime");
    let mut builder = Worker::builder(SERVICE)
        .listen("quic://127.0.0.1:0")
        .admit_any()
        .map("notes")
        .register("topic")
        .blob("files")
        .hold("lead");
    if let Some(join) = &args.join {
        builder = builder.join(join);
    }
    let worker = runtime.block_on(async { builder.start().await.expect("a worker") });
    if args.join.is_some() {
        // Until the process that is measured ends.
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        return;
    }

    let address = worker.addrs().swap_remove(0);
    let others: Vec<Child> = (1..args.workers).map(|_| other(&address)).collect();
    while worker.peers().len() < args.workers {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _engine = args.engine.then(|| Host::new(None).expect("an engine"));
    std::thread::sleep(SETTLE);

    let before = switches();
    std::thread::sleep(Duration::from_secs(args.seconds));
    let after = switches();
    let mut out = std::io::stdout().lock();
    let with = if args.engine { " and the engine" } else { "" };
    let _ = writeln!(
        out,
        "{} workers{with}, process {}: times one worker is woken in a second",
        args.workers,
        std::process::id()
    );
    for ((id, name), count) in after {
        let woken = count - before.get(&(id, name.clone())).unwrap_or(&0);
        let _ = writeln!(out, "{:8.1}  {name}", woken as f64 / args.seconds as f64);
    }
    for mut other in others {
        drop(other.stdin.take());
        let _ = other.wait();
    }
}

/// Another worker of the group, in a process of its own.
fn other(address: &str) -> Child {
    let program = std::env::current_exe().expect("this program");
    let mut command = Command::new(program);
    command.args(["--join", address]).stdin(Stdio::piped());
    command.spawn().expect("another worker")
}

/// How often each thread of this process gave its processor away by itself,
/// by the thread's id and name.
fn switches() -> BTreeMap<(String, String), u64> {
    let threads = std::fs::read_dir("/proc/self/task");
    let threads = threads.into_iter().flatten().flatten();
    let read = threads.filter_map(|thread| {
        let status = std::fs::File::open(thread.path().join("status")).ok()?;
        let (mut name, mut count) = (None, None);
        for line in BufReader::new(status).lines().map_while(Result::ok) {
            match line.split_once(':') {
                Some(("Name", value)) => name = Some(value.trim().to_string()),
                Some(("voluntary_ctxt_switches", value)) => count = value.trim().parse().ok(),
                _ => {}
            }
        }
        let id = thread.file_name().to_string_lossy().into_owned();
        Some(((id, name?), count?))
    });
    read.collect()
}
