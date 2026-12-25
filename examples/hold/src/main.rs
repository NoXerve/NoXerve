//! `hold`: an example program that embeds the NoXerve runtime library,
//! becomes a worker of the service `org.noxerve.example.hold`, and
//! contends for the service's hold `leader`.
//!
//! Run three. The first starts a group; the others join it through the
//! first:
//!
//! ```text
//! hold --data a
//! hold --data b --join quic://127.0.0.1:<port>
//! hold --data c --join quic://127.0.0.1:<port>
//! ```
//!
//! `--data` is the worker's directory: its peer key and its durable state
//! (the hold voter's), so a worker started again with the same directory
//! is the same worker. Once three workers are in the view, they pin the
//! voter set and one of them has the hold. Each prints what it sees:
//!
//! ```text
//! held <epoch>.<sequence>
//! lost <epoch>.<sequence> <why>
//! holder <worker> <epoch>.<sequence>
//! voters: [<worker>, ...]
//! ```
//!
//! Kill the holder, and another worker has the hold under a newer epoch
//! once membership declares the holder dead. A worker releases the hold
//! and leaves the group when its standard input closes, on the line
//! `quit`, or on Ctrl-C.
//!
//! This is an example of the embedding API, not a tool to run services.

use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use noxerve_runtime::{HoldError, HoldEvent, HoldOptions, Token, Worker};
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
const SERVICE: &str = "org.noxerve.example.hold";

/// The hold they contend for.
const HOLD: &str = "leader";

#[derive(Parser)]
#[command(about = "Example: workers that contend for a hold")]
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
    /// How many workers vote on the hold.
    #[arg(long, default_value_t = 3)]
    voters: usize,
    /// The time between two of the worker's hold rounds, in milliseconds.
    #[arg(long, default_value_t = 100)]
    pace_ms: u64,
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
    let options = HoldOptions::new()
        .pace(Duration::from_millis(args.pace_ms))
        .voters(args.voters);
    let mut builder = Worker::builder(SERVICE)
        // Every peer that reaches the listen address is admitted. That fits
        // an example on loopback only; a deployment decides with `admit`.
        .admit_any()
        .key_file(args.data.join("worker.key"))
        .data_dir(&args.data)
        .listen(&args.listen)
        .hold_with(HOLD, options);
    if let Some(addr) = &args.join {
        builder = builder.join(addr);
    }
    let worker = builder.start().await?;
    say!("worker: {}", worker.id());
    say!("listen: {}", worker.addrs()[0]);

    let hold = worker.hold(HOLD)?;
    let mut news = hold.watch();
    tokio::spawn(async move {
        while let Ok(event) = news.recv().await {
            match event {
                HoldEvent::Held(t) => say!("held {}", token(t)),
                HoldEvent::Lost(t, why) => say!("lost {} {why:?}", token(t)),
                HoldEvent::Confirmed(_) | HoldEvent::Unconfirmed(_) => {}
                HoldEvent::Holder(w, t) => say!("holder {w} {}", token(t)),
                HoldEvent::Evicted(w) => say!("evicted {w}"),
            }
        }
    });
    // Contend until this worker leaves: one successful `acquire` makes it a
    // contender that asks again whenever it loses the hold.
    let contender = hold.clone();
    tokio::spawn(async move {
        loop {
            match contender.acquire().await {
                Ok(_) => {
                    if let Some(voters) = contender.voters() {
                        say!("voters: {voters:?}");
                    }
                    break;
                }
                Err(HoldError::Stopped) => break,
                Err(_) => {}
            }
        }
    });

    wait_for_quit().await;
    if hold.held().is_some() {
        let _ = hold.release().await;
    }
    worker.shutdown().await;
    say!("left the group");
    Ok(())
}

/// A token as `epoch.sequence`.
fn token(t: Token) -> String {
    format!("{}.{}", t.epoch, t.sequence)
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
