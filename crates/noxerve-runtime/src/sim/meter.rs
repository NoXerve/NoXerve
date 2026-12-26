//! What a run of the world costs: the frames and bytes its links carry, by
//! kind of message, and what its storage writes and syncs.
//!
//! The world's links and storage tell the [`Meter`] of every frame and every
//! change of a file. It counts those that the open count asks for, between [`World::count`] and [`World::counted`]. The workers know nothing
//! of it, so a run goes the same with it and without it.
//!
//! The **chain** of an operation is the most messages that had to follow one
//! another: a frame sent after others arrived at its sender follows them.
//! A request and its reply are a chain of two, and one round trip.
//!
//! The syncs are those of the files of an operating system
//! ([`crate::storage::Files`]): a write syncs the file and its directory, a
//! new directory syncs the one above it, and a rename syncs the directories
//! it changes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use noxerve_membership::Message;

use super::{Home, World};
use crate::wire::{self, BlobMessage, Frame, HoldMessage, HoldPeer, HoldRequest, StateMessage};

/// Frames of one kind, or of all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sent {
    pub(crate) frames: u64,
    pub(crate) bytes: u64,
}

/// Changes of files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stored {
    pub(crate) writes: u64,
    pub(crate) syncs: u64,
    pub(crate) bytes: u64,
}

/// What one count found, by home.
#[derive(Debug, Default)]
pub(crate) struct Count {
    /// The frames each home sent, by kind.
    pub(crate) sent: BTreeMap<u64, BTreeMap<String, Sent>>,
    /// What each home stored.
    pub(crate) stored: BTreeMap<u64, Stored>,
    /// What all homes stored, by the name of the file.
    pub(crate) files: BTreeMap<String, Stored>,
    /// The frames that arrive at each home: when, and how many messages had
    /// to follow one another until this one.
    arrivals: BTreeMap<u64, Vec<(Duration, u32)>>,
}

impl Count {
    /// The frames and bytes of all kinds together.
    pub(crate) fn total(&self) -> Sent {
        self.sent.values().map(all).fold(Sent::default(), add)
    }

    /// The frames and bytes of each kind, of all homes together.
    pub(crate) fn kinds(&self) -> BTreeMap<String, Sent> {
        let mut kinds: BTreeMap<String, Sent> = BTreeMap::new();
        for (kind, &sent) in self.sent.values().flatten() {
            let all = kinds.entry(kind.clone()).or_default();
            *all = add(*all, sent);
        }
        kinds
    }

    /// What all homes stored together.
    pub(crate) fn disk(&self) -> Stored {
        self.stored.values().fold(Stored::default(), |a, b| Stored {
            writes: a.writes + b.writes,
            syncs: a.syncs + b.syncs,
            bytes: a.bytes + b.bytes,
        })
    }

    /// The longest chain of messages that reached `home` by `now`.
    fn chain(&self, home: u64, now: Duration) -> u32 {
        let arrived = self.arrivals.get(&home).into_iter().flatten();
        arrived
            .filter(|&&(at, _)| at <= now)
            .map(|&(_, chain)| chain)
            .max()
            .unwrap_or(0)
    }
}

/// The frames of all kinds that one home sent.
pub(crate) fn all(kinds: &BTreeMap<String, Sent>) -> Sent {
    kinds.values().copied().fold(Sent::default(), add)
}

fn add(a: Sent, b: Sent) -> Sent {
    Sent {
        frames: a.frames + b.frames,
        bytes: a.bytes + b.bytes,
    }
}

/// What a count asks for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Of {
    /// Kinds of message, by how their names begin.
    pub(crate) kinds: &'static [&'static str],
    /// Files, by a part of their path.
    pub(crate) files: &'static [&'static str],
}

impl Of {
    /// Every message, and every file.
    pub(crate) const ALL: Of = Of {
        kinds: &[""],
        files: &[""],
    };

    fn has_file(&self, path: &Path) -> bool {
        let path = path.to_string_lossy();
        self.files.iter().any(|part| path.contains(part))
    }
}

/// Counts for the world. See the module documentation.
#[derive(Default)]
pub(crate) struct Meter {
    /// Whether the world keeps no trace of its steps: a large group takes
    /// too many.
    pub(super) lean: bool,
    open: Option<(Of, Count)>,
    /// The directories there are, by machine.
    dirs: BTreeSet<(u64, PathBuf)>,
}

