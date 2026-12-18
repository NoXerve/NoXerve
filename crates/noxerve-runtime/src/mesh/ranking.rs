//! The members as placement ranks them for a key, and where calls go.
//!
//! A ranking costs a hash for each member. In a group of some size, the
//! first few of the rankings asked for are kept until the view changes: a
//! worker asks for the same keys again and again, those of its state, its
//! holds and the calls it routes. In a small group a ranking costs no more
//! than finding one kept.

use noxerve_placement::place;

use super::*;
use crate::worker::Health;

/// The smallest group in which rankings are kept.
const KEPT_FROM: usize = 32;

/// How many of a ranking are kept.
const KEPT: usize = 8;

/// The most rankings kept, and the longest key of one. Past the most, all
/// are dropped and the ones still asked for come back.
const MOST_KEPT: usize = 1024;
const LONGEST_KEY: usize = 256;

/// How far past the workers a call may try its ranking is looked at first:
/// so many of them may be overloaded or unwell before all of it is.
const SPARE: usize = KEPT - calls::TRIES;

/// The rankings kept, all of one view.
#[derive(Default)]
pub(crate) struct Rankings(Mutex<Option<Kept>>);

struct Kept {
    /// The epoch of the view and its size. A worker's epoch counts every
    /// change of its view but its own leaving, which the size shows.
    of: (u64, usize),
    /// By domain, with its length before it, and key.
    first: BTreeMap<Vec<u8>, Arc<[WorkerId]>>,
}

impl Rankings {
    /// The first `k` of `view` for `key` in `domain`.
    fn place(
        &self,
        salt: &GroupSalt,
        view: &View,
        domain: &[u8],
        key: &[u8],
        k: usize,
    ) -> Vec<WorkerId> {
        if k > KEPT || view.members().len() < KEPT_FROM || domain.len() + key.len() > LONGEST_KEY {
            return place(salt, view, domain, key, k);
        }
        let of = (view.epoch(), view.members().len());
        let mut name = Vec::with_capacity(8 + domain.len() + key.len());
        name.extend_from_slice(&(domain.len() as u64).to_be_bytes());
        name.extend_from_slice(domain);
        name.extend_from_slice(key);
        let kept = {
            let kept = self.0.lock().expect("rankings lock");
            let kept = kept.as_ref().filter(|kept| kept.of == of);
            kept.and_then(|kept| kept.first.get(&name).cloned())
        };
        let first = kept.unwrap_or_else(|| {
            let first: Arc<[WorkerId]> = place(salt, view, domain, key, KEPT).into();
            let mut kept = self.0.lock().expect("rankings lock");
            if kept.as_ref().is_none_or(|kept| kept.of != of) {
                *kept = Some(Kept {
                    of,
                    first: BTreeMap::new(),
                });
            }
            let kept = kept.as_mut().expect("the view's");
            if kept.first.len() >= MOST_KEPT {
                kept.first.clear();
            }
            kept.first.insert(name, first.clone());
            first
        });
        first.iter().copied().take(k).collect()
    }
}

impl Mesh {
    /// The `k` workers placement ranks first for `key` in `domain`.
    pub fn place_in(&self, domain: &[u8], key: &[u8], k: usize) -> Vec<WorkerId> {
        (self.rankings).place(&self.salt, &self.view(), domain, key, k)
    }

    /// The `k` of `members` that placement ranks first for `key` in
    /// `domain`, in rank order.
    pub(crate) fn place_among(
        &self,
        members: impl IntoIterator<Item = WorkerId>,
        domain: &[u8],
        key: &[u8],
        k: usize,
    ) -> Vec<WorkerId> {
        place(&self.salt, &View::new(0, members), domain, key, k)
    }

    /// The `k` workers responsible for `key`, as `group.place` answers.
    pub fn place(&self, key: &[u8], k: usize) -> Vec<WorkerId> {
        self.place_in(self.service.as_bytes(), key, k)
    }

    /// Counts the changes to what this worker knows of its group: the
    /// members, their metadata and its own. What was read of them stands
    /// while the count, read before, stays the same.
    pub(crate) fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    /// This worker, its health and the time, for a choice.
    pub(super) fn own(&self) -> calls::Own {
        let health = self.announced(wire::META_HEALTH);
        calls::Own {
            me: (self.me, Health::of_meta(health.as_deref())),
            clock: self.now(),
        }
    }

    /// The first `few` workers that a call with `key` tries: of
    /// placement's ranking over the view (without this worker unless
    /// `here`), the first within the load bound, then the rest in rank
    /// order, the healthier before the others.
    pub(crate) fn key_order(&self, key: &[u8], here: bool, few: usize) -> Vec<WorkerId> {
        let view = self.view();
        for reach in [few.saturating_add(SPARE), usize::MAX] {
            let domain = self.service.as_bytes();
            let mut top = (self.rankings).place(&self.salt, &view, domain, key, reach);
            if !here {
                top.retain(|&w| w != self.me);
            }
            let order = calls::Input::Order {
                view: view.clone(),
                here,
                top,
                few,
                own: self.own(),
            };
            if let Some(calls::Output::Order(Some(order))) = self.step_calls(order).pop() {
                return order;
            }
        }
        Vec::new()
    }

    /// Where attempt `attempt` of the call `request` goes, without a key:
    /// the power of two choices over the view's workers not in `tried`,
    /// with this worker as a third candidate when `here` is true; this
    /// worker is left out otherwise. The two are drawn at the call's
    /// request id and the attempt (protocol.md, section 6.10), so an
    /// attempt draws the same whatever other calls drew before it.
    pub(crate) fn choose_any(
        &self,
        here: bool,
        tried: &[WorkerId],
        request: &RequestId,
        attempt: u32,
    ) -> Option<WorkerId> {
        match self.step_calls(calls::Input::Choose {
            here,
            tried: tried.to_vec(),
            request: *request,
            attempt,
            own: self.own(),
        })[..]
        {
            [calls::Output::Chosen(chosen)] => chosen,
            _ => None,
        }
    }
}
