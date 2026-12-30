//! The memory of a node's workers, held to the operator's cap on what the
//! workers of every process of a node take together, with each account's
//! share of it by the rule of room ([`super::room`]) when room is short.
//!
//! The processes of a node share only files, so the room is a directory of
//! leases, a file for each worker's room, which the process that holds it
//! keeps locked. The system lets go of a process's locks when it ends,
//! however it ends, and a lease whose lock is free holds nothing. So room
//! frees on the event of a worker ending.
//!
//! A cap needs one sum for the node, so starts on one node take one gate,
//! a lock on a file, in turn, and no call and no renewal ever does. Under
//! the gate each start reads the leases, removes those whose process
//! ended, and sums the rest. The room on a node is what its live leases
//! hold, and nothing counts it beside them.
//!
//! The system may hold the processes to what the leases grant as a second
//! layer under them, a cgroup for the node on Linux ([`NodeMemory::cgroup`])
//! and a job object for each process on Windows ([`NodeMemory::job`]).
//!
//! It is outside WebAssembly by rule H2, since files, their locks, the
//! cgroup of a process and its job object are the system's.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

use super::HostError;
use super::room::{Ask, Binds, Past, Rule};
use crate::PeerId;

/// The file whose lock a start holds while it takes its room, so that two
/// starts never both take the last room.
const GATE: &str = "admit";

/// The file that holds the operator's cap, in MiB, written once.
const CAP: &str = "cap";

/// The file that holds the operator's allowance beside the cap for the
/// node's cgroup, in MiB, written once.
const ALLOWANCE: &str = "cgroup-allowance";

/// The end of a lease's name.
const LEASE: &str = ".lease";

/// The format of a lease's name, which begins it. Its lock says whether a
/// lease holds room, whatever its format. A held lease of a format that a
/// host does not read holds the whole node for that host, so hosts of two
/// formats on one node refuse starts rather than pass the cap, and one
/// whose lock is free is gone like any other. A change of format is a new
/// one here.
pub(super) const FORMAT: &str = "v1";

/// What the host commits of its own for a worker, beside the memory its
/// manifest gives it, in MiB, which every worker's lease counts with that
/// memory. It is the store's own records, the worker's mesh, driver and
/// tasks, a listener and a link. CI counted 33 to 113 KiB for a worker
/// alone and 180 to 468 KiB for one that listens on QUIC with a link open,
/// and the test of it fails once either passes this
/// (`the_hosts_own_memory_for_a_worker_is_counted`). What grows past it
/// with the guest, such as more links, is not counted yet (docs/security.md).
pub(super) const HOST_MB: u64 = 1;

/// The longest name of an account, in bytes, which its leases' names
/// carry.
const MAX_ACCOUNT: usize = 64;

/// The memory that the workers of a node share, a directory that every
/// process of the node that runs workers opens, with the operator's cap.
#[derive(Clone, Debug)]
pub struct NodeMemory {
    dir: PathBuf,
}

impl NodeMemory {
    /// The node's memory in `dir`, capped at `cap_mb` MiB for the workers
    /// of every process of the node together. The directory is on a local
    /// file system, and private to the one account of the system that runs
    /// the node's workers. It is made so if it is new, and refused if
    /// another account owns it or it is a symbolic link. The cap is the
    /// operator's, and is written once. A later open with another cap is
    /// refused, so a node's processes never judge by two caps; a new cap
    /// takes a new directory, while no worker runs.
    pub fn open(dir: impl Into<PathBuf>, cap_mb: u64) -> Result<Self, HostError> {
        let dir = dir.into();
        noxerve_net::create_private_dir(&dir)?;
        once(&dir, CAP, cap_mb, "capped at")?;
        Ok(NodeMemory { dir })
    }

    /// The operator's cap, in MiB.
    pub fn cap_mb(&self) -> Result<u64, HostError> {
        Ok(cap(&self.dir)?)
    }

