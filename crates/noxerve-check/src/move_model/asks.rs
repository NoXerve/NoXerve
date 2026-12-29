//! Workers that await the moves to a set ask for them, as the runtime's do
//! (`noxerve-runtime`, module `hold::awaits`): each voter of the set and of
//! the set before it once, and one again only as the link to it closes, or,
//! if no way took the ask, once it is back. A voter keeps each ask, one of
//! each asker, and answers it once it is pinned and again as its pin
//! changes. It drops the ask as the link to the asker closes.

use super::*;

/// What a voter answers an ask for moves with: the set it is pinned to and
/// the number of moves that led to it, if it is pinned.
pub(super) type Told = Option<(Vec<WorkerId>, usize)>;

/// The asks of a worker that awaits moves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Asks {
    /// The set they are for.
    set: Vec<WorkerId>,
    /// The voters asked whose link to the asker has not closed since.
    sent: BTreeSet<WorkerId>,
    /// Those that no way took the ask to: asked again once back.
    unreached: BTreeSet<WorkerId>,
}

fn ask() -> MoveRequest {
    MoveRequest::Install { chain: Vec::new() }
}

impl MoveModel {
    /// Each worker that awaits moves, with the set and the one before it.
    fn awaiting(&self, w: &World) -> Vec<(WorkerId, Vec<WorkerId>, Vec<WorkerId>)> {
        let mut out = Vec::new();
        for (voter, &id) in w.voters.iter().zip(&self.voters) {
            if let Voter::Awaiting { set, from, .. } = voter {
                out.push((id, set.clone(), from.clone()));
            }
        }
        for (node, &id) in w.candidates.iter().zip(&self.candidates) {
            if let Some((set, from)) = &node.awaits {
                out.push((id, set.clone(), from.clone()));
            }
        }
        out
    }

    /// Between rounds: each worker that awaits moves asks those it has not
    /// asked yet. Nobody is asked again here.
    pub(super) fn ask_for_moves(&self, w: &mut World) {
        let awaiting = self.awaiting(w);
        w.asks.retain(|a, _| awaiting.iter().any(|(b, ..)| b == a));
        for (asker, set, from) in awaiting {
            let asks = w.asks.entry(asker).or_default();
            if asks.set != set {
                *asks = Asks {
                    set: set.clone(),
                    ..Asks::default()
                };
            }
            let of: BTreeSet<WorkerId> = set.iter().chain(&from).copied().collect();
            let new: Vec<WorkerId> = (of.into_iter())
                .filter(|&to| to != asker && !asks.sent.contains(&to))
                .filter(|to| !asks.unreached.contains(to))
                .collect();
            for to in new {
                self.ask_one(w, asker, to);
            }
        }
    }

    /// `asker` asks `to`, or, if no way takes the ask, waits until `to` is
    /// back.
    fn ask_one(&self, w: &mut World, asker: WorkerId, to: WorkerId) {
        let down = (self.voter_index(to)).is_some_and(|v| matches!(w.voters[v], Voter::Down(..)));
        let no_way = down || Self::is_cut(w, asker, to);
        let Some(asks) = w.asks.get_mut(&asker) else {
            return;
        };
        if no_way {
            asks.unreached.insert(to);
            return;
        }
        asks.sent.insert(to);
        w.net.insert(Envelope {
            from: asker,
            to,
            msg: Msg::Move(ask()),
        });
    }

    /// The link between `a` and `b` closed: each drops the ask of the other
    /// it kept, and asks again if it asked the other.
    pub(super) fn asks_closed(&self, w: &mut World, a: WorkerId, b: WorkerId) {
        for (x, y) in [(a, b), (b, a)] {
            w.kept_asks.remove(&(x, y));
            if w.asks.get_mut(&x).is_some_and(|asks| asks.sent.remove(&y)) {
                self.ask_one(w, x, y);
            }
        }
    }

    /// There may be a way between `a` and `b` again: an ask that no way
    /// took is asked again.
    pub(super) fn asks_back(&self, w: &mut World, a: WorkerId, b: WorkerId) {
        for (x, y) in [(a, b), (b, a)] {
            if w.asks
                .get_mut(&x)
                .is_some_and(|asks| asks.unreached.remove(&y))
            {
                self.ask_one(w, x, y);
            }
        }
    }

    /// Voter `v` went down or came back: its links closed, or there may be
    /// a way to it again.
    pub(super) fn asks_of_voter(&self, w: &mut World, v: usize, down: bool) {
        let id = self.voters[v];
        let others: BTreeSet<WorkerId> = (w.asks.keys().chain(w.kept_asks.keys().map(|(_, a)| a)))
            .copied()
            .filter(|&x| x != id)
            .collect();
        if down {
            w.kept_asks.retain(|&(voter, _), _| voter != id);
            w.asks.remove(&id);
        }
        for x in others {
            match down {
                true => self.asks_closed(w, x, id),
                false => self.asks_back(w, x, id),
            }
        }
    }

    /// Candidate `id` starts again: the voters drop its asks, and it asks
    /// anew.
    pub(super) fn asks_of_candidate_gone(w: &mut World, id: WorkerId) {
        w.kept_asks.retain(|&(_, asker), _| asker != id);
        w.asks.remove(&id);
    }

    /// What voter `v` answers an ask with now.
    fn told_now(&self, w: &World, v: usize) -> Told {
        match &w.voters[v] {
            Voter::Up(voter, set) if !set.is_empty() => {
                Some((set.clone(), voter.moving().moves.len()))
            }
            _ => None,
        }
    }

    /// Voter `v` takes `request` from `from`: if it is an ask for moves, it
    /// keeps it, and answers only if it is pinned. Whether it is done.
    pub(super) fn keeps_ask(
        &self,
        w: &mut World,
        v: usize,
        from: WorkerId,
        request: &MoveRequest,
    ) -> bool {
        if !matches!(request, MoveRequest::Install { chain } if chain.is_empty()) {
            return false;
        }
        if matches!(w.voters[v], Voter::Down(..)) {
            return true;
        }
        let told = self.told_now(w, v);
        let pinned = told.is_some();
        w.kept_asks.insert((self.voters[v], from), told);
        !pinned
    }

    /// Voter `v` answers again the asks it keeps whose answer changed.
    pub(super) fn answer_asks(&self, w: &mut World, v: usize) {
        let (id, now) = (self.voters[v], self.told_now(w, v));
        let asked: Vec<WorkerId> = (w.kept_asks.iter())
            .filter(|&(&(voter, _), told)| voter == id && *told != now)
            .map(|(&(_, asker), _)| asker)
            .collect();
        for asker in asked {
            self.move_request(w, asker, id, &ask());
        }
    }

    /// No voter keeps an ask of a worker it has no link to: one cut off
    /// from it, or a voter that is down.
    pub(super) fn asks_kept_over_links(&self, w: &World) -> bool {
        w.kept_asks.keys().all(|&(voter, asker)| {
            let down =
                (self.voter_index(voter)).is_some_and(|v| matches!(w.voters[v], Voter::Down(..)));
            !down && !Self::is_cut(w, voter, asker)
        })
    }
}
