//! `noxerve`: pack, inspect and install service packages, run a worker,
//! call it, and explore placement.

use clap::{Parser, Subcommand};
use noxerve_datatype::json;
use noxerve_net::{LinkAddr, PeerId, PeerKey};
use noxerve_runtime::Settings;
use noxerve_runtime::call::{Client, Options, Returned};
use noxerve_runtime::host::{Host, Worker, WorkerConfig};
use noxerve_runtime::mesh::{Mesh, MeshConfig};
use noxerve_runtime::packages::PackageStore;
use noxerve_runtime::serve::{self, WorkerChoice};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

type Error = Box<dyn std::error::Error>;

#[derive(Parser)]
#[command(name = "noxerve", version, about = "NoXerve runtime and tooling")]
struct Cli {
    /// The node's settings file. Without one, the node forms a deployment
    /// of its own, with its data in ./noxerve-data.
    #[arg(short, long, global = true, default_value = "settings.toml")]
    settings: PathBuf,
    /// The node's data directory: installed packages and workers' files.
    /// Overrides `data-dir` in the settings.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pack a service directory (manifest.toml + component) into a .nox.
    Pack {
        /// Directory containing manifest.toml.
        dir: PathBuf,
        /// Where to write the package.
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
    },
    /// Show the manifest, files and digest of a package.
    Inspect {
        /// The .nox file.
        package: PathBuf,
    },
    /// Verify a package and add it to this node's package store.
    Install {
        /// The .nox file.
        package: PathBuf,
    },
    /// Run one worker of an installed service until Ctrl-C.
    Run {
        /// The service: its id, or its package digest.
        service: String,
        /// Where to listen, such as `quic://127.0.0.1:43100` or
        /// `unix:///run/noxerve/w.sock`. By default a Unix socket under the
        /// data directory, or QUIC on a free loopback port where there are
        /// no Unix sockets.
        #[arg(short, long)]
        listen: Option<LinkAddr>,
        /// Which worker: its id, or `new` for another one. By default the
        /// worker this node already has, or a new one.
        #[arg(short, long)]
        worker: Option<String>,
        /// Join the service's other workers through the worker at this
        /// address (any of them will do). Repeat to give several; `join` in
        /// the settings adds more. Without any, the worker starts a group
        /// of its own.
        #[arg(short, long)]
        join: Vec<String>,
    },
    /// Call a function of a running worker and print the result as JSON.
    Call {
        /// The worker's address, as `noxerve run` prints it.
        addr: LinkAddr,
        /// `interface.function`, such as `greet.echo`.
        #[arg(required_unless_present = "list")]
        function: Option<String>,
        /// The arguments, one JSON value each, such as '"hello"' or 42.
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
        /// Only connect to the worker with this peer ID.
        #[arg(long)]
        peer: Option<PeerId>,
        /// Run the call on the worker that placement picks for this key;
        /// the worker at the address forwards it if needed.
        #[arg(short, long)]
        key: Option<String>,
        /// The call is safe to repeat: if the worker for the key fails, try
        /// the next one placement ranks.
        #[arg(long)]
        idempotent: bool,
        /// How long to wait for the result, in seconds.
        #[arg(long, default_value_t = 10.0)]
        timeout: f64,
        /// Invoke the callable that the call returns, with this argument
        /// (JSON), and print what it returns instead.
        #[arg(long, value_name = "ARG", allow_hyphen_values = true)]
        invoke: Option<String>,
        /// List the worker's functions instead.
        #[arg(long, conflicts_with = "function")]
        list: bool,
    },
    /// Show which workers a key is placed on.
    Place {
        /// The key (task id, record name, ...).
        key: String,
        /// Worker ids in the view, comma-separated.
        #[arg(short, long, value_delimiter = ',', required = true)]
        workers: Vec<u64>,
        /// How many workers to pick.
        #[arg(short, default_value_t = 1)]
        k: usize,
        /// Deployment seed.
        #[arg(long, default_value = "dev")]
        seed: String,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Error> {
    let settings = || load_settings(&cli.settings, cli.data_dir.as_deref());
    match cli.command {
        Command::Pack { dir, out } => {
            let path = noxerve_pkg::pack(&dir, &out)?;
            println!("{}", path.display());
        }
        Command::Inspect { package } => inspect(&package)?,
        Command::Install { package } => {
            let settings = settings()?;
            let (installed, new) = PackageStore::new(&settings.data_dir)
                .install(&package)
                .map_err(|e| format!("{}: {e}", package.display()))?;
            let s = &installed.manifest.service;
            let verb = if new {
                "installed"
            } else {
                "already installed"
            };
            println!("{verb} {} {}", s.id, s.version);
            println!("digest: blake3:{}", installed.digest);
        }
        Command::Run {
            service,
            listen,
            worker,
            join,
        } => {
            let choice = match worker.as_deref() {
                None => WorkerChoice::Any,
                Some("new") => WorkerChoice::New,
                Some(id) => WorkerChoice::Id(
                    id.parse()
                        .map_err(|_| format!("--worker takes a worker id or `new`, not `{id}`"))?,
                ),
            };
            let mut settings = settings()?;
            settings.join.extend(join);
            tokio_runtime()?.block_on(run_worker(settings, &service, listen, choice))?;
        }
        Command::Call {
            addr,
            function,
            args,
            peer,
            key,
            idempotent,
            timeout,
            invoke,
            list,
        } => {
            let options = Options {
                key: key.map(String::into_bytes),
                idempotent,
                deadline: Duration::try_from_secs_f64(timeout)
                    .map_err(|_| format!("--timeout takes seconds, not {timeout}"))?,
            };
            let invoke = invoke.as_deref().map(parse_json).transpose()?;
            let function = function.filter(|_| !list);
            tokio_runtime()?.block_on(call(&addr, peer, function, &args, &options, invoke))?;
        }
        Command::Place {
            key,
            workers,
            k,
            seed,
        } => {
            let salt = noxerve_placement::ClusterSalt::derive(seed.as_bytes());
            let view = noxerve_placement::View::new(0, workers);
            let picked = noxerve_placement::place(&salt, &view, b"task", key.as_bytes(), k);
            println!("{picked:?}");
        }
    }
    Ok(())
}

/// The settings file, or [`Settings::local`] if there is none at the
/// default path.
fn load_settings(path: &Path, data_dir: Option<&Path>) -> Result<Settings, Error> {
    let mut settings = match std::fs::read_to_string(path) {
        Ok(text) => Settings::parse(&text)?,
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound && path == Path::new("settings.toml") =>
        {
            Settings::local()
        }
        Err(e) => return Err(format!("{}: {e}", path.display()).into()),
    };
    if let Some(dir) = data_dir {
        settings.data_dir = dir.to_path_buf();
    }
    Ok(settings)
}

fn tokio_runtime() -> Result<tokio::runtime::Runtime, Error> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

fn inspect(package: &Path) -> Result<(), Error> {
    let info = noxerve_pkg::inspect(package)?;
    let s = &info.manifest.service;
    println!("{} {} ({})", s.id, s.version, s.name);
    println!("world:  {}", s.world);
    println!("digest: blake3:{}", info.digest);
    println!("exports:");
    for e in &info.interfaces.exports {
        println!("  {e}");
    }
    println!("imports:");
    for i in &info.interfaces.imports {
        println!("  {i}");
    }
    if !info.manifest.state.is_empty() {
        println!("state:");
        for (name, st) in &info.manifest.state {
            let key = st
                .key
                .as_deref()
                .map(|k| format!(", key {k}"))
                .unwrap_or_default();
            println!("  {name} ({:?}{key})", st.kind);
        }
    }
    println!("files:");
    for f in &info.files {
        println!("  {f}");
    }
    Ok(())
}

/// Runs one worker of an installed service until Ctrl-C (or, on Unix,
/// SIGTERM).
async fn run_worker(
    settings: Settings,
    service: &str,
    listen: Option<LinkAddr>,
    choice: WorkerChoice,
) -> Result<(), Error> {
    let data_dir = &settings.data_dir;
    let installed = PackageStore::new(data_dir).find(service)?;
    let manifest = installed.manifest.clone();
    let home = serve::worker_home(data_dir, &manifest.service.id, choice)?;
    let key = Arc::new(home.key);

    let host = Host::new(Some(&data_dir.join("compiled")))?;
    let component = host.compile(&std::fs::read(installed.component())?)?;
    let (mesh, inbox) = Mesh::new(MeshConfig {
        key: key.clone(),
        service: manifest.service.id.clone(),
        digest: installed.digest.clone(),
        salt: settings.salt(),
        replicas: manifest.workers.replicas as usize,
        state: manifest
            .state
            .iter()
            .map(|(name, s)| (name.clone(), s.kind))
            .collect(),
    });
    let config = WorkerConfig {
        mesh,
        inbox,
        root: home.dir.clone(),
        assets: installed.assets(),
    };
    let mut worker = Worker::spawn(&host, &component, manifest.clone(), config).await?;
    let addr = match listen {
        Some(addr) => addr,
        None => serve::default_listen(data_dir, home.id)?,
    };
    let listener = serve::listen(key.clone(), &addr).await?;
    worker
        .start()
        .await?
        .map_err(|e| format!("the worker did not start: {e:?}"))?;
    let s = &manifest.service;
    println!("{} {} (blake3:{})", s.id, s.version, installed.digest);
    println!("worker: {}", home.id);
    println!("peer:   {}", key.peer_id());
    println!("listen: {}", listener.local_addr());
    for addr in &settings.join {
        println!("join:   {addr}");
    }

    serve::serve(&mut worker, listener, settings.join.clone(), shutdown()).await?;
    worker.stop().await?;
    println!("stopped");
    Ok(())
}

/// Completes on Ctrl-C, or on SIGTERM on Unix.
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn parse_json(text: &str) -> Result<noxerve_datatype::Value, Error> {
    let parsed: json::Json = serde_json::from_str(text)
        .map_err(|e| format!("argument {text:?} is not JSON ({e}); quote text: '\"{text}\"'"))?;
    Ok(json::from_json(&parsed)?)
}

/// A result as JSON, with each callable as its name.
fn printed(returned: &Returned) -> json::Json {
    json::to_json_with(&returned.value, &mut |i| {
        let name = returned
            .callables
            .get(i.0 as usize)
            .map_or_else(|| format!("callable:{}", i.0), ToString::to_string);
        json::Json::String(name)
    })
}

/// Calls `function` (or lists the functions, without one) on the worker
/// at `addr`, and prints the result as JSON. With `invoke`, invokes the
/// callable the result holds and prints its result instead.
async fn call(
    addr: &LinkAddr,
    peer: Option<PeerId>,
    function: Option<String>,
    args: &[String],
    options: &Options,
    invoke: Option<noxerve_datatype::Value>,
) -> Result<(), Error> {
    // A client is not a worker: it gets a fresh key for each connection.
    let key = Arc::new(PeerKey::generate()?);
    let mut client = Client::new(serve::connect(key, addr, peer).await?).await?;
    let Some(function) = function else {
        for name in client.functions().await? {
            println!("{name}");
        }
        client.close().await;
        return Ok(());
    };
    let args = args
        .iter()
        .map(|text| parse_json(text))
        .collect::<Result<Vec<_>, Error>>()?;
    let mut returned = client.call_with(&function, args, &[], options).await?;
    if let Some(arg) = invoke {
        let [callable] = returned.callables[..] else {
            return Err(format!(
                "--invoke needs a result that holds one callable; it holds {}",
                returned.callables.len()
            )
            .into());
        };
        returned = client.invoke(&callable, arg, &[], options.deadline).await?;
    }
    println!("{}", printed(&returned));
    client.close().await;
    Ok(())
}
