//! `cargo noxerve`: build tools for services written on NoXerve.
//!
//! * `cargo noxerve pack <dir>`: packs a service directory (`manifest.toml` and
//!   the component) into a `.nox` package, after checking the component
//!   against the manifest; it refuses a component that exports a function
//!   without a law in `[laws]`;
//! * `cargo noxerve inspect <package>`: shows a package's manifest, its mode
//!   (a component imports the kernel interfaces only in kernel mode), the
//!   law of each exported function, files and digest;
//! * `cargo noxerve place <key>`: shows which workers placement picks for a
//!   key, as every worker computes it.
//!
//! Installed with `cargo install --path crates/cargo-noxerve`, cargo runs it as
//! `cargo noxerve`. Running and calling services is the work of programs that
//! embed the runtime library, such as a service manager and a shell.

use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Error = Box<dyn std::error::Error>;

/// Cargo runs `cargo-noxerve noxerve <args>`: the first argument is the
/// subcommand's name.
#[derive(Parser)]
#[command(name = "cargo", bin_name = "cargo")]
enum Cargo {
    /// Build tools for NoXerve services.
    #[command(version)]
    Noxerve(Noxerve),
}

#[derive(clap::Args)]
struct Noxerve {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pack a service directory (manifest.toml and the component) into a
    /// .nox package.
    Pack {
        /// The directory that holds manifest.toml.
        dir: PathBuf,
        /// Where to write the package.
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
    },
    /// Show the manifest, function laws, files and digest of a package.
    Inspect {
        /// The .nox file.
        package: PathBuf,
    },
    /// Show which workers placement picks for a key.
    Place {
        /// The key (a record name, a task id, ...).
        key: String,
        /// The service id: placement keys are scoped by it.
        #[arg(short, long)]
        service: String,
        /// The worker ids in the view, comma-separated.
        #[arg(short, long, value_delimiter = ',', required = true)]
        workers: Vec<u64>,
        /// How many workers to pick.
        #[arg(short, default_value_t = 1)]
        k: usize,
        /// The group's placement seed. By default the service id, as a
        /// node that starts a group without a seed uses.
        #[arg(long)]
        seed: Option<String>,
    },
}

fn main() -> ExitCode {
    let Cargo::Noxerve(noxerve) = Cargo::parse();
    match run(noxerve.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Error> {
    match command {
        Command::Pack { dir, out } => {
            let path = noxerve_pkg::pack(&dir, &out)?;
            println!("{}", path.display());
        }
        Command::Inspect { package } => inspect(&package)?,
        Command::Place {
            key,
            service,
            workers,
            k,
            seed,
        } => {
            let seed = seed.unwrap_or_else(|| service.clone());
            let salt = noxerve_placement::ClusterSalt::derive(seed.as_bytes());
            let view = noxerve_placement::View::new(0, workers);
            let picked =
                noxerve_placement::place(&salt, &view, service.as_bytes(), key.as_bytes(), k);
            println!("{picked:?}");
        }
    }
    Ok(())
}

fn inspect(package: &Path) -> Result<(), Error> {
    let info = noxerve_pkg::inspect(package)?;
    let s = &info.manifest.service;
    println!("{} {} ({})", s.id, s.version, s.name);
    println!("world:  {}", s.world);
    println!("mode:   {}", s.mode);
    println!("digest: blake3:{}", info.digest);
    println!("exports:");
    for e in &info.interfaces.exports {
        println!("  {e}");
    }
    println!("imports:");
    for i in &info.interfaces.imports {
        let kernel = if noxerve_pkg::component::is_kernel_interface(i) {
            " (kernel)"
        } else {
            ""
        };
        println!("  {i}{kernel}");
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
    println!("laws:");
    for (function, law) in &info.manifest.laws {
        let key = law
            .effect_key
            .as_deref()
            .map(|k| format!(", effect key {k}"))
            .unwrap_or_default();
        println!("  {function}: {}{key}", law.law);
    }
    println!("files:");
    for f in &info.files {
        println!("  {f}");
    }
    Ok(())
}