impl Meter {
    /// `home` sends `frame`, which arrives at `to` at time `at`.
    pub(super) fn sent(&mut self, now: Duration, homes: (u64, u64), at: Duration, frame: &[u8]) {
        let Some((of, count)) = &mut self.open else {
            return;
        };
        let kind = wire::decode(frame).map_or("no frame".into(), |f| kind_of(&f));
        if !of.kinds.iter().any(|k| kind.starts_with(k)) {
            return;
        }
        let (from, to) = homes;
        let chain = count.chain(from, now) + 1;
        count.arrivals.entry(to).or_default().push((at, chain));
        let sent = count.sent.entry(from).or_default().entry(kind).or_default();
        sent.frames += 1;
        sent.bytes += frame.len() as u64;
    }

    /// `home` on `machine` writes `bytes` to the file `path`.
    pub(super) fn wrote(&mut self, home: u64, machine: u64, path: &Path, bytes: usize) {
        let made = self.make_dir(machine, path);
        self.stored(home, path, 1, made + 2, bytes as u64);
    }

    /// `home` on `machine` appends `bytes` to the file `path`: a sync of
    /// the file, and of the directories it makes.
    pub(super) fn appended(&mut self, home: u64, machine: u64, path: &Path, bytes: usize) {
        let made = self.make_dir(machine, path);
        self.stored(home, path, 1, made + 1, bytes as u64);
    }

    /// `home` on `machine` moves the file or directory `from` to `to`.
    pub(super) fn renamed(&mut self, home: u64, machine: u64, from: &Path, to: &Path) {
        let made = self.make_dir(machine, to);
        let other = u64::from(from.parent() != to.parent());
        self.stored(home, to, 0, made + 1 + other, 0);
    }

    fn stored(&mut self, home: u64, path: &Path, writes: u64, syncs: u64, bytes: u64) {
        if let Some((of, count)) = &mut self.open
            && of.has_file(path)
        {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            for stored in [
                count.stored.entry(home).or_default(),
                count.files.entry(name.unwrap_or_default()).or_default(),
            ] {
                stored.writes += writes;
                stored.syncs += syncs;
                stored.bytes += bytes;
            }
        }
    }

    /// Makes the directory of `path` with those above it, and returns how
    /// many were new.
    fn make_dir(&mut self, machine: u64, path: &Path) -> u64 {
        let above = path.ancestors().skip(1);
        above
            .filter(|d| !d.as_os_str().is_empty())
            .take_while(|d| self.dirs.insert((machine, d.to_path_buf())))
            .count() as u64
    }
}

impl World {
    /// From now on the world keeps no trace of its steps.
    pub(crate) fn lean(&self) {
        self.lock().meter.lean = true;
    }

    /// Starts to count what `of` names.
    pub(crate) fn count(&self, of: Of) {
        self.lock().meter.open = Some((of, Count::default()));
    }

    /// What was sent until now, and the longest chain of messages that
    /// reached `home`.
    pub(crate) fn so_far(&self, home: &Home) -> (Sent, u32) {
        let s = self.lock();
        let (_, count) = s.meter.open.as_ref().expect("a count was started");
        (count.total(), count.chain(home.id, s.now))
    }

    /// What everybody but `home` sent until now: all of it, and the part
    /// of it of `kind`.
    pub(crate) fn so_far_without(&self, home: &Home, kind: &str) -> (Sent, Sent) {
        let s = self.lock();
        let (_, count) = s.meter.open.as_ref().expect("a count was started");
        let others = || count.sent.iter().filter(|(id, _)| **id != home.id);
        let sent = others()
            .map(|(_, sent)| all(sent))
            .fold(Sent::default(), add);
        let of = others().filter_map(|(_, sent)| sent.get(kind).copied());
        (sent, of.fold(Sent::default(), add))
    }

    /// What each home sent until now, by kind.
    pub(crate) fn so_far_by_home(&self) -> BTreeMap<u64, BTreeMap<String, Sent>> {
        let s = self.lock();
        let (_, count) = s.meter.open.as_ref().expect("a count was started");
        count.sent.clone()
    }

    /// Ends the count, and returns it.
    pub(crate) fn counted(&self) -> Count {
        let open = self.lock().meter.open.take();
        open.expect("a count was started").1
    }
}

