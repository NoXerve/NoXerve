//! The recovery of a replica that lost its state, as a state machine.

use noxerve_placement::WorkerId;

use super::{Answer, Outgoing, RegisterDurable, RegisterReplica, Reply, Request, RequestId, Tag};
use crate::sets::{self, Basis, Next, Placed, Search};
use crate::{Incarnation, Quorum};

impl<V> Placed for RegisterDurable<V> {
    type Ballot = Tag;

    fn set(&self) -> &[WorkerId] {
        &self.set
    }

    fn from(&self) -> &[WorkerId] {
        &self.from
    }

    fn is_awaiting(&self) -> bool {
        self.awaiting
    }

    fn sealed(&self) -> Option<(Tag, &[WorkerId])> {
        self.sealed.as_ref().map(|s| (s.ballot, s.to.as_slice()))
    }

    fn proves_quorum(&self) -> bool {
        // A value is stored once a query or a prepare of the set had its
        // quorum, and a seal once a freeze had. A promise and an epoch come
        // with a first request.
        self.tag != Tag::default() || self.sealed.is_some()
    }
}

/// The smaller quorum of a set of `n` replicas: both are majorities.
fn quorum(n: usize) -> usize {
    Quorum::majority(n).map_or(n, |q| q.read().min(q.write()))
}

/// The reading that a replica that lost its state takes before it answers
/// again. It asks for the key's **record**, all that a replica holds of the
/// key, and names no set of its own: which set the replica belongs to is
/// what the [`Search`] finds, from the records of enough other replicas
/// that every quorum that counted the replica before includes one of them.
///
/// - Where replicas were installed, it takes over the value with the
///   largest tag, the largest promise and the seal with the largest ballot
///   among them, and the value as **adopted**.
/// - The seal is taken as a copy ([`super::Seal::adopted`]). A growth that
///   was decided was sealed by one of the replicas read, so it is found
///   through the copy even if that replica goes down next; and a copy does
///   not count as a vote, so it decides nothing.
/// - In a set that a growth decided and that nobody read was installed in,
///   it takes over the value the growth sealed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovery<V> {
    id: RequestId,
    search: Search<RegisterDurable<V>>,
    /// The sets read so far: request `attempt` asked for the set at that
    /// place.
    asked: Vec<Vec<WorkerId>>,
    /// The recoveries and the epoch that the replicas read know of.
    known: RegisterDurable<V>,
}

impl<V: Clone> Recovery<V> {
    /// Starts the recovery of `replica` on worker `me`, which is
    /// [recovering](RegisterReplica::recovering_from) and knows a set. `op`
    /// must differ from the numbers of the worker's operations in this
    /// incarnation. `placed` is the first set that placement gives the key
    /// over everyone the worker knows ([`Search::places`]). Returns the
    /// requests to send, as [`resend`](Self::resend) does.
    pub fn start(
        me: WorkerId,
        replica: &RegisterReplica<V>,
        placed: &[WorkerId],
        op: u64,
    ) -> (Self, Outgoing<V>) {
        let d = replica.durable();
        let mut search = Search::new(me, d.set.clone(), d.from.clone());
        search.places(placed);
        for set in &replica.rivals {
            search.name(set, &[]);
        }
        Self::with(replica.incarnation, search, op)
    }

    /// The same for a replica that never had a set, of a worker that did
    /// not see the key's first use: a request names `set`, which placement
    /// over the workers seen since does not give. It ends once a quorum of
    /// `set` belongs to it.
    pub fn confirm(
        me: WorkerId,
        incarnation: Incarnation,
        set: Vec<WorkerId>,
        op: u64,
    ) -> (Self, Outgoing<V>) {
        Self::with(incarnation, Search::claimed(me, set), op)
    }

    fn with(
        incarnation: Incarnation,
        search: Search<RegisterDurable<V>>,
        op: u64,
    ) -> (Self, Outgoing<V>) {
        let mut this = Self {
            id: RequestId {
                incarnation,
                op,
                attempt: 0,
            },
            search,
            asked: Vec::new(),
            known: RegisterDurable::default(),
        };
        this.asked.push(this.next());
        let out = this.resend();
        (this, out)
    }

