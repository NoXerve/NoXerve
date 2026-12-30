//! `cargo noxerve`: build tools for services written on NoXerve.
//!
//! * `cargo noxerve pack <dir>`: packs a service directory (`manifest.toml` and
//!   the component) into a `.nox` package, after checking the component
//!   against the manifest; it refuses a component that exports a function
//!   without a law in `[laws]`, one that breaks a law it declares when the
//!   packer runs it (the `laws` module), and with `--previous <package>` a
//!   version that may not follow the previous one (see
//!   `noxerve_pkg::evolution`);
//! * `cargo noxerve inspect <package>`: shows a package's manifest, its mode
//!   (a component imports the kernel interfaces only in kernel mode), the
//!   law of each exported function, files, digest and signer, and with
//!   `--previous <package>` what changed since the previous version;
//! * `cargo noxerve keygen <key-file>`: makes an Ed25519 key for signing
//!   packages or revocation lists;
//! * `cargo noxerve sign <package> --key <key-file>` (or `pack --sign`):
//!   writes the package's signature next to it, `<package>.sig`;
//! * `cargo noxerve verify <package> --publisher <key>`: checks the
//!   signature against trusted publisher keys, and optionally against a
//!   revocation list;
//! * `cargo noxerve revoke`: writes a signed revocation list, or one for a
//!   threshold key to sign;
//! * `cargo noxerve threshold`: makes threshold keys, which `k` of `n` key
//!   holders sign with, and runs their signing rounds, one step per
//!   command (see the `threshold` module);
//! * `cargo noxerve credential prepare`: a credential for a threshold
//!   issuer key to sign;
//! * `cargo noxerve place <key>`: shows which workers placement picks for a
//!   key, as every worker computes it;
//! * `cargo noxerve graph <package-or-dir>...`: draws the architecture of
//!   each service from what its package declares, and the calls between
//!   them (see the `graph` module).
//!
//! Installed with `cargo install --path crates/cargo-noxerve`, cargo runs it as
//! `cargo noxerve`. Running and calling services is the work of programs that
//! embed the runtime library, such as a service manager and a shell.

mod graph;
mod laws;
mod threshold;
mod used;

