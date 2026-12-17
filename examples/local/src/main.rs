//! `local`: an example program that embeds the NoXerve runtime library,
//! becomes a worker of the service `org.noxerve.example.local`, and lets
//! programs on its node call it and hold the service's hold `leader`
//! through it, over a Unix socket.
//!
//! Run three on one node. The first starts a group; the others join it
//! through the first. Each also listens on a Unix socket for local clients.
//! `leader` is a machine hold: the workers that name the same `--node`
//! vote on one instance of it, and lend it to local clients.
//!
//! ```text
//! local --data a --socket /tmp/a.sock
//! local --data b --socket /tmp/b.sock --join quic://127.0.0.1:<port>
//! local --data c --socket /tmp/c.sock --join quic://127.0.0.1:<port>
//! ```
//!
//! A client on the same node, such as a Python program using
//! `clients/python`, connects to a socket. The worker admits it only if
//! the kernel says it runs as the user `--uid` (by default, the owner of
//! `--data`, the account that runs this worker), and answers
//! `jobs.whoami` with what the kernel says about the caller. The client
//! can have the hold `leader` through the worker; the worker releases it
//! when the client releases it, closes its connection, dies, or stops
//! asking for `--stop-after` of the worker's rounds. Each worker prints
//! what it sees:
//!
//! ```text
//! admit uid <uid> pid <pid>
//! refuse uid <uid> pid <pid>
//! view <number of workers>
//! held <epoch>.<sequence>        (this worker holds it, for a client)
//! lost <epoch>.<sequence> <why>
//! holder <worker> <epoch>.<sequence>
//! evicted <worker>               (a voter signed two grants of one epoch)
//! ```
//!
//! With `--trust <issuer public key, hex>`, the worker also checks the
//! caller credentials that calls present, against a trust set of those
//! issuers at the revocation epoch `--trust-epoch`, and answers
//! `jobs.caller`, open to authenticated callers only, with the caller's
//! subject and groups. The line `epoch <n>` on its standard input raises
//! the trust set's epoch, which revokes every credential of a lower epoch.
//!
//! A worker leaves the group when its standard input closes, on the line
//! `quit`, or on Ctrl-C. Unix sockets, and so this example, need Linux,
//! macOS or another Unix.
//!
//! This is an example of the embedding API, not a tool to run services.

use std::path::PathBuf;

use clap::Parser;

/// Prints a line on standard output, like `println!`, but drops it when
/// the output is closed (its reader went away, as when a pipe's reader
/// exits first) rather than panic.
#[cfg_attr(not(unix), allow(unused_macros))]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// The service this example's workers run.
#[cfg_attr(not(unix), allow(dead_code))]
const SERVICE: &str = "org.noxerve.example.local";

/// The hold they lend to local clients.
#[cfg_attr(not(unix), allow(dead_code))]
const HOLD: &str = "leader";

#[derive(Parser)]
#[command(about = "Example: a worker that local programs call and have a hold through")]
#[cfg_attr(not(unix), allow(dead_code))]
struct Args {
    /// The worker's directory: its peer key and its durable state.
    #[arg(long)]
    data: PathBuf,
    /// The Unix socket local clients connect to.
    #[arg(long)]
    socket: PathBuf,
    /// Where other workers reach this one.
    #[arg(long, default_value = "quic://127.0.0.1:0")]
    listen: String,
    /// Join the group through the worker at this address.
    #[arg(long)]
    join: Option<String>,
    /// The node this worker runs on: workers that name the same node vote
    /// on one instance of the machine hold `leader`.
    #[arg(long, default_value = "local")]
    node: String,
    /// How many workers vote on the hold.
    #[arg(long, default_value_t = 3)]
    voters: usize,
    /// The time between two of the worker's hold rounds, in milliseconds.
    #[arg(long, default_value_t = 100)]
    pace_ms: u64,
    /// The worker's rounds after which a local client that asks nothing
    /// loses the hold it holds.
    #[arg(long, default_value_t = 20)]
    stop_after: u32,
    /// Admit local clients that run as this user; by default, the owner of
    /// `--data`.
    #[arg(long)]
    uid: Option<u32>,
    /// Check caller credentials signed by this issuer: its Ed25519 public
    /// key, in hex. Repeat for more issuers.
    #[arg(long)]
    trust: Vec<String>,
    /// The trust set's revocation epoch: credentials of a lower epoch are
    /// revoked.
    #[arg(long, default_value_t = 0)]
    trust_epoch: u64,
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

#[cfg(not(unix))]
async fn run(_args: Args) -> Result<(), Box<dyn std::error::Error>> {
    Err("this example needs Unix sockets, which this system does not offer".into())
}

#[cfg(unix)]
async fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;
    use std::time::Duration;

    use noxerve_runtime::credential::{Policy, TrustSet};
    use noxerve_runtime::{
        Credentials, Decision, Event, Functions, HoldEvent, HoldOptions, Law, Reply, Role, Scope,
        Value, Who, Worker,
    };

