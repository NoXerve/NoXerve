//! What the waits model counts of the messages its runs send.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};

use noxerve_replication::hold::{HoldRequest, RoundId};

use super::World;

/// What one candidate sent: rounds and requests of each kind (pre-vote,
/// grant, confirm, release), withdrawals, and messages to other members.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Count {
    /// Rounds begun, by kind.
    pub rounds: [u8; 4],
    /// Requests sent, by kind.
    pub requests: [u8; 4],
    /// Withdrawals.
    pub withdraws: u8,
    /// Messages to other members.
    pub peers: u8,
    /// The last round of each kind.
    last: [Option<RoundId>; 4],
}

impl Count {
    pub(super) fn request(&mut self, r: &HoldRequest) {
        let k = match r {
            HoldRequest::PreVote { .. } => 0,
            HoldRequest::Grant { .. } => 1,
            HoldRequest::Confirm { .. } => 2,
            HoldRequest::Release { .. } => 3,
        };
        if self.last[k] != Some(r.round()) {
            self.last[k] = Some(r.round());
            self.rounds[k] = self.rounds[k].saturating_add(1);
        }
        self.requests[k] = self.requests[k].saturating_add(1);
    }
}

/// What a check saw over the states it explored: the states past the
/// bound, and the most of each count.
#[derive(Debug, Default)]
pub struct Seen {
    /// States in which the members had sent more than their allowance
    /// ([`super::WaitsModel::allowance`]):
    /// the search goes no further from them, so a check that has any is
    /// incomplete.
    pub over: AtomicUsize,
    /// The most messages a run sent.
    pub sent: AtomicU32,
    /// The most messages a run sent before any candidate held: what it
    /// cost to reach a holder.
    pub to_holder: AtomicU32,
    /// The most messages a run sent per event and the start
    /// ([`WaitsModel::events`](super::WaitsModel::events)), in hundredths.
    pub per_event: AtomicU32,
    /// The most attempts (pre-vote rounds) of all candidates a run made
    /// per event and the start, in hundredths: the bound allows each
    /// candidate one attempt per event.
    pub attempts: AtomicU32,
    /// Per candidate, the most rounds of each kind: pre-vote, grant,
    /// confirm, release.
    pub rounds: [AtomicU8; 4],
    /// Per candidate, the most requests of each kind.
    pub requests: [AtomicU8; 4],
    /// Per candidate, the most withdrawals.
    pub withdraws: AtomicU8,
    /// Per candidate, the most messages to other members.
    pub peers: AtomicU8,
    /// Per candidate, the most second answers of voters.
    pub second: AtomicU8,
    /// What each candidate sent on a run that sent the most, and the
    /// rounds it was in at its end: which messages make a run long.
    pub longest: Mutex<Option<Longest>>,
}

/// A run that sent the most messages, as far as it went.
#[derive(Clone, Debug)]
pub struct Longest {
    /// Messages sent.
    pub sent: u32,
    /// What each candidate sent.
    pub by: [Count; 3],
    /// Answers of voters to a pre-vote that waited, to each candidate.
    pub second: [u8; 3],
    /// The messages in flight at its end.
    pub in_flight: String,
}

impl Seen {
    pub(super) fn take(&self, w: &World, events: u32, over: bool) {
        let max = |a: &AtomicU8, v: u8| a.fetch_max(v, Ordering::Relaxed);
        if w.holds == 0 {
            self.to_holder.fetch_max(w.sent, Ordering::Relaxed);
        }
        (self.per_event).fetch_max(w.sent * 100 / (1 + events), Ordering::Relaxed);
        let attempts: u32 = w.by.iter().map(|b| u32::from(b.rounds[0])).sum();
        (self.attempts).fetch_max(attempts * 100 / (1 + events), Ordering::Relaxed);
        if self.sent.fetch_max(w.sent, Ordering::Relaxed) < w.sent {
            let mut longest = self.longest.lock().expect("not poisoned");
            if longest.as_ref().is_none_or(|l| l.sent < w.sent) {
                *longest = Some(Longest {
                    sent: w.sent,
                    by: w.by.clone(),
                    second: w.second,
                    in_flight: w.in_flight(),
                });
            }
        }
        if over {
            self.over.fetch_add(1, Ordering::Relaxed);
        }
        for (c, by) in w.by.iter().enumerate() {
            for k in 0..4 {
                max(&self.rounds[k], by.rounds[k]);
                max(&self.requests[k], by.requests[k]);
            }
            max(&self.withdraws, by.withdraws);
            max(&self.peers, by.peers);
            max(&self.second, w.second[c]);
        }
    }
}