    /// The room a worker whose manifest gives it `memory_mb` MiB takes in
    /// the node's memory, in MiB, which is that memory and what the host
    /// commits of its own for the worker.
    pub fn lease_mb(memory_mb: u32) -> u64 {
        lease(u64::from(memory_mb))
    }

    /// Puts this process in the cgroup v2 at `path`, and limits the cgroup
    /// to the cap and `allowance_mb` MiB beside it, a layer of enforcement
    /// under the leases, which the system's kernel holds whatever a process
    /// does. The cgroup is the node's, so its limit is the most the leases
    /// can grant on the node, not what they hold now, and the allowance is
    /// the operator's for the state of the node's processes that does not
    /// grow with their workers. The allowance is the node's, written once
    /// as the cap is, and a later call with another is refused, so the
    /// node's processes never set two limits. The leases still refuse every
    /// start past the cap first. On Linux only; elsewhere it is refused.
    pub fn cgroup(self, path: impl AsRef<Path>, allowance_mb: u64) -> Result<Self, HostError> {
        let cap = self.cap_mb()?;
        // The limit covers the cap, in the bytes memory.max takes.
        let max_mb = cap
            .checked_add(allowance_mb)
            .filter(|mb| mb.checked_mul(1 << 20).is_some())
            .ok_or_else(|| {
                invalid(format!(
                    "the node's cap of {cap} MiB and an allowance of {allowance_mb} MiB pass \
                     the most a cgroup's limit takes"
                ))
            })?;
        if !cfg!(target_os = "linux") {
            return Err(no_cgroups());
        }
        once(
            &self.dir,
            ALLOWANCE,
            allowance_mb,
            "given a cgroup's allowance of",
        )?;
        limit(path.as_ref(), max_mb)?;
        Ok(self)
    }

    /// Puts this process in a job object, a layer of enforcement under the
    /// leases, whose limit on what the process commits is `allowance_mb`
    /// MiB beside what its live leases hold. The leases decide, and the job
    /// only enforces what they grant. Its limit rises as a lease is taken,
    /// before the lease's worker runs, and falls as a lease is dropped,
    /// once the worker's store is gone. A lease counts what the host
    /// commits for its worker ([`NodeMemory::lease_mb`]), so the allowance
    /// is the operator's for the state of the process that does not grow
    /// with its workers, such as the engine and its compiled code, and for
    /// the processes the process starts, which are in its job too. The job
    /// is the process's, at the operator's allowance and with this
    /// argument, so the allowance is per process here and per node for a
    /// cgroup. A job nests in any job the process is in already, and the
    /// tightest limit holds. A commit past the limit fails, and the system
    /// ends no process for it, so a guest's memory that cannot grow is
    /// refused to the guest, while a host's own allocation or a thread's
    /// stack that cannot grow ends the process with every worker in it. A
    /// process takes one allowance, and another later is refused. On
    /// Windows only; elsewhere it is refused.
    pub fn job(self, allowance_mb: u64) -> Result<Self, HostError> {
        job::join(allowance_mb)?;
        Ok(self)
    }
}

/// Why a worker of an account found no room in the node's memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoRoom {
    /// The worker needs more than the cap, so it never starts here.
    TooLarge {
        /// What the worker needs, its lease, which is its manifest's memory
        /// and what the host commits of its own for it.
        needs_mb: u64,
        /// The most any account could hold.
        most_mb: u64,
    },
    /// The node's workers hold so much that the worker would pass the cap.
    Full {
        /// What the worker needs, its lease, which is its manifest's memory
        /// and what the host commits of its own for it.
        needs_mb: u64,
        /// What the node's workers hold.
        held_mb: u64,
        /// The cap.
        cap_mb: u64,
        /// If the worker's account, with this worker, stays within its
        /// share, the account furthest above its own share, whose room is
        /// the room to take back. Otherwise nothing.
        under_share: Option<Over>,
    },
}