    std::fs::create_dir_all(&args.data)?;
    let uid = match args.uid {
        Some(uid) => uid,
        None => std::fs::metadata(&args.data)?.uid(),
    };
    let options = HoldOptions::new()
        .scope(Scope::Machine)
        .pace(Duration::from_millis(args.pace_ms))
        .stop_after(args.stop_after)
        .voters(args.voters);
    let functions = Functions::new().add("jobs.whoami", |req| async move {
        let mut who = std::collections::BTreeMap::from([(
            "worker".to_string(),
            Value::Int(req.worker.id() as i64),
        )]);
        if let Some(local) = req.local {
            who.insert("uid".into(), Value::Int(local.uid.into()));
            who.insert("gid".into(), Value::Int(local.gid.into()));
            if let Some(pid) = local.pid {
                who.insert("pid".into(), Value::Int(pid.into()));
            }
        }
        Ok(Reply::new(Value::Map(who)))
    });
    // Who called, as the caller's credential says: for authenticated
    // callers only.
    let functions = functions
        .add_with("jobs.caller", Law::ReadOnly, |req| async move {
            let caller = req.caller().expect("only authenticated callers get here");
            Ok(Reply::new(Value::Map(
                [
                    ("subject".to_string(), Value::Text(caller.subject.clone())),
                    (
                        "groups".to_string(),
                        Value::List(caller.groups.iter().cloned().map(Value::Text).collect()),
                    ),
                ]
                .into(),
            )))
        })
        .access("jobs.caller", [Who::Authenticated]);
    let credentials = if args.trust.is_empty() {
        None
    } else {
        let issuers = args
            .trust
            .iter()
            .map(|k| public_key(k))
            .collect::<Result<Vec<_>, _>>()?;
        let trust = TrustSet::new(issuers).at_epoch(args.trust_epoch);
        Some(Credentials::new(trust, Policy::default()))
    };
    let mut builder = Worker::builder(SERVICE)
        .key_file(args.data.join("worker.key"))
        .data_dir(&args.data)
        .listen(&args.listen)
        .listen(format!("unix://{}", args.socket.display()))
        .node(args.node.clone())
        .hold_with(HOLD, options)
        .lend(HOLD)
        .admit(move |p| match (p.role, p.local) {
            (Role::Worker { same_group, .. }, _) if *same_group => Decision::Allow,
            (Role::Client, Some(local)) => {
                let pid = local.pid.map_or("?".into(), |p| p.to_string());
                if local.uid == uid {
                    say!("admit uid {} pid {pid}", local.uid);
                    Decision::Allow
                } else {
                    say!("refuse uid {} pid {pid}", local.uid);
                    Decision::Deny(format!("uid {} may not call this worker", local.uid))
                }
            }
            _ => Decision::Deny("only workers of this group, and local clients".into()),
        })
        .on_event(|e| {
            if let Event::ViewChanged(view) = e {
                say!("view {}", view.members().len());
            }
        })
        .functions(functions);
    if let Some(credentials) = &credentials {
        builder = builder.credentials(credentials.clone());
    }
    if let Some(addr) = &args.join {
        builder = builder.join(addr);
    }
    let worker = builder.start().await?;
    say!("worker: {}", worker.id());
    say!("listen: {}", worker.addrs()[0]);
    say!("socket: {}", args.socket.display());

    let hold = worker.hold(HOLD)?;
    let mut news = hold.watch();
    tokio::spawn(async move {
        while let Ok(event) = news.recv().await {
            match event {
                HoldEvent::Held(t) => say!("held {}.{}", t.epoch, t.sequence),
                HoldEvent::Lost(t, why) => say!("lost {}.{} {why:?}", t.epoch, t.sequence),
                HoldEvent::Confirmed(_) => {}
                HoldEvent::Holder(w, t) => say!("holder {w} {}.{}", t.epoch, t.sequence),
                HoldEvent::Evicted(w) => say!("evicted {w}"),
            }
        }
    });

    wait_for_quit(|line| {
        let Some(epoch) = line.strip_prefix("epoch ") else {
            return;
        };
        let (Some(credentials), Ok(epoch)) = (&credentials, epoch.trim().parse()) else {
            say!("refused: no trust set, or not an epoch");
            return;
        };
        let trust = credentials.trust().at_epoch(epoch);
        match credentials.set_trust(trust) {
            Ok(()) => say!("epoch {epoch}"),
            Err(e) => say!("refused: {e}"),
        }
    })
    .await;
    worker.shutdown().await;
    say!("left the group");
    Ok(())
}

/// An Ed25519 public key, from 64 hex digits.
#[cfg_attr(not(unix), allow(dead_code))]
fn public_key(hex: &str) -> Result<[u8; 32], String> {
    let bad = || format!("--trust {hex}: not 64 hex digits");
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(bad());
    }
    let mut key = [0; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
    }
    Ok(key)
}

/// Completes when standard input closes or says `quit`, or on Ctrl-C.
/// Every other line goes to `other`.
#[cfg_attr(not(unix), allow(dead_code))]
async fn wait_for_quit(mut other: impl FnMut(&str)) {
    use tokio::io::AsyncBufReadExt;
    let stdin = async {
        let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim() == "quit" {
                break;
            }
            other(line.trim());
        }
    };
    tokio::select! {
        () = stdin => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
