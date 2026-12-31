//! `pair`: an example program that embeds the NoXerve runtime library and
//! becomes a worker of the service `org.noxerve.example.pair`, written in
//! Rust, with no WebAssembly: it answers calls with its own functions.
//!
//! Run it twice. The first process starts a group; the second joins it
//! through the first:
//!
//! ```text
//! SECRET=$(openssl rand -hex 16)
//! pair --name ada --secret "$SECRET"
//! pair --name bob --secret "$SECRET" --join quic://127.0.0.1:<port>
//! ```
//!
//! Each process admits only peers that prove they hold the same secret,
//! workers and clients alike. It grants both joining and connecting, so a
//! client given it could join the group too, and a deployment gives its
//! clients a secret that grants connecting alone. The secret itself never
//! leaves the process. Each process prints the join, update and leave
//! events it sees. When a peer joins, each side calls the other, borrows the other's
//! counter (a callable) and invokes it, writes to the shared map `notes`
//! and the register `topic`, reads what the other wrote, and announces
//! that it is ready with a new detail. A process leaves the group when its
//! standard input closes, on the line `quit`, or on Ctrl-C.
//!
//! This is an example of the embedding API, not a tool to run services.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use clap::Parser;
use noxerve_runtime::{
    Decision, Detail, Event, Failure, Functions, Gone, Grants, Reply, Request, Role, SharedSecret,
    Value, Worker, WorkerId,
};
use tokio::io::AsyncBufReadExt;

/// Prints a line on standard output, like `println!`, but drops it when
/// the output is closed (its reader went away, as when a pipe's reader
/// exits first) rather than panic.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// The service this example's workers run.
const SERVICE: &str = "org.noxerve.example.pair";

#[derive(Parser)]
#[command(about = "Example: a program worker that pairs with another process")]
struct Args {
    /// A name for this worker, in its detail.
    #[arg(long)]
    name: String,
    /// The secret every worker and client must prove it holds: at least
    /// 16 bytes, drawn at random outside an example.
    #[arg(long)]
    secret: String,
    /// Where to listen.
    #[arg(long, default_value = "quic://127.0.0.1:0")]
    listen: String,
    /// Join the group through the worker at this address.
    #[arg(long)]
    join: Option<String>,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let args = Args::parse();
    match run(args).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let secret = SharedSecret::new(args.secret.into_bytes())?;
    let mut builder = Worker::builder(SERVICE)
        .listen(&args.listen)
        // The pair's one secret. The workers join by it, and a client that
        // is given it connects.
        .shared_secret(secret, Grants::ADMIT_AND_CONNECT)
        .detail("name", &args.name)
        .map("notes")
        .register("topic")
        .admit(move |p| {
            let who = match p.role {
                Role::Client => "client",
                Role::Worker { .. } => "worker",
            };
            if p.shared_secret == Some(true) {
                say!("admit {who} {}", p.worker);
                Decision::Allow
            } else {
                say!("refuse {who} {}: wrong secret", p.worker);
                Decision::Deny("wrong secret".into())
            }
        })
        .functions(functions(args.name.clone()));
    if let Some(addr) = &args.join {
        builder = builder.join(addr);
    }
    let worker = builder.start().await?;
    say!("worker: {}", worker.id());
    say!("listen: {}", worker.addrs()[0]);
    if let Some(admitted) = worker.admitted() {
        say!(
            "joined through {}: {} worker(s) there",
            args.join.as_deref().unwrap_or_default(),
            admitted.members.len()
        );
    }

    // Events, and the exchange with each peer that joins.
    let mut events = worker.events();
    let watcher = worker.clone();
    let name = args.name.clone();
    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            match event {
                Event::Joined(peer) => {
                    say!("event: joined {} {}", peer.worker, detail(&peer.detail));
                    let worker = watcher.clone();
                    let name = name.clone();
                    tokio::spawn(async move {
                        if let Err(e) = exchange(&worker, &name, peer.worker).await {
                            say!("exchange with {} failed: {e}", peer.worker);
                        }
                    });
                }
                Event::Updated(peer) => {
                    say!("event: updated {} {}", peer.worker, detail(&peer.detail));
                }
                Event::Left { worker, how } => {
                    let how = match how {
                        Gone::Left => "left",
                        Gone::Failed => "failed",
                    };
                    say!("event: {how} {worker}");
                }
                Event::ViewChanged(view) => {
                    say!("event: view {:?}", view.members());
                }
                Event::ViewComplete(view) => {
                    say!("event: view complete {:?}", view.members());
                }
                Event::Restored => say!("event: restored"),
                Event::Fault(e) => say!("event: fault {e}"),
                Event::Superseded { incarnation } => {
                    say!("event: superseded by start {incarnation}");
                }
                other => say!("event: {other:?}"),
            }
        }
    });

    wait_for_quit().await;
    worker.shutdown().await;
    say!("left the group");
    Ok(())
}