use clap::{Parser, Subcommand};
use noxerve_pkg::signing::{
    Accepted, PackageTrust, Revocations, Signature, SigningKey, from_hex, hex,
};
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
    /// .nox package, once the component keeps the laws it declares when
    /// the packer runs it.
    Pack {
        /// The directory that holds manifest.toml.
        dir: PathBuf,
        /// Where to write the package.
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
        /// Also sign the package with this key file, writing its signature
        /// next to it.
        #[arg(long, value_name = "KEY_FILE")]
        sign: Option<PathBuf>,
        /// The package of the service's previous version: refuse to pack
        /// unless this version may follow it, with a version high enough
        /// for what changed.
        #[arg(long, value_name = "PACKAGE")]
        previous: Option<PathBuf>,
    },
    /// Show the manifest, function laws, files, digest and signer of a
    /// package.
    Inspect {
        /// The .nox file.
        package: PathBuf,
        /// The package of the service's previous version: also show what
        /// changed since it, and fail unless this version may follow it.
        #[arg(long, value_name = "PACKAGE")]
        previous: Option<PathBuf>,
    },
    /// Make an Ed25519 key for signing packages or revocation lists, and
    /// print its public key.
    Keygen {
        /// Where to write the key (PKCS#8, PEM). It holds the secret.
        key_file: PathBuf,
    },
    /// Sign a package, writing its signature next to it (<package>.sig).
    Sign {
        /// The .nox file.
        package: PathBuf,
        /// The publisher's key file.
        #[arg(short, long, value_name = "KEY_FILE")]
        key: PathBuf,
    },
    /// Check a package's signature as a host checks it.
    Verify {
        /// The .nox file. Its signature is <package>.sig.
        package: PathBuf,
        /// A trusted publisher: its public key (64 hex digits), or the key
        /// record of a threshold key. Repeat it for more.
        #[arg(long, value_name = "KEY", required = true)]
        publisher: Vec<String>,
        /// A revocation list to check against.
        #[arg(long, value_name = "LIST_FILE", requires = "revoker")]
        revocations: Option<PathBuf>,
        /// A trusted revocation key, for the list: its public key, or the
        /// key record of a threshold key.
        #[arg(long, value_name = "KEY")]
        revoker: Vec<String>,
    },
    /// Write a revocation list, signed with a revocation key, or unsigned
    /// for a threshold key to sign (`threshold request --revocations`).
    #[command(group(clap::ArgGroup::new("by").required(true).args(["key", "signer"])))]
    Revoke {
        /// The revocation key's file.
        #[arg(short, long, value_name = "KEY_FILE")]
        key: Option<PathBuf>,
        /// The key that will sign the list elsewhere, as for a threshold
        /// key: its public key or its key record. The list is written
        /// without its signature.
        #[arg(long, value_name = "KEY")]
        signer: Option<String>,
        /// The list's epoch: larger than every list signed before.
        #[arg(long)]
        epoch: u64,
        /// A package digest to revoke (blake3:<hex>). Repeat it for more.
        #[arg(long, value_name = "DIGEST")]
        package: Vec<String>,
        /// A publisher or revocation key to revoke (64 hex digits).
        #[arg(long = "revoke-key", value_name = "PUBLIC_KEY")]
        revoke_key: Vec<String>,
        /// Where to write the list.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Make threshold keys and sign with them: k of n key holders sign,
    /// in rounds, with files passed between them.
    Threshold {
        #[command(subcommand)]
        command: threshold::ThresholdCommand,
    },
    /// Credentials for an issuer key that signs elsewhere.
    Credential {
        #[command(subcommand)]
        command: CredentialCommand,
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
    /// Draw the architecture of services as SVG, from what their packages
    /// declare: what each exports, the features it imports, what its
    /// manifest declares, and the services it calls. Given several, also
    /// draw the calls between them (system.svg).
    Graph {
        /// The .nox files, or service directories as `pack` takes them.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// Where to write <id>-<version>.svg for each service.
        #[arg(short, long, default_value = ".")]
        out: PathBuf,
        /// Print the graphs as nested lists of lines instead.
        #[arg(long)]
        text: bool,
    },
}

#[derive(Subcommand)]
enum CredentialCommand {
    /// Write a credential without its signature, for a threshold issuer
    /// key to sign (`threshold request --credential`).
    Prepare {
        /// The issuer key: its public key, or its key record.
        #[arg(long, value_name = "KEY")]
        issuer: String,
        /// The subject the credential names.
        #[arg(long)]
        subject: String,
        /// A group of the subject. Repeat it for more.
        #[arg(long)]
        group: Vec<String>,
        /// The trust set's revocation epoch the credential belongs to.
        #[arg(long)]
        epoch: u64,
        /// Where to write it. It is as secret as the credential.
        #[arg(short, long)]
        out: PathBuf,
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
        Command::Pack {
            dir,
            out,
            sign,
            previous,
        } => {
            // Read the key first, so that a bad key file writes nothing.
            let key = sign.as_deref().map(read_key).transpose()?;
            // Packed in a scratch folder, and moved to `out` only once the
            // component keeps its laws, so a refusal writes nothing.
            let scratch = tempfile::tempdir()?;
            let packed = match previous {
                Some(previous) => {
                    let (path, evolution) =
                        noxerve_pkg::pack_after(&dir, scratch.path(), &previous)?;
                    print_evolution(&evolution);
                    path
                }
                None => noxerve_pkg::pack(&dir, scratch.path())?,
            };
            print_checks(&laws::check(&packed)?);
            std::fs::create_dir_all(&out)?;
            let path = out.join(packed.file_name().expect("a package file"));
            std::fs::copy(&packed, &path)?;
            println!("{}", path.display());
            if let Some(key) = key {
                let (sig, _) = noxerve_pkg::sign(&path, &key)?;
                println!("{}", sig.display());
            }
        }
        Command::Inspect { package, previous } => inspect(&package, previous.as_deref())?,
        Command::Keygen { key_file } => {
            let key = SigningKey::generate();
            write_secret(&key_file, key.to_pkcs8_pem().as_bytes())?;
            println!("public key: {}", hex(&key.public_key()));
        }
        Command::Sign { package, key } => {
            let key = read_key(&key)?;
            let (sig, signature) = noxerve_pkg::sign(&package, &key)?;
            println!("{}", sig.display());
            println!("signed by {}", hex(&signature.publisher));
        }
        Command::Verify {
            package,
            publisher,
            revocations,
            revoker,
        } => verify(&package, &publisher, revocations.as_deref(), &revoker)?,
        Command::Revoke {
            key,
            signer,
            epoch,
            package,
            revoke_key,
            out,
        } => {
            let list = Revocations::new(epoch)
                .digests(parse_all(&package, "package digest")?)
                .keys(parse_all(&revoke_key, "public key")?);
            let Some(key) = key else {
                let signer = threshold::read_root(signer.as_deref().expect("clap requires one"))?;
                std::fs::write(&out, list.unsigned(&signer.key))?;
                println!("{}", out.display());
                println!(
                    "epoch {epoch}: {} package(s), {} key(s), to be signed by {}",
                    list.digests.len(),
                    list.keys.len(),
                    threshold::describe_key(&signer.key, signer.threshold)
                );
                return Ok(());
            };
            let list = list.sign(&read_key(&key)?);
            std::fs::write(&out, list.to_bytes())?;
            println!("{}", out.display());
            println!(
                "epoch {epoch}: {} package(s), {} key(s), signed by {}",
                list.list.digests.len(),
                list.list.keys.len(),
                hex(&list.signer)
            );
        }
        Command::Threshold { command } => threshold::run(command)?,
        Command::Credential {
            command:
                CredentialCommand::Prepare {
                    issuer,
                    subject,
                    group,
                    epoch,
                    out,
                },
        } => threshold::prepare_credential(&issuer, &subject, &group, epoch, &out)?,
        Command::Place {
            key,
            service,
            workers,
            k,
            seed,
        } => {
            let seed = seed.unwrap_or_else(|| service.clone());
            let salt = noxerve_placement::GroupSalt::derive(seed.as_bytes());
            let view = noxerve_placement::View::new(0, workers);
            let picked =
                noxerve_placement::place(&salt, &view, service.as_bytes(), key.as_bytes(), k);
            println!("{picked:?}");
        }
        Command::Graph { inputs, out, text } => graph::run(&inputs, &out, text)?,
    }
    Ok(())
}

fn inspect(package: &Path, previous: Option<&Path>) -> Result<(), Error> {
    let info = noxerve_pkg::inspect(package)?;
    let s = &info.manifest.service;
    println!("{} {} ({})", s.id, s.version, s.name);
    println!("world:  {}", s.world);
    println!("mode:   {}", s.mode);
    println!("digest: blake3:{}", info.digest);
    println!("signer: {}", signer(package, &info.digest)?);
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
    if !info.manifest.combiners.is_empty() {
        println!("combiners:");
        for (name, c) in &info.manifest.combiners {
            let laws: Vec<&str> = c.laws.iter().map(|l| l.as_str()).collect();
            let order = if laws.is_empty() {
                "in a fixed order".to_string()
            } else {
                laws.join(", ")
            };
            let flag = if c.nondeterministic {
                ", nondeterministic"
            } else {
                ""
            };
            println!("  {name}: {} ({order}{flag})", c.combine);
        }
    }
    if !info.manifest.unchecked.is_empty() {
        println!("unchecked:");
        for (what, reason) in &info.manifest.unchecked {
            println!("  {what}: {reason}");
        }
    }
    println!("files:");
    for f in &info.files {
        println!("  {f}");
    }
    if let Some(previous) = previous {
        let evolution = info.evolution_from(&noxerve_pkg::inspect(previous)?)?;
        print_evolution(&evolution);
        evolution.into_result()?;
    }
    Ok(())
}

/// What the law checks of `pack` did, on stderr, so that stdout stays the
/// package's path. It shows the seed, then each function and combiner checked,
/// that declares no laws, and left out, with why.
fn print_checks(report: &laws::Report) {
    eprintln!(
        "law checks: seed {}, {} calls",
        report.seed_hex(),
        report.calls
    );
    for (what, laws) in &report.checked {
        eprintln!("  checked {what}: {laws}");
    }
    for what in &report.no_laws {
        eprintln!("  no laws {what}: none declared, so NoXerve combines it in a fixed order");
    }
    for (what, reason) in &report.unchecked {
        eprintln!("  unchecked {what}: {reason}");
    }
}

/// What changed since the previous version, as `pack` and `inspect` show
/// it: the change, then each difference.
fn print_evolution(evolution: &noxerve_pkg::evolution::Evolution) {
    let (old, _) = &evolution.versions;
    println!("since {old}: {} change", evolution.change);
    for d in &evolution.differences {
        println!("  {d}");
    }
}

/// Who signed `package`, as `inspect` shows it: checked against the
/// package, not against any trust set.
fn signer(package: &Path, digest: &str) -> Result<String, Error> {
    let Some(bytes) = noxerve_pkg::read_signature(package)? else {
        return Ok("none (unsigned)".into());
    };
    let digest = from_hex(digest).expect("a hex digest");
    let publisher = Signature::from_bytes(&bytes).map(|s| hex(&s.publisher));
    Ok(match (Signature::check(&bytes, &digest), publisher) {
        (Ok(key), _) => hex(&key),
        (Err(refusal), Ok(key)) => format!("{key} ({refusal})"),
        (Err(refusal), Err(_)) => format!("none ({refusal})"),
    })
}

fn verify(
    package: &Path,
    publishers: &[String],
    revocations: Option<&Path>,
    revokers: &[String],
) -> Result<(), Error> {
    let roots = |texts: &[String]| -> Result<Vec<_>, Error> {
        texts.iter().map(|t| threshold::read_root(t)).collect()
    };
    let trust = PackageTrust::from_roots(roots(publishers)?, roots(revokers)?);
    let info = noxerve_pkg::inspect(package)?;
    let digest = from_hex(&info.digest).expect("a hex digest");
    let list = match revocations {
        Some(path) => match trust.accept(None, &std::fs::read(path)?) {
            Ok(Accepted::Newer(list)) => Some(list),
            Ok(Accepted::Same) => unreachable!("no list to be the same as"),
            Err(refusal) => return Err(format!("revocation list refused: {refusal}").into()),
        },
        None => None,
    };
    let signature = noxerve_pkg::read_signature(package)?;
    let publisher = trust
        .check(
            list.as_ref().map(|l| &l.list),
            &digest,
            signature.as_deref(),
        )
        .map_err(|refusal| format!("refused ({}): {refusal}", refusal.name()))?;
    println!("blake3:{}", info.digest);
    println!(
        "signed by {}",
        threshold::describe_key(&publisher, trust.threshold_of(&publisher))
    );
    if let Some(list) = list {
        println!("not revoked at epoch {}", list.list.epoch);
    }
    Ok(())
}

fn read_key(path: &Path) -> Result<SigningKey, Error> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("reading the key file {}: {e}", path.display()))?;
    SigningKey::from_pkcs8_pem(&text)
        .map_err(|e| format!("the key file {}: {e}", path.display()).into())
}

fn parse_all(texts: &[String], what: &str) -> Result<Vec<[u8; 32]>, Error> {
    texts
        .iter()
        .map(|t| from_hex(t).ok_or_else(|| format!("not a {what}: {t}").into()))
        .collect()
}

/// Writes a new file that only its owner may read, and never replaces one.
fn write_secret(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("writing the key file {}: {e}", path.display()))?;
    file.write_all(bytes)?;
    Ok(())
}