/// An account above its share of a node's memory, and the oldest of its
/// leases there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Over {
    /// The account.
    pub account: String,
    /// What it holds on the node.
    pub held_mb: u64,
    /// Its share, beside the accounts that hold room and the one refused.
    pub share_mb: u64,
    /// The number of its oldest lease, which room taken back takes first.
    pub lease: u64,
    /// What that lease holds.
    pub lease_mb: u64,
    /// The worker that holds that lease, by its peer ID.
    pub peer: PeerId,
}

/// A start that the node's memory refused before anything ran. It is
/// definite, since nothing started, and the same start may succeed once a
/// worker ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The account the worker runs for.
    pub account: String,
    /// Why.
    pub cause: NoRoom,
    /// Entries of the directory that are not leases as the host makes
    /// them, such as links and directories, or that could not be opened.
    /// Each counts as held, which errs toward refusing.
    pub odd: Vec<String>,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let account = &self.account;
        match &self.cause {
            NoRoom::TooLarge { needs_mb, most_mb } => write!(
                f,
                "the node refused a worker of {account} since its lease of {needs_mb} MiB, its \
                 manifest's memory and the host's own for it, is more than the node's cap of \
                 {most_mb} MiB"
            )?,
            NoRoom::Full {
                needs_mb,
                held_mb,
                cap_mb,
                under_share,
            } => {
                write!(
                    f,
                    "the node refused a worker of {account} since its memory is full, with \
                     {held_mb} MiB held of a cap of {cap_mb} MiB and a lease of {needs_mb} MiB \
                     more needed, its manifest's memory and the host's own for it"
                )?;
                if let Some(over) = under_share {
                    write!(
                        f,
                        ", while {account} is under its share and {} is furthest above its \
                         own, with {} MiB of a share of {} MiB, its oldest worker {}",
                        over.account, over.held_mb, over.share_mb, over.peer
                    )?;
                }
            }
        }
        if !self.odd.is_empty() {
            write!(
                f,
                ", counting as held {} entries that are not leases",
                self.odd.len()
            )?;
        }
        Ok(())
    }
}

/// The node's memory as one account's workers take it, at its weight.
#[derive(Debug)]
pub(super) struct Tenancy {
    memory: NodeMemory,
    account: String,
    /// The account as its leases' names write it.
    hex: String,
    weight: u64,
}

impl Tenancy {
    /// `account`'s part of `memory`, at `weight`, which is at least 1.
    pub(super) fn new(memory: NodeMemory, account: String, weight: u32) -> Result<Self, HostError> {
        if weight == 0 {
            return Err(invalid(format!(
                "{account}'s weight is 0, and every account's is at least 1"
            )));
        }
        if account.is_empty() || account.len() > MAX_ACCOUNT {
            return Err(invalid(format!(
                "an account's name is 1 to {MAX_ACCOUNT} bytes, and {account:?} is not"
            )));
        }
        let hex = account.bytes().map(|b| format!("{b:02x}")).collect();
        Ok(Tenancy {
            memory,
            account,
            hex,
            weight: u64::from(weight),
        })
    }

    /// The rule of room over a node capped at `cap` MiB. Any start that
    /// fits is granted, and shares bind only when room is short.
    fn rule(cap: u64) -> Rule {
        Rule {
            part: cap,
            floor: 0,
            kept: 0,
            newcomer: 0,
            binds: Binds::WhenShort,
        }
    }

