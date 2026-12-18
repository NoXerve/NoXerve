//! What a member keeps about each other member: its record, a suspicion
//! that stands against it, and its entry once it is lost.

use std::collections::BTreeSet;

use noxerve_placement::WorkerId;

use super::Member;
use crate::wire::{CLUSTER_KEY, Meta, Status, Update};

#[derive(Clone, Debug)]
pub(super) struct Record {
    pub(super) incarnation: u64,
    pub(super) status: Status,
    pub(super) addr: String,
    pub(super) meta: Meta,
    /// The largest heartbeat heard from it, at incarnation `beat_at`.
    pub(super) beat: u64,
    pub(super) beat_at: u64,
}

impl Record {
    pub(super) fn new(u: &Update) -> Self {
        Self {
            incarnation: u.incarnation,
            status: u.status,
            addr: u.addr.clone(),
            meta: u.meta.clone(),
            beat: 0,
            beat_at: u.incarnation,
        }
    }
}

/// A running suspicion: who accused, and the progress of the others while
/// it stood.
#[derive(Clone, Debug, Default)]
pub(super) struct Suspicion {
    pub(super) accusers: BTreeSet<WorkerId>,
    /// The rounds of this member in which a fresh heartbeat came from a
    /// member other than the suspect (or all its rounds, in a view too
    /// small for witnesses), since the suspicion started or since the
    /// suspect was last heard.
    pub(super) progress: u64,
    /// A fresh heartbeat from another member already counted in this
    /// round.
    pub(super) counted: bool,
    /// Distinct members those heartbeats came from, up to `witnesses`.
    pub(super) witnesses: BTreeSet<WorkerId>,
    /// The progress is enough but the suspicion is unconfirmed: this
    /// member is probing the suspect itself before it gives a verdict.
    pub(super) checking: bool,
    /// How many of those probes the suspect missed.
    pub(super) failed_checks: u32,
}

impl Suspicion {
    /// The suspect was heard from: the count starts again.
    pub(super) fn restart(&mut self) {
        self.progress = 0;
        self.counted = false;
        self.witnesses.clear();
        self.checking = false;
        self.failed_checks = 0;
    }
}

/// A member this member held in its view and then saw declared dead:
/// where to try it again, in case it is alive on the other side of a
/// partition.
#[derive(Clone, Debug)]
pub(super) struct Lost {
    pub(super) addr: String,
    pub(super) meta: Meta,
    /// The incarnation it was declared dead at.
    pub(super) incarnation: u64,
    /// The round it was lost.
    pub(super) since: u64,
    /// The round of the next attempt, or of the next look at whether this
    /// member is one of those that try it.
    pub(super) next: u64,
}

#[derive(Clone, Debug)]
pub(super) struct Joining {
    pub(super) seeds: Vec<String>,
    pub(super) next: usize,
    /// The address tried last.
    pub(super) last: Option<String>,
    pub(super) retry_at: u64,
}

/// A member's cluster from its metadata, "" without one.
pub(super) fn cluster(meta: &Meta) -> &str {
    meta.get(CLUSTER_KEY).map_or("", String::as_str)
}

pub(super) fn member(id: WorkerId, r: &Record) -> Member<'_> {
    Member {
        id,
        incarnation: r.incarnation,
        status: r.status,
        addr: &r.addr,
        meta: &r.meta,
    }
}
