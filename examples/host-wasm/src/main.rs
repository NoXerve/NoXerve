//! `host-wasm`: an example program that embeds the NoXerve runtime library
//! and hosts one WebAssembly worker of a `.nox` package, as a service
//! manager's daemon does for the services it places, in miniature.
//!
//! ```text
//! host-wasm dist/org.noxerve.example.hello-0.1.0.nox --data /tmp/h1
//! host-wasm dist/org.noxerve.example.hello-0.1.0.nox --data /tmp/h2 --join quic://127.0.0.1:<port>
//! host-wasm dist/org.noxerve.example.hello-0.1.0.nox --data /tmp/h3 --join quic://127.0.0.1:<port>
//! ```
//!
//! With `--publisher <public key>`, a process installs the package only if
//! that publisher signed it (`<package>.sig`, from `cargo noxerve sign`);
//! without it, it also installs unsigned packages, as a development host.
//!
//! Each process installs the package into its data directory, keeps the
//! worker's peer key there, hosts the component, and prints the join and
//! leave events it sees. Three such processes form the service's group.
//! A process leaves the group when its standard input closes, on the line
//! `quit`, or on Ctrl-C.
//!
//! This is an example of the embedding API, not a tool to run services.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use noxerve_pkg::signing::{PackageTrust, from_hex};
use noxerve_runtime::host::{Host, NodeMemory};
use noxerve_runtime::packages::{InstallPolicy, PackageStore};
use noxerve_runtime::{Event, Gone, Wasm, Worker, WorkerChoice, worker_home};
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

#[derive(Parser)]
#[command(about = "Example: host one WebAssembly worker of a package")]
struct Args {
    /// The .nox package.
    package: PathBuf,
    /// Where to keep the installed package, the worker's peer key and its
    /// files.
    #[arg(long, default_value = "host-data")]
    data: PathBuf,
    /// Where to listen.
    #[arg(long, default_value = "quic://127.0.0.1:0")]
    listen: String,
    /// Join the service's group through the worker at this address.
    #[arg(long)]
    join: Option<String>,
    /// Install the package only if this publisher signed it (its public
    /// key, 64 hex digits). Repeat it for more.
    #[arg(long, value_name = "PUBLIC_KEY")]
    publisher: Vec<String>,
    /// The cap on the memory of the node's workers together, in MiB, kept
    /// in the data directory. It is written once, so a later run with
    /// another cap takes a new data directory.
    #[arg(long, default_value_t = 4096)]
    memory_cap_mb: u64,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run(Args::parse()).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let policy = if args.publisher.is_empty() {
        InstallPolicy::AllowUnsigned
    } else {
        let keys = args
            .publisher
            .iter()
            .map(|k| from_hex(k).ok_or_else(|| format!("not a public key: {k}")))
            .collect::<Result<Vec<_>, _>>()?;
        InstallPolicy::Signed(PackageTrust::new(keys, []))
    };
    let (installed, _) = PackageStore::new(&args.data, policy).install(&args.package)?;
    let service = installed.manifest.service.id.clone();
    let home = worker_home(&args.data, &service, WorkerChoice::Any)?;
    // The node's memory, which every host needs before it starts a worker.
    // This example runs the workers of one account, its own.
    let memory = NodeMemory::open(args.data.join("node-memory"), args.memory_cap_mb)?;
    let host = Host::new(Some(&args.data.join("compiled")))?.node_memory(memory, "local", 1)?;
    let host = Arc::new(host);
    let wasm = Wasm::installed(host, &installed, &home.dir)?;

    let mut builder = Worker::builder(&service)
        // Every peer that reaches the listen address is admitted. That fits
        // an example on loopback only; a real program decides with `admit`.
        .admit_any()
        .key(home.key)
        // The runtime library's durable state: the votes on the service's
        // holds, and its replicas of declared state.
        .data_dir(home.dir.join("runtime"))
        .listen(&args.listen)
        .on_event(|event| match event {
            Event::Joined(peer) => say!("event: joined {}", peer.worker),
            Event::Updated(peer) => say!("event: updated {}", peer.worker),
            Event::Left { worker, how } => match how {
                Gone::Left => say!("event: left {worker}"),
                Gone::Failed => say!("event: failed {worker}"),
            },
            Event::ViewChanged(view) => {
                say!("event: {} worker(s) in view", view.members().len());
            }
            Event::ViewComplete(view) => {
                say!("event: view complete, {} worker(s)", view.members().len());
            }
            Event::Restored => say!("event: restored"),
            Event::Fault(e) => say!("event: fault {e}"),
            Event::Superseded { incarnation } => {
                say!("event: superseded by start {incarnation}");
            }
            other => say!("event: {other:?}"),
        })
        .wasm(wasm);
    if let Some(addr) = &args.join {
        builder = builder.join(addr);
    }
    let worker = builder.start().await?;
    let m = &installed.manifest.service;
    say!(
        "service: {} {} (blake3:{})",
        m.id,
        m.version,
        installed.digest
    );
    say!("worker: {}", worker.id());
    say!("listen: {}", worker.addrs()[0]);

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
