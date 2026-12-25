//! `cargo noxerve threshold`: making threshold keys and signing with them,
//! one step per command, with files passed between the key holders.
//!
//! A key is made by a trusted dealer (`deal`, or `split` of an existing key
//! file), or by three steps of distributed key generation that every holder
//! runs (`dkg-start`, `dkg-shares`, `dkg-finish`). A signature takes two
//! rounds: each signing holder runs `commit`, a coordinator gathers the
//! commitments into a `request`, each of those holders runs `sign`, and the
//! coordinator runs `aggregate`, which writes the signed result: a package's
//! signature file, a revocation list or a credential.

use std::path::{Path, PathBuf};

use clap::Subcommand;
use noxerve_credential::threshold::{
    self, Commitment, DkgRound1, DkgRound2, DkgSecret, KeyRecord, KeyShare, Nonces, SignatureShare,
    SigningRequest, Threshold, TrustRoot,
};
use noxerve_credential::{Claims, SigningKey, UnsignedCredential};
use noxerve_pkg::signing::{Revocations, Signable, Signature, from_hex, hex};

use crate::{Error, read_key, used, write_secret};

#[derive(Subcommand)]
pub(crate) enum ThresholdCommand {
    /// Make a new threshold key by a trusted dealer: the key record, and
    /// one share file per holder, to be given to each holder alone.
    Deal {
        /// How many holders sign.
        #[arg(short)]
        k: u16,
        /// How many holders there are.
        #[arg(short)]
        n: u16,
        /// The directory for key.record and holder-<i>.share.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Split an existing key file into shares. The key keeps its public
    /// key, so trust sets and signatures that name it stay valid; destroy
    /// the key file once the shares are with their holders.
    Split {
        /// The key file (PKCS#8, PEM).
        key_file: PathBuf,
        /// How many holders sign.
        #[arg(short)]
        k: u16,
        /// How many holders there are.
        #[arg(short)]
        n: u16,
        /// The directory for key.record and holder-<i>.share.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Key generation without a dealer, step 1, run by each holder: keeps a
    /// secret state, and writes the package to send to every other holder.
    DkgStart {
        /// This holder's number, 1 to n.
        #[arg(long)]
        holder: u16,
        /// How many holders sign.
        #[arg(short)]
        k: u16,
        /// How many holders there are.
        #[arg(short)]
        n: u16,
        /// Where to keep this holder's secret state.
        #[arg(long, value_name = "STATE_FILE")]
        state: PathBuf,
        /// Where to write the package for the other holders.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Key generation, step 2: from every holder's step 1 package, a
    /// package for each other holder, to be sent to that holder alone.
    DkgShares {
        /// This holder's state from step 1.
        #[arg(long, value_name = "STATE_FILE")]
        state: PathBuf,
        /// Every holder's step 1 package, this holder's own included.
        #[arg(long, value_name = "FILE", required = true)]
        round1: Vec<PathBuf>,
        /// Where to keep this holder's state for step 3.
        #[arg(long, value_name = "STATE_FILE")]
        next_state: PathBuf,
        /// The directory for round2-<from>-to-<to>.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Key generation, step 3: the key record and this holder's share.
    /// Every holder must get the same record fingerprint.
    DkgFinish {
        /// This holder's state from step 2.
        #[arg(long, value_name = "STATE_FILE")]
        state: PathBuf,
        /// Every holder's step 1 package, as in step 2.
        #[arg(long, value_name = "FILE", required = true)]
        round1: Vec<PathBuf>,
        /// The step 2 package of every other holder for this one.
        #[arg(long, value_name = "FILE", required = true)]
        round2: Vec<PathBuf>,
        /// Where to write this holder's share.
        #[arg(long, value_name = "SHARE_FILE")]
        share: PathBuf,
        /// Where to write the key record.
        #[arg(long, value_name = "RECORD_FILE")]
        record: PathBuf,
    },
    /// Show a key record, share, commitment, request or signature share.
    Show {
        /// The file.
        file: PathBuf,
    },
    /// Signing, round 1, run by each signing holder: keeps fresh nonces,
    /// and writes the commitment to send to the coordinator.
    Commit {
        /// This holder's share.
        #[arg(long, value_name = "SHARE_FILE")]
        share: PathBuf,
        /// Where to keep the nonces, secret, until `sign` uses them up.
        #[arg(long, value_name = "NONCES_FILE")]
        nonces: PathBuf,
        /// Where to write the commitment.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// The coordinator's request to the signing holders: what to sign, and
    /// their commitments, at least k of them.
    Request {
        /// The key record.
        #[arg(long, value_name = "RECORD_FILE")]
        record: PathBuf,
        #[command(flatten)]
        subject: Subject,
        /// A signing holder's commitment. Repeat it for each.
        #[arg(long, value_name = "FILE", required = true)]
        commitment: Vec<PathBuf>,
        /// Where to write the request.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Signing, round 2, run by each signing holder: shows what it signs,
    /// uses its nonces up, and writes its signature share.
    Sign {
        /// This holder's share.
        #[arg(long, value_name = "SHARE_FILE")]
        share: PathBuf,
        /// The nonces `commit` kept. The file is removed before signing,
        /// and their commitment is added to the share's log of used
        /// nonces, `<SHARE_FILE>.used`, which refuses them if they come
        /// back.
        #[arg(long, value_name = "NONCES_FILE")]
        nonces: PathBuf,
        /// The coordinator's request.
        #[arg(long, value_name = "REQUEST_FILE")]
        request: PathBuf,
        /// Where to write the signature share.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// The coordinator's last step: the signature, from every signing
    /// holder's share, written into what was signed.
    Aggregate {
        /// The key record.
        #[arg(long, value_name = "RECORD_FILE")]
        record: PathBuf,
        /// The request the holders signed.
        #[arg(long, value_name = "REQUEST_FILE")]
        request: PathBuf,
        /// A signing holder's signature share. Repeat it for each.
        #[arg(long = "signature-share", value_name = "FILE", required = true)]
        signature_share: Vec<PathBuf>,
        #[command(flatten)]
        subject: Subject,
        /// Where to write the revocation list or the credential; a
        /// package's signature goes next to it.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
}

/// What a threshold key signs.
#[derive(clap::Args)]
#[group(required = true, multiple = false)]
pub(crate) struct Subject {
    /// A package, whose signature is made.
    #[arg(long, value_name = "PACKAGE")]
    package: Option<PathBuf>,
    /// A revocation list without its signature, as `revoke --signer`
    /// writes it.
    #[arg(long, value_name = "UNSIGNED_LIST")]
    revocations: Option<PathBuf>,
    /// A credential without its signature, as `credential prepare` writes
    /// it.
    #[arg(long, value_name = "UNSIGNED_CREDENTIAL")]
    credential: Option<PathBuf>,
}

enum Target {
    Package { path: PathBuf, digest: [u8; 32] },
    Revocations { list: Revocations, signer: [u8; 32] },
    Credential(UnsignedCredential),
}

impl Target {
    fn read(subject: &Subject) -> Result<Self, Error> {
        if let Some(path) = &subject.package {
            let info = noxerve_pkg::inspect(path)?;
            let digest = from_hex(&info.digest).expect("a hex digest");
            return Ok(Target::Package {
                path: path.clone(),
                digest,
            });
        }
        if let Some(path) = &subject.revocations {
            let (list, signer) = Revocations::from_unsigned(&read(path)?)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            return Ok(Target::Revocations { list, signer });
        }
        let path = subject.credential.as_ref().expect("clap requires one");
        let unsigned = UnsignedCredential::from_bytes(&read(path)?)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Target::Credential(unsigned))
    }

    /// The message the key signs, after checking that `key` is the key
    /// that is to sign it.
    fn message(&self, key: &[u8; 32]) -> Result<Vec<u8>, Error> {
        let named = match self {
            Target::Package { digest, .. } => return Ok(Signature::message(digest)),
            Target::Revocations { signer, .. } => *signer,
            Target::Credential(c) => c.issuer(),
        };
        if named != *key {
            return Err(format!(
                "it is to be signed by {}, not by this key {}",
                hex(&named),
                hex(key)
            )
            .into());
        }
        Ok(match self {
            Target::Revocations { list, signer } => list.message(signer),
            Target::Credential(c) => c.message().to_vec(),
            Target::Package { .. } => unreachable!("returned above"),
        })
    }
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()).into())
}

fn read_with<T, E: std::fmt::Display>(
    path: &Path,
    parse: impl FnOnce(&[u8]) -> Result<T, E>,
) -> Result<T, Error> {
    parse(&read(path)?).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()).into())
}

/// The fingerprint by which holders compare a key record.
pub(crate) fn fingerprint(record: &KeyRecord) -> String {
    format!("blake3:{}", blake3::hash(&record.to_bytes()).to_hex())
}

/// A trusted key named on the command line: 64 hex digits for a single
/// key, or the path of a threshold key's record.
pub(crate) fn read_root(text: &str) -> Result<TrustRoot, Error> {
    if let Some(key) = from_hex(text) {
        return Ok(TrustRoot::single(key));
    }
    let path = Path::new(text);
    if !path.is_file() {
        return Err(format!("not a public key or a key record file: {text}").into());
    }
    let record = read_with(path, KeyRecord::from_bytes)?;
    Ok(TrustRoot::from(&record))
}

/// How a key is described: its public key, and its threshold if it has
/// one.
pub(crate) fn describe_key(key: &[u8; 32], threshold: Threshold) -> String {
    if threshold == Threshold::SINGLE {
        hex(key)
    } else {
        format!("{} ({threshold})", hex(key))
    }
}

fn write_key(out: &Path, record: &KeyRecord, shares: &[KeyShare]) -> Result<(), Error> {
    std::fs::create_dir_all(out)?;
    let path = out.join("key.record");
    write(&path, &record.to_bytes())?;
    println!("{}", path.display());
    for share in shares {
        let path = out.join(format!("holder-{}.share", share.holder()));
        write_secret(&path, &share.to_bytes())?;
        println!("{}", path.display());
    }
    print_record(record);
    Ok(())
}

fn print_record(record: &KeyRecord) {
    println!("public key: {}", hex(&record.key()));
    println!("threshold: {}", record.threshold());
    println!("record: {}", fingerprint(record));
}

/// What a holder signs, in words, or an error for a message that is none
/// of the things a trust root signs.
fn describe(message: &[u8]) -> Result<String, Error> {
    match Signable::from_message(message) {
        Some(Signable::Package(digest)) => {
            return Ok(format!("the package blake3:{}", hex(&digest)));
        }
        Some(Signable::Revocations { signer, list }) => {
            let mut text = format!(
                "the revocation list of epoch {} by {}, revoking",
                list.epoch,
                hex(&signer)
            );
            for key in &list.keys {
                text.push_str(&format!("\n  key {}", hex(key)));
            }
            for digest in &list.digests {
                text.push_str(&format!("\n  package blake3:{}", hex(digest)));
            }
            if list.keys.is_empty() && list.digests.is_empty() {
                text.push_str(" nothing");
            }
            return Ok(text);
        }
        None => {}
    }
    match UnsignedCredential::describe_message(message) {
        Ok(source) => Ok(format!("a credential:\n{source}")),
        Err(_) => Err(
            "refusing to sign: the request is not for a package signature, \
                       a revocation list or a credential"
                .into(),
        ),
    }
}

pub(crate) fn run(command: ThresholdCommand) -> Result<(), Error> {
    let mut rng = rand_core::OsRng;
    match command {
        ThresholdCommand::Deal { k, n, out } => {
            let (record, shares) = threshold::deal(Threshold::new(k, n)?, &mut rng)?;
            write_key(&out, &record, &shares)?;
        }
        ThresholdCommand::Split {
            key_file,
            k,
            n,
            out,
        } => {
            let key: SigningKey = read_key(&key_file)?;
            let (record, shares) = threshold::split(&key, Threshold::new(k, n)?, &mut rng)?;
            write_key(&out, &record, &shares)?;
        }
        ThresholdCommand::DkgStart {
            holder,
            k,
            n,
            state,
            out,
        } => {
            let (secret, package) = threshold::dkg_start(holder, Threshold::new(k, n)?, &mut rng)?;
            write_secret(&state, &secret.to_bytes())?;
            write(&out, &package.to_bytes())?;
            println!("{}", out.display());
        }
        ThresholdCommand::DkgShares {
            state,
            round1,
            next_state,
            out,
        } => {
            let secret = read_with(&state, DkgSecret::from_bytes)?;
            let round1 = round1
                .iter()
                .map(|p| read_with(p, DkgRound1::from_bytes))
                .collect::<Result<Vec<_>, _>>()?;
            let (next, sends) = threshold::dkg_shares(&secret, &round1)?;
            std::fs::create_dir_all(&out)?;
            write_secret(&next_state, &next.to_bytes())?;
            for send in sends {
                let path = out.join(format!("round2-{}-to-{}", send.from(), send.to()));
                write_secret(&path, &send.to_bytes())?;
                println!("{}", path.display());
            }
        }
        ThresholdCommand::DkgFinish {
            state,
            round1,
            round2,
            share,
            record,
        } => {
            let secret = read_with(&state, DkgSecret::from_bytes)?;
            let round1 = round1
                .iter()
                .map(|p| read_with(p, DkgRound1::from_bytes))
                .collect::<Result<Vec<_>, _>>()?;
            let round2 = round2
                .iter()
                .map(|p| read_with(p, DkgRound2::from_bytes))
                .collect::<Result<Vec<_>, _>>()?;
            let (key, mine) = threshold::dkg_finish(&secret, &round1, &round2)?;
            write_secret(&share, &mine.to_bytes())?;
            write(&record, &key.to_bytes())?;
            println!("{}", share.display());
            println!("{}", record.display());
            print_record(&key);
        }
        ThresholdCommand::Show { file } => show(&file)?,
        ThresholdCommand::Commit { share, nonces, out } => {
            let share = read_with(&share, KeyShare::from_bytes)?;
            let (secret, commitment) = threshold::commit(&share, &mut rng)?;
            write_secret(&nonces, &secret.to_bytes())?;
            write(&out, &commitment.to_bytes())?;
            println!("{}", out.display());
        }
        ThresholdCommand::Request {
            record,
            subject,
            commitment,
            out,
        } => {
            let record = read_with(&record, KeyRecord::from_bytes)?;
            let message = Target::read(&subject)?.message(&record.key())?;
            let commitments = commitment
                .iter()
                .map(|p| read_with(p, Commitment::from_bytes))
                .collect::<Result<Vec<_>, _>>()?;
            let request = SigningRequest::new(&record, message, commitments)?;
            write(&out, &request.to_bytes())?;
            println!("{}", out.display());
            println!("holders: {:?}", request.holders());
        }
        ThresholdCommand::Sign {
            share,
            nonces,
            request,
            out,
        } => {
            let share_file = share;
            let share = read_with(&share_file, KeyShare::from_bytes)?;
            let request = read_with(&request, SigningRequest::from_bytes)?;
            let what = describe(request.message())?;
            let secret = read_with(&nonces, Nonces::from_bytes)?;
            // Nonces are used once: before anything is signed, the log of
            // the share records them, refusing them if they came back, and
            // their file goes, both durably.
            used::use_once(&share_file, &secret.commitment()?.to_bytes())?;
            used::remove_nonces(&nonces)?;
            let signed = threshold::sign_share(&share, secret, &request)?;
            write(&out, &signed.to_bytes())?;
            println!("{}", out.display());
            println!(
                "holder {} of {} signed {what}",
                share.holder(),
                hex(&share.key())
            );
        }
        ThresholdCommand::Aggregate {
            record,
            request,
            signature_share,
            subject,
            out,
        } => {
            let record = read_with(&record, KeyRecord::from_bytes)?;
            let request = read_with(&request, SigningRequest::from_bytes)?;
            let target = Target::read(&subject)?;
            if target.message(&record.key())? != request.message() {
                return Err("the request is for something else than what is named".into());
            }
            let shares = signature_share
                .iter()
                .map(|p| read_with(p, SignatureShare::from_bytes))
                .collect::<Result<Vec<_>, _>>()?;
            let signature = threshold::aggregate(&record, &request, &shares)?;
            let key = record.key();
            match target {
                Target::Package { path, digest } => {
                    let signed = Signature::from_parts(key, &digest, signature)?;
                    let sig = noxerve_pkg::signature_path(&path);
                    write(&sig, &signed.to_bytes())?;
                    println!("{}", sig.display());
                }
                Target::Revocations { list, signer } => {
                    let out = out.ok_or("a revocation list needs -o")?;
                    let signed = list.with_signature(signer, signature)?;
                    write(&out, signed.to_bytes())?;
                    println!("{}", out.display());
                }
                Target::Credential(unsigned) => {
                    let out = out.ok_or("a credential needs -o")?;
                    let credential = unsigned.complete(&signature)?;
                    write_secret(&out, &credential.to_bytes())?;
                    println!("{}", out.display());
                }
            }
            println!(
                "signed by {} with holders {:?}",
                describe_key(&key, record.threshold()),
                request.holders()
            );
        }
    }
    Ok(())
}

fn show(file: &Path) -> Result<(), Error> {
    let bytes = read(file)?;
    let magic = bytes.get(..4).unwrap_or_default();
    if magic == threshold::RECORD_MAGIC {
        let record = KeyRecord::from_bytes(&bytes)?;
        println!("key record");
        print_record(&record);
        for h in 1..=record.threshold().n() {
            let share = record.verifying_share(h).expect("a holder of the record");
            println!("holder {h}: {}", hex(&share));
        }
    } else if magic == threshold::SHARE_MAGIC {
        let share = KeyShare::from_bytes(&bytes)?;
        println!("key share of holder {}", share.holder());
        println!("public key: {}", hex(&share.key()));
        println!("threshold: {}", share.threshold());
        println!("verifying share: {}", hex(&share.verifying_share()));
    } else if magic == threshold::COMMITMENT_MAGIC {
        let c = Commitment::from_bytes(&bytes)?;
        println!("commitment of holder {} for {}", c.holder(), hex(&c.key()));
    } else if magic == threshold::REQUEST_MAGIC {
        let request = SigningRequest::from_bytes(&bytes)?;
        println!("signing request for {}", hex(&request.key()));
        println!("holders: {:?}", request.holders());
        match describe(request.message()) {
            Ok(what) => println!("to sign: {what}"),
            Err(e) => println!("{e}"),
        }
    } else if magic == threshold::SIGNATURE_SHARE_MAGIC {
        let s = SignatureShare::from_bytes(&bytes)?;
        println!("signature share of holder {}", s.holder());
    } else if magic == threshold::DKG_ROUND1_MAGIC {
        let p = DkgRound1::from_bytes(&bytes)?;
        println!(
            "key generation package of holder {} for {}",
            p.holder(),
            p.threshold()
        );
    } else {
        return Err(format!("{}: not a threshold key file", file.display()).into());
    }
    Ok(())
}

/// `cargo noxerve credential prepare`: a credential to be signed by an
/// issuer key that signs elsewhere, such as a threshold key.
pub(crate) fn prepare_credential(
    issuer: &str,
    subject: &str,
    groups: &[String],
    epoch: u64,
    out: &Path,
) -> Result<(), Error> {
    let issuer = read_root(issuer)?;
    let claims = Claims::new(subject, epoch).groups(groups);
    let unsigned = noxerve_credential::Credential::prepare(&issuer.key, &claims)?;
    write_secret(out, &unsigned.to_bytes())?;
    println!("{}", out.display());
    println!("{}", unsigned.source()?.trim_end());
    Ok(())
}
