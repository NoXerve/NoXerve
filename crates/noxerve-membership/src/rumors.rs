//! The rumors a member still spreads, in the order it sends them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use noxerve_placement::WorkerId;

use crate::wire::Update;

/// Rumors waiting to be piggybacked: one per member. Refutations go first,
/// then failure news (suspicions, deaths, departures), then join and
/// metadata news. Verdicts race against failure news, and a refutation is
/// the only news that stops a false death: when many members fail at once,
/// fresh suspicions and confirmations keep coming, and must not crowd it
/// out. Within each class, least-sent rumors go first, and the newest
/// among equals.
#[derive(Clone, Default)]
pub(super) struct Rumors {
    by_id: BTreeMap<WorkerId, Rumor>,
    queue: BTreeSet<RumorKey>,
    next: u64,
}

#[derive(Clone)]
struct Rumor {
    update: Update,
    key: RumorKey,
}

/// (class; times sent; newest first; member).
type RumorKey = (Class, u32, Reverse<u64>, WorkerId);

/// The priority class of a rumor, highest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Class {
    Refutation,
    Failure,
    News,
}

impl Rumors {
    pub(super) fn push(&mut self, update: Update, class: Class) {
        self.remove(update.id);
        let key = (class, 0, Reverse(self.next), update.id);
        self.next += 1;
        self.queue.insert(key);
        self.by_id.insert(update.id, Rumor { update, key });
    }

    pub(super) fn remove(&mut self, id: WorkerId) {
        if let Some(r) = self.by_id.remove(&id) {
            self.queue.remove(&r.key);
        }
    }

    /// The class of the rumor about `id`, if one is queued.
    pub(super) fn class_of(&self, id: WorkerId) -> Option<Class> {
        self.by_id.get(&id).map(|r| r.key.0)
    }

    pub(super) fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Takes up to `max` rumors, `first`'s before all others if there is
    /// one, and counts the transmission. A rumor that says what `out` holds
    /// already waits for another message.
    pub(super) fn take(&mut self, max: usize, limit: u32, first: WorkerId, out: &mut Vec<Update>) {
        let mut picked = Vec::with_capacity(max);
        if max > 0
            && let Some(r) = self.by_id.get(&first)
        {
            picked.push(r.key);
        }
        picked.extend(
            self.queue
                .iter()
                .filter(|k| k.3 != first && !out.contains(&self.by_id[&k.3].update))
                .take(max - picked.len())
                .copied(),
        );
        for key in picked {
            self.queue.remove(&key);
            let (class, sent, order, id) = key;
            let r = self
                .by_id
                .get_mut(&id)
                .expect("every queued rumor has an entry");
            out.push(r.update.clone());
            if sent + 1 >= limit {
                self.by_id.remove(&id);
            } else {
                r.key = (class, sent + 1, order, id);
                self.queue.insert(r.key);
            }
        }
    }
}

#[cfg(test)]
mod rumor_tests {
    use super::*;
    use crate::wire::{Meta, Status};

    fn u(id: WorkerId) -> Update {
        Update {
            id,
            incarnation: 0,
            status: Status::Alive,
            addr: String::new(),
            meta: Meta::new(),
            accuser: None,
        }
    }

    #[test]
    fn a_new_rumor_goes_first() {
        let mut r = Rumors::default();
        for id in 0..100 {
            r.push(u(id), Class::News);
        }
        let mut out = Vec::new();
        for _ in 0..10 {
            r.take(16, 16, 999, &mut out);
        }
        r.push(u(500), Class::News);
        out.clear();
        r.take(16, 16, 999, &mut out);
        assert_eq!(
            out[0].id,
            500,
            "{:?}",
            out.iter().map(|u| u.id).collect::<Vec<_>>()
        );
    }
}