    /// Takes the room of the worker `peer`, whose manifest gives it
    /// `memory_mb` MiB, with what the host commits of its own for it
    /// ([`HOST_MB`]), as a lease that holds it until it is dropped or its
    /// process ends, or refuses. It blocks its thread while another start
    /// of the node holds the gate, and reads every lease of the node.
    pub(super) fn take(&self, memory_mb: u64, peer: PeerId) -> Result<Lease, HostError> {
        let mb = lease(memory_mb);
        let dir = &self.memory.dir;
        let gate = gate(dir)?;
        let cap = cap(dir)?;
        let leases = Leases::read(dir, cap)?;
        // Numbers rise above every live lease's, so the oldest has the
        // lowest.
        let number = next(leases.highest)?;
        self.admits(leases, cap, mb)?;
        let (path, file) = create(dir, number, |number| {
            format!(
                "{FORMAT}-{number:020}-{mb}-{}-{peer}-{}{LEASE}",
                self.weight, self.hex
            )
        })?;
        // Nobody else has it yet, so this takes the lock at once.
        file.lock()?;
        drop(gate);
        // The process's job, if it has one, allows the room before the
        // worker runs, or the start is refused and the lease goes.
        if let Err(e) = job::took(mb) {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        Ok(Lease {
            _file: file,
            path,
            mb,
        })
    }

    /// Whether a start of `mb` MiB fits beside `leases` under `cap`, or
    /// why not.
    fn admits(&self, leases: Leases, cap: u64, mb: u64) -> Result<(), HostError> {
        let mine = leases.held(&self.hex);
        let others = leases.weights_beside(&self.hex);
        let rule = Self::rule(cap);
        let ask = Ask {
            n: mb,
            mine,
            weight: self.weight,
            others,
            total: leases.total,
        };
        let cause = match rule.admits(ask) {
            Ok(()) => return Ok(()),
            Err(Past::Never(most_mb)) => NoRoom::TooLarge {
                needs_mb: mb,
                most_mb,
            },
            Err(Past::Room { share, .. } | Past::Share(share)) => NoRoom::Full {
                needs_mb: mb,
                held_mb: leases.total,
                cap_mb: cap,
                under_share: (mine + mb <= share)
                    .then(|| leases.furthest_over(&rule, &self.hex, others + self.weight))
                    .flatten(),
            },
        };
        Err(HostError::NoRoom(Box::new(Refusal {
            account: self.account.clone(),
            cause,
            odd: leases.odd,
        })))
    }
}

/// Room that a worker holds in the node's memory. Dropped, it frees the
/// room, and lowers the limit of its process's job; when its process ends,
/// the system lets go of its lock, and the next start that reads the leases
/// finds it free.
///
/// Windows locks a file's bytes against every other handle, so no other
/// process reads a held lease, and what a lease says is in its name.
/// Windows also lets go of a dead process's locks after a delay of its
/// own, which it does not bound, and its lease counts until then, which
/// errs toward refusing.
#[derive(Debug)]
pub(super) struct Lease {
    /// Locked while the lease holds room, and closed after its file is
    /// removed.
    _file: File,
    path: PathBuf,
    /// What it holds, in MiB.
    mb: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        job::freed(self.mb);
    }
}

/// What one account's live leases hold.
#[derive(Debug, Default)]
struct Holder {
    held: u64,
    /// Its weight in its newest lease, and that lease's number.
    weight: (u64, u64),
    /// Its oldest lease's number, MiB and worker.
    oldest: Option<(u64, u64, PeerId)>,
}

/// What the live leases of a node hold.
#[derive(Debug, Default)]
struct Leases {
    /// MiB held by every account.
    total: u64,
    /// The highest number of a live lease.
    highest: u64,
    /// By account, as the leases' names write it.
    holders: BTreeMap<String, Holder>,
    /// The entries counted as held that are not leases as the host makes
    /// them.
    odd: Vec<String>,
}

