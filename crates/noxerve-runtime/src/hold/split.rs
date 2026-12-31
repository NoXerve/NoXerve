//! The first sets in use that a worker knows (protocol, voter set, rule 3):
//! one it asks before its own pin, and its voter stands on; of two it holds
//! neither, and its program is told so, until a person forces one
//! (section 13, item 26).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use noxerve_placement::WorkerId;

use noxerve_replication::hold::{HoldReply, MoveCertificate, Refusal, RoundId, follow};
use noxerve_replication::sets::on_lineage;

use super::desk::Desk;
use super::{HoldRt, RtState};
use crate::machines::pins::Pins;
use crate::mesh::Mesh;

type Looked = (u64, usize, usize, usize, Option<Vec<WorkerId>>);

/// What this worker's candidate knows of the first sets in use, in one
/// start.
#[derive(Default)]
pub(super) struct Firsts {
    /// The first sets voters answered they are pinned to, each with them.
    named: BTreeMap<Vec<WorkerId>, BTreeSet<WorkerId>>,
    /// What it last looked at: the changes to what it knows of the group,
    /// how many sets its catch-up and the voters named, how many moves it
    /// knows, and the set it held on.
    looked: Option<Looked>,
    /// The one first set in use it knows of, if it knows one alone.
    one: Option<Vec<WorkerId>>,
    /// Two first sets in use, once it knows them.
    pub(super) two: Option<(Vec<WorkerId>, Vec<WorkerId>)>,
    /// The first set the candidate's requests name now, with the newest
    /// round a request named something else in: a reply to a later round
    /// answered that set.
    asked: Option<(Vec<WorkerId>, Option<RoundId>)>,
    /// The newest round the candidate sent a request in.
    sent: Option<RoundId>,
}

impl Firsts {
    /// The candidate sent a request of `round` that names `set`, a first
    /// set, or one a move made if `first` is false.
    pub(super) fn sent(&mut self, round: RoundId, set: &[WorkerId], first: bool) {
        let same = self.asked.as_ref().is_some_and(|(s, _)| s == set);
        if !first {
            self.asked = None;
        } else if !same {
            self.asked = Some((set.to_vec(), self.sent));
        }
        self.sent = self.sent.max(Some(round));
    }

    /// The first set that the request a reply of `round` answers named,
    /// if it is known to have named one.
    fn asked_in(&self, round: RoundId) -> Option<&[WorkerId]> {
        let (set, after) = self.asked.as_ref()?;
        after.is_none_or(|after| round > after).then_some(set)
    }

    /// Voter `from` answered that it is pinned to the first set `set`.
    pub(super) fn named(&mut self, from: WorkerId, set: &[WorkerId]) {
        if !set.is_empty() {
            self.named.entry(set.to_vec()).or_default().insert(from);
        }
    }
}

/// Takes voter `from`'s `reply` to this worker's candidate as a sign of its
/// pin (protocol, voter set, rule 3): a voter grants, or refuses for an
/// epoch, a version or a holder, only on the set it is pinned to; one not
/// pinned answers `recovering`, with the set it places, or yes to a
/// pre-vote. So, to a request for a first set, a grant or any refusal but
/// `recovering` counts the voter as pinned to that set, and names it: a
/// set of this worker's own choice is placed no more. A voter that dropped
/// its first pin by rule 7 keeps its promise, and may refuse a set that
/// its placement gives for an epoch too: it counts as pinned to it one
/// answer early, which costs at most a set counted in use, never a grant.
/// The set is the one the reply's round asked: an answer to an attempt
/// on another set, late, names nothing of the set asked now.
pub(super) fn shows_pin(st: &mut RtState, from: WorkerId, reply: &HoldReply) {
    let pinned = match *reply {
        HoldReply::Granted { .. } => true,
        HoldReply::PreVote { refusal, .. } => refusal.is_some_and(|r| r != Refusal::Recovering),
        HoldReply::Refused { refusal, .. } => refusal != Refusal::Recovering,
        // Answers to a holder's confirm or release: its set is certified.
        HoldReply::Confirmed { .. } | HoldReply::Released { .. } => false,
    };
    let asked = st.firsts.asked_in(reply.round()).map(<[WorkerId]>::to_vec);
    let Some(asked) = asked.filter(|asked| pinned && asked.contains(&from)) else {
        return;
    };
    st.firsts.named(from, &asked);
    st.chosen = false;
}

/// What a voter pinned to a set of another lineage than a move's answers
/// its `look` with: its first set, or the moves that made its pin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Elsewhere {
    First(Vec<WorkerId>),
    Moved(Vec<MoveCertificate>),
}

impl Desk {
    /// The set of another lineage this voter is pinned to, which it names
    /// to a move's `look` from `from` instead of `ready`: inside no set of
    /// the move's lineage, its members keep epochs that no floor of the
    /// move reaches (protocol, voter set, moves).
    pub(super) fn looks_elsewhere(&self, from: &[WorkerId]) -> Option<Elsewhere> {
        let (pin, moves) = self.pinned_moves()?;
        let first = moves.first().map_or(pin.as_slice(), |m| m.from.as_slice());
        let passed = std::iter::once(first).chain(moves.iter().map(|m| m.to.as_slice()));
        if on_lineage(&pin, passed, from) {
            return None;
        }
        Some(match moves.is_empty() {
            true => Elsewhere::First(pin),
            false => Elsewhere::Moved(moves),
        })
    }
}