/// The name of a kind of message: its mechanism, then what it says.
fn kind_of(frame: &Frame) -> String {
    let (of, says) = match frame {
        Frame::Hello(_) => ("link", "hello"),
        Frame::Join(_) => ("link", "join"),
        Frame::Joining(_) => ("link", "joining"),
        Frame::Admitted(_) => ("link", "admitted"),
        Frame::Refused(_) => ("link", "refused"),
        Frame::WatchStart(_) => ("link", "watch-start"),
        Frame::StartGone(_) => ("link", "start-gone"),
        Frame::Membership(m) => ("membership", membership(m)),
        Frame::Call(_) => ("call", "request"),
        Frame::Invoke(_) => ("call", "invoke"),
        Frame::Reply(_) => ("call", "reply"),
        Frame::Release(_) => ("call", "release"),
        Frame::State(s) => {
            let (of, says) = state(&s.message);
            match s.name.starts_with("noxerve:") {
                true => return format!("{}.{of}.{says}", &s.name["noxerve:".len()..]),
                false => (of, says),
            }
        }
        Frame::Hold(h) => ("hold", hold(&h.message)),
        Frame::Blob(b) => ("blob", blob(&b.message)),
        Frame::LocalHold(_) | Frame::LocalHoldReply(_) | Frame::LocalHoldEvent(_) => {
            ("local hold", "any")
        }
        Frame::RelayOpen(_)
        | Frame::RelayOpened(_)
        | Frame::RelayRefused(_)
        | Frame::RelayData(_)
        | Frame::RelayCredit(_)
        | Frame::RelayClose(_) => ("relay", "any"),
        Frame::EffectWait(_) => ("effects", "wait"),
        Frame::EffectDone(_) => ("effects", "done"),
        Frame::Echo(_) | Frame::Echoed(_) => ("link", "echo"),
        Frame::Drain(_) => ("link", "drain"),
    };
    format!("{of}.{says}")
}

fn membership(message: &Message) -> &'static str {
    match message {
        // Its answer has the same form.
        Message::Sync { .. } => "full list",
        other => other.kind(),
    }
}

fn state(message: &StateMessage) -> (&'static str, &'static str) {
    match message {
        StateMessage::MapDelta(_) => ("map", "delta"),
        StateMessage::MapDigest(_) => ("map", "digest"),
        StateMessage::MapRepair { .. } => ("map", "repair"),
        StateMessage::MapHandOver { .. }
        | StateMessage::MapHeld { .. }
        | StateMessage::MapLeaving { .. } => ("map", "leave"),
        StateMessage::MapGet { .. } => ("map", "get"),
        StateMessage::MapGot { .. } => ("map", "got"),
        StateMessage::WatchOpen { .. }
        | StateMessage::WatchBatch { .. }
        | StateMessage::WatchClose { .. } => ("map", "watch"),
        StateMessage::RegisterRequest { .. } => ("register", "request"),
        StateMessage::RegisterReply { .. } => ("register", "reply"),
        StateMessage::EpochRequest { .. } => ("register", "epoch request"),
        StateMessage::EpochReply { .. } => ("register", "epoch reply"),
        StateMessage::RegisterKeys { .. } | StateMessage::RegisterKeysAnswer { .. } => {
            ("register", "keys")
        }
    }
}

fn hold(message: &HoldMessage) -> &'static str {
    match message {
        HoldMessage::Request { request, .. } => match request {
            HoldRequest::PreVote { .. } => "ask",
            HoldRequest::Grant { .. } => "grant",
            HoldRequest::Confirm { .. } => "confirm",
            HoldRequest::Release { .. } => "release",
        },
        HoldMessage::Reply { .. } => "vote",
        HoldMessage::Voters(_) => "voters",
        HoldMessage::Withdraw { .. } => "withdraw",
        HoldMessage::Peer { message, .. } => match message {
            HoldPeer::Back { .. } => "back",
            HoldPeer::TakeOver { .. } => "take over",
            HoldPeer::Unreleased { .. } => "unreleased",
        },
        HoldMessage::Holder { .. } => "holder",
        HoldMessage::Proof(_) => "proof",
    }
}

fn blob(message: &BlobMessage) -> &'static str {
    match message {
        BlobMessage::Pin { .. } => "pin",
        BlobMessage::Unpin { .. } => "unpin",
        BlobMessage::Pinned { .. } | BlobMessage::Unpinned { .. } => "pinned",
        BlobMessage::Get { .. } => "get",
        BlobMessage::Item { .. } => "item",
        BlobMessage::Missing { .. } => "missing",
    }
}