impl Leases {
    /// Reads the leases in `dir`, and removes those whose process ended,
    /// whatever their names. A held lease whose name does not read holds
    /// all of `cap`.
    fn read(dir: &Path, cap: u64) -> Result<Self, HostError> {
        let mut leases = Leases::default();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.ends_with(LEASE) {
                continue;
            }
            let live = live(&entry.path());
            if live == Live::Gone {
                continue;
            }
            let Some((number, mb, weight, peer, account)) = parse(name) else {
                leases.odd.push(name.to_owned());
                leases.total = leases.total.saturating_add(cap);
                continue;
            };
            if live == Live::Odd {
                leases.odd.push(name.to_owned());
            }
            leases.total = leases.total.saturating_add(mb);
            leases.highest = leases.highest.max(number);
            let holder = leases.holders.entry(account.to_owned()).or_default();
            holder.held = holder.held.saturating_add(mb);
            if number >= holder.weight.1 {
                holder.weight = (weight, number);
            }
            if holder.oldest.is_none_or(|(n, _, _)| number < n) {
                holder.oldest = Some((number, mb, peer));
            }
        }
        leases.odd.sort();
        Ok(leases)
    }

    /// What the account written `hex` holds.
    fn held(&self, hex: &str) -> u64 {
        self.holders.get(hex).map_or(0, |h| h.held)
    }

    /// The weights of the accounts other than `hex` that hold room, summed.
    fn weights_beside(&self, hex: &str) -> u64 {
        self.holders
            .iter()
            .filter(|(a, _)| *a != hex)
            .map(|(_, h)| h.weight.0)
            .sum()
    }

    /// The account other than `hex` furthest above its share, its shares
    /// taken over weights that sum to `all`, with the oldest of its leases.
    /// Of two as far above, the one whose name sorts first.
    fn furthest_over(&self, rule: &Rule, hex: &str, all: u64) -> Option<Over> {
        let mut furthest: Option<(u64, Over)> = None;
        for (account, holder) in self.holders.iter().filter(|(a, _)| *a != hex) {
            let share = rule.share(holder.weight.0, all - holder.weight.0);
            let Some(excess) = holder.held.checked_sub(share).filter(|e| *e > 0) else {
                continue;
            };
            if furthest.as_ref().is_some_and(|(e, _)| *e >= excess) {
                continue;
            }
            let Some((lease, lease_mb, peer)) = holder.oldest else {
                continue;
            };
            let over = Over {
                account: unhex(account),
                held_mb: holder.held,
                share_mb: share,
                lease,
                lease_mb,
                peer,
            };
            furthest = Some((excess, over));
        }
        furthest.map(|(_, over)| over)
    }
}

/// A lease's number, MiB, weight, worker and account, from its name, if
/// it is of this host's format.
fn parse(name: &str) -> Option<(u64, u64, u64, PeerId, &str)> {
    let mut parts = name.strip_suffix(LEASE)?.splitn(6, '-');
    if parts.next()? != FORMAT {
        return None;
    }
    let number = parts.next()?.parse().ok()?;
    let mb = parts.next()?.parse().ok()?;
    let weight = parts.next()?.parse().ok()?;
    let peer = parts.next()?.parse().ok()?;
    let account = parts.next()?;
    Some((number, mb, weight, peer, account))
}

/// The name of an account, from the way its leases write it.
fn unhex(hex: &str) -> String {
    let bytes: Vec<u8> = (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Whether a lease still holds room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Live {
    /// Its process holds its lock, or its lock cannot be read.
    Held,
    /// It is gone, or its lock was free and it is removed now, since its
    /// process ended.
    Gone,
    /// It is not a regular file, or could not be opened for a reason other
    /// than being gone, so it counts as held, and is reported.
    Odd,
}

/// Whether the lease at `path` still holds room. It is opened without
/// following a link and without waiting, as a pipe would make it wait.
/// Only a lease that is not there is gone, and any other error counts as
/// held, which errs toward refusing.
fn live(path: &Path) -> Live {
    let file = match open_lease(path) {
        Ok(Some(file)) => file,
        Ok(None) => return Live::Odd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Live::Gone,
        Err(_) => return Live::Odd,
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = std::fs::remove_file(path);
            Live::Gone
        }
        Err(TryLockError::WouldBlock) => Live::Held,
        Err(TryLockError::Error(_)) => Live::Odd,
    }
}

/// Opens the lease at `path` if it is a regular file, or gives `None`.
#[cfg(unix)]
fn open_lease(path: &Path) -> std::io::Result<Option<File>> {
    use rustix::fs::{FileType, Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, Mode::empty())?;
    let stat = rustix::fs::fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    Ok(Some(File::from(fd)))
}

/// Opens the lease at `path` if it is a regular file, or gives `None`.
#[cfg(not(unix))]
fn open_lease(path: &Path) -> std::io::Result<Option<File>> {
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Ok(None);
    }
    Ok(Some(File::open(path)?))
}

