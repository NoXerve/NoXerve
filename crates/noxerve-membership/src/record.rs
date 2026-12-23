//! What a member keeps about each other member: its record, a suspicion
//! that stands against it, and its entry once it is lost.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use super::Member;
use crate::config::Config;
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
    /// The arrival that brought it into the view: the first, the second
    /// and so on that this member counted.
    pub(super) arrival: u64,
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
            arrival: 0,
        }
    }
}

/// How many of its own rounds back a member counts what it heard from a
/// witness: those in which the witness spoke last, and the one before. A
/// witness that went silent since, or that left, no longer counts.
pub(super) const FRESH_ROUNDS: u64 = 2;

/// A running suspicion: who accused, and the progress of the others while
/// it stood.
#[derive(Clone, Debug, Default)]
pub(super) struct Suspicion {
    pub(super) accusers: BTreeSet<WorkerId>,
    /// The members this suspicion is put to; `None` until the call in which
    /// it began is over, and while this member has no list yet.
    pub(super) first: Option<First>,
    /// It stood already when this member joined. The suspect may not know
    /// this member yet, so silence says little: only probes of its own do.
    pub(super) inherited: bool,
    /// The rounds of this member in which a fresh heartbeat came from a
    /// member other than the suspect (or all its rounds, with nobody else
    /// to hear), since the suspicion started or since the suspect was last
    /// heard.
    pub(super) progress: u64,
    /// This round is already counted as progress.
    pub(super) counted: bool,
    /// Distinct members those heartbeats came from, up to `witnesses`,
    /// with this member's round of the latest. One that has not been heard
    /// for [`FRESH_ROUNDS`] is replaced by the next one heard.
    pub(super) witnesses: BTreeMap<WorkerId, u64>,
    /// The verdict is due, but the suspicion is not confirmed in the view
    /// of now: this member is probing the suspect itself before it gives
    /// one.
    pub(super) checking: bool,
    /// How many more of those probes the suspect has to miss.
    pub(super) checks: u32,
    /// The witnesses were asked whether the suspect refuted the suspicion.
    pub(super) asked: bool,
    /// The round this member last put the suspicion to a member it probed,
    /// so that one that holds the suspect's newer record corrects it.
    pub(super) put: u64,
}

/// The **first members** of a suspicion: those in the view when it began
/// that are still in it, this member and the suspect included. What a
/// verdict needs follows their number, so a member that joins meanwhile,
/// whom nobody asked about the suspect, raises nothing, and one that dies
/// or leaves lowers it.
#[derive(Clone, Copy, Debug)]
pub(super) struct First {
    /// The arrivals this member had counted when the suspicion began: a
    /// member that came later is a newcomer.
    pub(super) arrivals: u64,
    /// How many first members there are.
    pub(super) members: usize,
}

impl Suspicion {
    /// A suspicion that begins now, raised by `accuser` if it is known.
    pub(super) fn new(accuser: Option<WorkerId>) -> Self {
        Self {
            accusers: accuser.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Whether the progress is enough for a verdict in a view of `n`
    /// members, of which `accusers` accuse the suspect.
    pub(super) fn waited_in(&self, n: usize, accusers: usize, config: &Config) -> bool {
        self.rounds_left(n, accusers, config) == 0
    }

    /// The rounds of progress that are missing until a verdict in a view of
    /// `n` members, of which `accusers` accuse the suspect.
    pub(super) fn rounds_left(&self, n: usize, accusers: usize, config: &Config) -> u64 {
        config
            .suspicion_rounds_after(n, accusers.saturating_sub(1))
            .saturating_sub(self.progress)
    }

    /// Whether a verdict is due in the view of now, of `n` members, as if
    /// all of them were first members.
    pub(super) fn due_now(
        &self,
        n: usize,
        accusers: usize,
        witnesses: usize,
        config: &Config,
    ) -> bool {
        witnesses >= config.witnesses_in(n) && self.waited_in(n, accusers, config)
    }

    /// Records that witness `from` was heard in round `round`: in place of
    /// one that went silent, if there are `most` already.
    pub(super) fn witnessed(&mut self, from: WorkerId, round: u64, most: usize) {
        if let Some(r) = self.witnesses.get_mut(&from) {
            *r = round;
            return;
        }
        if self.witnesses.len() >= most {
            let silent = self
                .witnesses
                .iter()
                .filter(|&(_, &r)| r + FRESH_ROUNDS < round)
                .min_by_key(|&(&id, &r)| (r, id))
                .map(|(&id, _)| id);
            let Some(silent) = silent else { return };
            self.witnesses.remove(&silent);
        }
        self.witnesses.insert(from, round);
    }

    /// The suspect was heard from: the count starts again.
    pub(super) fn restart(&mut self) {
        self.progress = 0;
        self.counted = false;
        self.witnesses.clear();
        self.checking = false;
        self.asked = false;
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
