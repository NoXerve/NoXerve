//! `lease`: an example program that embeds the NoXerve runtime library,
//! becomes a worker of the service `org.noxerve.example.lease`, and
//! contends for the service's lease `leader`.
//!
//! Run three. The first starts a group; the others join it through the
//! first:
//!
//! ```text
//! lease --data a
//! lease --data b --join quic://127.0.0.1:<port>
//! lease --data c --join quic://127.0.0.1:<port>
//! ```
//!
//! `--data` is the worker's directory: its peer key and its durable state
//! (the lease voter's), so a worker started again with the same directory
//! is the same worker. Once three workers are in the view, they pin the
//! voter set and one of them holds the lease. Each prints what it sees,
//! with the time of the system clock in milliseconds since the Unix epoch,
//! so that the lines of processes on one machine can be compared:
//!
//! ```text
//! held <epoch>.<sequence> at <ms>
//! lost <epoch>.<sequence> at <ms>
//! holder <worker> <epoch>.<sequence> at <ms>
//! ```
//!
//! Kill the holder, and another worker holds the lease once the voters'
//! promises have run out, under a larger token. A worker releases the
//! lease and leaves the group when its standard input closes, on the line
//! `quit`, or on Ctrl-C.
//!
//! This is an example of the embedding API, not a tool to run services.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Parser;
use noxerve_runtime::{LeaseError, LeaseEvent, LeaseOptions, Token, Worker};
use tokio::io::AsyncBufReadExt;

/// The service this example's workers run.
const SERVICE: &str = "org.noxerve.example.lease";

/// The lease they contend for.
const LEASE: &str = "leader";

#[derive(Parser)]
#[command(about = "Example: native workers that contend for a lease")]
struct Args {
    /// The worker's directory: its peer key and its durable state.
    #[arg(long)]
    data: PathBuf,
    /// Where to listen.
    #[arg(long, default_value = "quic://127.0.0.1:0")]
    listen: String,
    /// Join the group through the worker at this address.
    #[arg(long)]
    join: Option<String>,
    /// How many workers vote on the lease.
    #[arg(long, default_value_t = 3)]
    voters: usize,
    /// How long a voter's promise lasts, in milliseconds. The holder stops
    /// a tenth sooner.
    #[arg(long, default_value_t = 2_000)]
    lease_ms: u64,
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
    let options = LeaseOptions::new()
        .length(Duration::from_millis(args.lease_ms))
        .margin(Duration::from_millis(args.lease_ms / 10))
        .voters(args.voters)
        .wait(Duration::from_secs(3_600));
    let mut builder = Worker::builder(SERVICE)
        // Every peer that reaches the listen address is admitted. That fits
        // an example on loopback only; a deployment decides with `admit`.
        .admit_any()
        .key_file(args.data.join("worker.key"))
        .data_dir(&args.data)
        .listen(&args.listen)
        .lease_with(LEASE, options);
    if let Some(addr) = &args.join {
        builder = builder.join(addr);
    }
    let worker = builder.start().await?;
    println!("worker: {}", worker.id());
    println!("listen: {}", worker.addrs()[0]);

    let lease = worker.lease(LEASE)?;
    let mut news = lease.watch();
    tokio::spawn(async move {
        while let Ok(event) = news.recv().await {
            match event {
                LeaseEvent::Held(t) => println!("held {} at {}", token(t), now_ms()),
                LeaseEvent::Lost(t) => println!("lost {} at {}", token(t), now_ms()),
                LeaseEvent::Holder(w, t) => {
                    println!("holder {w} {} at {}", token(t), now_ms());
                }
            }
        }
    });
    // Contend until this worker leaves: one successful `acquire` makes it a
    // contender that asks again whenever it loses the lease.
    let contender = lease.clone();
    tokio::spawn(async move {
        loop {
            match contender.acquire().await {
                Ok(_) => {
                    if let Some(voters) = contender.voters() {
                        println!("voters: {voters:?}");
                    }
                    break;
                }
                Err(LeaseError::Stopped) => break,
                Err(_) => {}
            }
        }
    });

    wait_for_quit().await;
    if lease.held().is_some() {
        let _ = lease.release().await;
    }
    worker.shutdown().await;
    println!("left the group");
    Ok(())
}

/// A token as `epoch.sequence`.
fn token(t: Token) -> String {
    format!("{}.{}", t.epoch, t.sequence)
}

/// The system clock, in milliseconds since the Unix epoch.
fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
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