/// The number after `number`, or a refusal once every number is used.
fn next(number: u64) -> Result<u64, HostError> {
    number
        .checked_add(1)
        .ok_or_else(|| invalid("the node's leases have used every number".into()))
}

/// Creates the lease that `name` names for `number`, or for the next
/// number whose name is free, since a lease whose removal failed may still
/// hold a name that no live lease's number accounts for.
fn create(
    dir: &Path,
    mut number: u64,
    name: impl Fn(u64) -> String,
) -> Result<(PathBuf, File), HostError> {
    loop {
        let path = dir.join(name(number));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => number = next(number)?,
            Err(e) => return Err(e.into()),
        }
    }
}

/// The node's gate, locked until the file it gives is dropped.
fn gate(dir: &Path) -> Result<File, HostError> {
    let gate = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(GATE))?;
    gate.lock()?;
    Ok(gate)
}

/// The lease of a worker whose manifest gives it `memory_mb` MiB, in MiB,
/// the one formula of a lease's size.
fn lease(memory_mb: u64) -> u64 {
    memory_mb.saturating_add(HOST_MB)
}

/// The operator's cap in `dir`, in MiB.
fn cap(dir: &Path) -> Result<u64, Error> {
    setting(dir, CAP)
}

/// The node-wide setting in `dir` that the file `name` holds, in MiB.
fn setting(dir: &Path, name: &str) -> Result<u64, Error> {
    let text = std::fs::read_to_string(dir.join(name))?;
    text.trim().parse().map_err(|_| {
        Error::new(
            ErrorKind::InvalidData,
            format!("the node's {name} is {text:?}"),
        )
    })
}

/// Writes `value` as the node-wide setting that the file `name` in `dir`
/// holds, under the gate, if it has none yet, or refuses a value other than
/// the one written, which `said` names. A setting is written once, so the
/// processes of a node never judge by two.
fn once(dir: &Path, name: &str, value: u64, said: &str) -> Result<(), HostError> {
    let _gate = gate(dir)?;
    match setting(dir, name) {
        Ok(held) if held == value => Ok(()),
        Ok(held) => Err(invalid(format!(
            "the node's memory at {} is {said} {held} MiB, and was given {value} MiB; \
             it is written once",
            dir.display()
        ))),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let new = dir.join(format!("{name}.new"));
            std::fs::write(&new, format!("{value}\n"))?;
            std::fs::rename(&new, dir.join(name))?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn invalid(why: String) -> HostError {
    HostError::Io(Error::new(ErrorKind::InvalidInput, why))
}

/// Limits the cgroup v2 at `path` to `max_mb` MiB, and puts this process
/// in it.
#[cfg(target_os = "linux")]
fn limit(path: &Path, max_mb: u64) -> Result<(), HostError> {
    let bytes = max_mb.saturating_mul(1 << 20);
    std::fs::write(path.join("memory.max"), format!("{bytes}\n"))?;
    std::fs::write(
        path.join("cgroup.procs"),
        format!("{}\n", std::process::id()),
    )?;
    Ok(())
}

/// Cgroups are Linux's. Elsewhere the program limits its processes with
/// what its system offers, and the leases hold the cap.
#[cfg(not(target_os = "linux"))]
fn limit(_path: &Path, _max_mb: u64) -> Result<(), HostError> {
    Err(no_cgroups())
}

/// The refusal of a cgroup on a system that has none.
fn no_cgroups() -> HostError {
    HostError::Io(Error::new(
        ErrorKind::Unsupported,
        "cgroups are Linux's, and this system has none",
    ))
}

/// What the live leases in `dir` hold, in MiB, and the entries counted as
/// held that are not leases.
#[cfg(test)]
pub(super) fn held(dir: &Path) -> (u64, Vec<String>) {
    let _gate = gate(dir).unwrap();
    let leases = Leases::read(dir, cap(dir).unwrap()).unwrap();
    (leases.total, leases.odd)
}

mod job;

#[cfg(test)]
mod tests;
