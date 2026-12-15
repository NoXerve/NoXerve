//! `noxerve`: pack and inspect service packages, run a runtime, and explore
//! placement.

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "noxerve", version, about = "NoXerve runtime and tooling")]
struct Cli {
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
    /// Start a runtime on this machine.
    Run {
        /// Settings file.
        #[arg(short, long, default_value = "settings.toml")]
        settings: PathBuf,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Command::Pack { dir, out } => {
            let path = noxerve_pkg::pack(&dir, &out)?;
            println!("{}", path.display());
        }
        Command::Inspect { package } => {
            let info = noxerve_pkg::inspect(&package)?;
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
        Command::Run { settings } => {
            let text = std::fs::read_to_string(&settings)?;
            let settings = noxerve_runtime::Settings::parse(&text)?;
            noxerve_runtime::Runtime::new(settings, 1).run()?;
        }
    }
    Ok(())
}