impl HoldRt {
    /// Voter `from` of the set a move of this worker's goes to answered its
    /// `look` with a set of another lineage it is pinned to: it takes no
    /// part in the move. A first set this worker counts as a pin of it; it
    /// holds neither of two first sets in use (rule 3). Moves, valid from
    /// a first set this worker's own lineage did not start from, show that
    /// lineage in use beside its own, which it holds on: it holds neither.
    pub(super) fn look_refused(
        &self,
        mesh: &Arc<Mesh>,
        st: &mut RtState,
        from: WorkerId,
        elsewhere: Elsewhere,
    ) {
        let chain = match elsewhere {
            Elsewhere::First(set) => {
                st.firsts.named(from, &set);
                return self.look_in_use(mesh, st);
            }
            Elsewhere::Moved(chain) => chain,
        };
        let (Some(first), Some(own)) = (chain.first(), st.voters.clone()) else {
            return;
        };
        let own = st.moves.first().map_or(own, |m| m.from.clone());
        let Ok(config) = self.options.config(first.from.clone(), self.instance(mesh)) else {
            return;
        };
        let (instance, faults, scheme) = (config.instance(), config.faults(), config.scheme());
        if own == first.from || follow(&chain, &first.from, instance, faults, scheme).is_err() {
            return;
        }
        let two = (own, first.from.clone());
        st.firsts.two = Some(two.clone());
        st.firsts.one = None;
        st.first_sets = Some(two);
        self.changed.notify_waiters();
    }

    /// Looks at the first sets in use that this worker knows: its voter's pin,
    /// the sets voters answered with, those its catch-up learned, and those
    /// certified, which a member advertises or this worker held on. One it asks
    /// before any other first set, whatever brought it there: its own voter's
    /// first pin, a set its voter dropped, or one a voter named, unless it uses
    /// a set a move made or awaits the moves to one (docs/protocol.md, voter
    /// set, rule 3); and its voter stands on it. Once it knows two, it wants
    /// the hold no more, and lets go of one it holds, and every call of its
    /// program is told ([`super::HoldError::FirstSets`]).
    pub(super) fn look_in_use(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        if let Some(two) = &st.firsts.two {
            st.first_sets.get_or_insert_with(|| two.clone());
            return;
        }
        self.look_for_two(mesh, st);
        let Some(one) = st.firsts.one.clone().filter(|_| st.awaits.is_none()) else {
            return;
        };
        // It comes before every first set that is not in use: one that a
        // move made is no first set.
        if st.voters.as_ref() != Some(&one) && st.moves.is_empty() {
            st.voters = Some(one);
            st.chosen = false;
        }
    }

    pub(super) fn look_for_two(&self, mesh: &Arc<Mesh>, st: &mut RtState) {
        let near = self.in_scope(mesh);
        let learned = mesh.pins(|p| p.hold_pins(&self.name, near));
        let voters: usize = st.firsts.named.values().map(BTreeSet::len).sum();
        let certified = self.certified.lock().expect("certified lock").clone();
        let now = (
            mesh.changes(),
            learned.len(),
            voters,
            st.moves.len(),
            certified.clone(),
        );
        if st.firsts.looked.as_ref() == Some(&now) {
            return;
        }
        st.firsts.looked = Some(now);
        // The first sets it knows grew: its pin's, its own, and those its
        // catch-up or an advertisement named a move from.
        let pin = self.desk.pinned_moves();
        let pin_grew = pin
            .iter()
            .flat_map(|(_, m)| m.first().map(|m| m.from.clone()));
        let mut grown: Vec<Vec<WorkerId>> = pin_grew.collect();
        grown.extend(st.moves.first().map(|m| m.from.clone()));
        let own = pin.filter(|(_, moves)| moves.is_empty());
        let own = own.map(|(set, _)| (set, self.me));
        let named = st.firsts.named.iter();
        let named = named.flat_map(|(set, ws)| ws.iter().map(|&w| (set.clone(), w)));
        let pinned: Vec<_> = learned.into_iter().chain(own).chain(named).collect();
        let named = mesh.pins(|p| p.named(&self.name).to_vec());
        grown.extend(named.into_iter().map(|(_, p)| p.from));
        let advertised = self.advertised(mesh);
        grown.extend(advertised.iter().map(|(_, (_, from))| from.clone()));
        let advertised = advertised.into_iter();
        let advertised = advertised.filter(|(_, (_, from))| from.is_empty());
        let first = st.moves.is_empty().then(|| st.voters.clone()).flatten();
        let held = certified.filter(|c| first.as_ref() == Some(c));
        let certified = advertised.map(|(_, (set, _))| set).chain(held);
        match &Pins::firsts_in_use(pinned, certified, grown)[..] {
            [a, b, ..] => {
                st.firsts.two = Some((a.clone(), b.clone()));
                st.firsts.one = None;
                st.first_sets = Some((a.clone(), b.clone()));
                self.changed.notify_waiters();
            }
            [one] => st.firsts.one = Some(one.clone()),
            [] => st.firsts.one = None,
        }
        self.desk.in_use(st.firsts.one.clone());
    }
}