    /// Takes in that others said the key is on `set`, which grew from `from`
    /// (empty for a first set), and that placement gives `placed` with the
    /// members of the first sets named. Returns the requests to send, if it
    /// goes on to read another set.
    pub fn name(
        &mut self,
        set: &[WorkerId],
        from: &[WorkerId],
        placed: &[WorkerId],
    ) -> Outgoing<V> {
        self.search.name(set, from);
        self.search.places(placed);
        self.follow()
    }

    /// Counts no set with fewer than `q + 1` members by its other members
    /// alone ([`Search::without_small_sets`]), for a check that plants it.
    #[doc(hidden)]
    pub fn without_small_sets(&mut self) {
        self.search.without_small_sets();
    }

    /// Whether everyone it asks has answered, and it still cannot tell which
    /// set the replica belongs to: only a new recovery, after one of them
    /// has taken a set, can.
    pub fn is_stuck(&self) -> bool {
        matches!(self.search.next(quorum), Next::Read { of, .. } if of.is_empty())
    }

    /// The set it reads now, which its requests are sent for.
    pub fn set(&self) -> &[WorkerId] {
        self.asked.last().map_or(&[], Vec::as_slice)
    }

    fn next(&self) -> Vec<WorkerId> {
        match self.search.next(quorum) {
            Next::Read { set, .. } => set,
            Next::Found(found) => found.set,
        }
    }

    /// The requests for the replicas of the set it reads that have not
    /// answered.
    pub fn resend(&self) -> Outgoing<V> {
        match self.search.next(quorum) {
            Next::Read { of, .. } => of
                .into_iter()
                .map(|w| (w, Request::Recover { id: self.id }))
                .collect(),
            Next::Found(_) => Vec::new(),
        }
    }

    /// Takes a reply from replica `from`. Returns the requests to send
    /// next, if it goes on to read another set.
    pub fn handle(&mut self, from: WorkerId, reply: Reply<V>) -> Outgoing<V> {
        let Answer::Record { resolved, state } = reply.answer else {
            return Vec::new();
        };
        let mine = (reply.id.incarnation, reply.id.op) == (self.id.incarnation, self.id.op);
        let Some(asked) = self.asked.get(reply.id.attempt as usize).filter(|_| mine) else {
            return Vec::new();
        };
        if resolved {
            self.known.epoch = self.known.epoch.max(state.epoch);
            for (w, i) in reply.recovered {
                self.known.record(w, i);
            }
        }
        let copy = *state;
        self.search
            .take(from, asked, sets::Answer { resolved, copy });
        self.follow()
    }

    /// Goes on to the set to read next, if that is another one.
    fn follow(&mut self) -> Outgoing<V> {
        let next = self.next();
        if next == self.set() {
            return Vec::new();
        }
        self.asked.push(next);
        self.id.attempt += 1;
        self.resend()
    }

    /// What the replica recovers, once enough replicas answered
    /// ([`RegisterReplica::recover`]). Without a set if the key has none
    /// that the replica belonged to: it is then one that was never pinned.
    pub fn done(&self) -> Option<RegisterDurable<V>> {
        let Next::Found(found) = self.search.next(quorum) else {
            return None;
        };
        let mut d = self.known.clone();
        match found.basis {
            Basis::Installed => found.copies.iter().for_each(|(_, c)| d.join(c)),
            Basis::Sealed => {
                if let Some(seal) = found.copies.iter().find_map(|(_, c)| c.sealed.as_ref()) {
                    d.tag = seal.tag;
                    d.value.clone_from(&seal.value);
                    d.lineage.clone_from(&seal.lineage);
                }
            }
            Basis::Awaiting => d.awaiting = true,
            Basis::Outside => {}
        }
        d.set = found.set;
        d.from = found.from;
        Some(d)
    }
}