/// Completes when standard input closes or says `quit`, or on Ctrl-C.
async fn wait_for_quit() {
    let stdin = async {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim() == "quit" {
                break;
            }
        }
    };
    tokio::select! {
        () = stdin => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

fn detail(d: &Detail) -> String {
    d.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn text(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        Value::Int(n) => n.to_string(),
        other => format!("{other:?}"),
    }
}

/// What a worker does with a peer that joined: calls it, borrows its
/// counter, shares a note and a topic, reads the peer's note, and says it
/// is ready.
async fn exchange(worker: &Worker, name: &str, peer: WorkerId) -> Result<(), Failure> {
    let hello = worker
        .call(peer, "pair.hello", vec![Value::Text(name.into())], vec![])
        .await?;
    say!("call {peer} pair.hello: {}", text(&hello.value));

    let counter = worker
        .call(peer, "pair.counter", vec![], vec![])
        .await?
        .into_callable()?;
    let mut counts = Vec::new();
    for _ in 0..2 {
        counts.push(text(
            &worker.invoke(&counter, Value::Null, vec![]).await?.value,
        ));
    }
    say!("invoke {}: {}", counter.name(), counts.join(", "));

    let note = format!("{name} was here");
    worker
        .map("notes")?
        .put(name.as_bytes(), &Value::Text(note.clone()), vec![])
        .await?;
    say!("map notes[{name}] = {note:?}");
    worker
        .register("topic")?
        .put(b"topic", &Value::Text(format!("set by {name}")), vec![])
        .await?;

    // The peer writes its note at the same time; wait a little for it.
    let peer_name = worker
        .peer(peer)
        .and_then(|p| p.detail.get("name").cloned())
        .unwrap_or_default();
    let notes = worker.map("notes")?;
    for _ in 0..50 {
        if let Some(r) = notes.get(peer_name.as_bytes()).await? {
            say!("map notes[{peer_name}] = {:?}", text(&r.value));
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Some(r) = worker.register("topic")?.get(b"topic").await? {
        say!("register topic = {:?}", text(&r.value));
    }

    let mut ready = Detail::new();
    ready.insert("name".into(), name.into());
    ready.insert("status".into(), "ready".into());
    worker.update(Vec::new(), ready);
    Ok(())
}

/// The functions this worker answers.
fn functions(name: String) -> Functions {
    let count = Arc::new(AtomicI64::new(0));
    let hello_name = name.clone();
    let ask_name = name;
    Functions::new()
        // `pair.hello(name)`: a greeting from this worker.
        .add("pair.hello", move |req| {
            let me = hello_name.clone();
            async move {
                let caller = req.text(0)?;
                Ok(Reply::new(Value::Text(format!(
                    "hello {caller}, from {me}"
                ))))
            }
        })
        // `pair.counter()`: a callable that counts its invocations, lent to
        // the caller.
        .add("pair.counter", move |req| {
            let count = count.clone();
            async move {
                let counter = req.worker.callable(move |_| {
                    let count = count.clone();
                    async move {
                        let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(Reply::new(Value::Int(n)))
                    }
                })?;
                Ok(Reply::callable(counter))
            }
        })
        // `pair.ask(worker)`: calls `pair.hello` on another worker.
        .add("pair.ask", move |req| {
            let me = ask_name.clone();
            async move {
                let peer = req.int(0)? as WorkerId;
                req.worker
                    .call(peer, "pair.hello", vec![Value::Text(me)], vec![])
                    .await
            }
        })
        // `pair.borrow(worker)`: borrows another worker's counter and
        // invokes it.
        .add("pair.borrow", |req| async move {
            let peer = req.int(0)? as WorkerId;
            let counter = req
                .worker
                .call(peer, "pair.counter", vec![], vec![])
                .await?
                .into_callable()?;
            req.worker.invoke(&counter, Value::Null, vec![]).await
        })
        // `pair.note(key)` reads the shared map; `pair.topic()` reads the
        // register.
        .add("pair.note", |req: Request| async move {
            let key = req.text(0)?.to_string();
            let got = req.worker.map("notes")?.get(key.as_bytes()).await?;
            Ok(got.unwrap_or_else(|| Reply::new(Value::Null)))
        })
        .add("pair.topic", |req: Request| async move {
            let got = req.worker.register("topic")?.get(b"topic").await?;
            Ok(got.unwrap_or_else(|| Reply::new(Value::Null)))
        })
        // `pair.peers()`: the workers in this worker's view.
        .add("pair.peers", |req: Request| async move {
            Ok(Reply::new(Value::List(
                req.worker
                    .peers()
                    .into_iter()
                    .map(|w| Value::Int(w as i64))
                    .collect(),
            )))
        })
}
