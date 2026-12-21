//! A hold voter at its desk: it decides, stores, and only then answers.
//!
//! The decisions are taken one at a time, in the order they reach the desk,
//! so that two requests are never decided from the same state when the
//! first one changes it. A decision that changes the voter's durable state
//! is written to stable storage on a blocking thread, outside every lock;
//! the voter takes the new state, and the answer leaves, only once the
//! write completed. A write that fails leaves the voter as it was, and it
//! answers `recovering`. The write may have reached the storage all the
//! same; a later start of the voter then has the new state. That is the state
//! of a voter that got the request late, stored it, and stopped before its
//! answer arrived: nobody counts on the vote, and the voter only refuses more
//! than it would have.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::hold::{
    HoldReply, HoldRequest, HoldVoter, Holder, MoveCertificate, MoveDurable, MoveReply, MoveVote,
    OpenTenure, Recovered, RecoveryAnswer, RoundId, Tenure, Verdict, Vote, VoterDurable,
    recovering,
};
use noxerve_replication::sets::precedes;
use serde::{Deserialize, Serialize};

use crate::driver::Driver;
use crate::hold::Token;
use crate::machines::pins::Pins;
use crate::storage::StoragePath;
use crate::wire;

/// Where a voter's durable state goes.
pub(crate) trait VoterStore: Send + Sync + 'static {
    /// Writes `bytes` so that a crash leaves either the old or the new
    /// contents. Called on a blocking thread.
    fn write(&self, bytes: &[u8]) -> std::io::Result<()>;
}

/// A voter's state in a file of the worker's data directory. Before the
/// first state it writes, it writes the marker that says it voted
/// ([`crate::hold::voted_marker`]): a later start that finds the marker
/// but not the state knows the voter lost it.
pub(crate) struct FileStore {
    file: StoragePath,
    marked: std::sync::atomic::AtomicBool,
}

impl FileStore {
    pub(crate) fn new(file: StoragePath, marked: bool) -> Self {
        Self {
            file,
            marked: std::sync::atomic::AtomicBool::new(marked),
        }
    }
}

impl VoterStore for FileStore {
    fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        if !self.marked.load(Ordering::Acquire) {
            crate::hold::voted_marker(&self.file).write(&[])?;
            self.marked.store(true, Ordering::Release);
        }
        self.file.write(bytes)
    }
}

/// A set named for the hold, and the one it grew from: empty for a first
/// set.
pub(crate) type NamedSet = (Vec<WorkerId>, Vec<WorkerId>);

/// The voter's durable state as stored, with the voter set it is pinned to
/// and what it keeps of moves of that set.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Stored {
    pub(crate) worker: WorkerId,
    pub(crate) voters: Option<Vec<WorkerId>>,
    pub(crate) highest: (u64, u64),
    pub(crate) holder: Option<WorkerId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) holder_incarnation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) released: Option<bool>,
    pub(crate) version: u64,
    /// The open tenures, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) open: Vec<StoredTenure>,
    /// The set that a move made and others named for the hold, with the set
    /// it grew from, while the voter awaits its moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) awaits: Option<NamedSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) moving: Option<wire::HoldMoveState>,
    /// The voter lost its state and has not recovered yet: it answers
    /// `recovering` until it has.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lost: bool,
    /// The recoveries it recorded: each voter that recovered, with the
    /// incarnation it recovered in. Its replies name them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) recovered: Vec<(WorkerId, Incarnation)>,
    /// While it recovers: the voter sets that workers named for the hold,
    /// each with the set it grew from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) named: Vec<NamedSet>,
    /// While it is pinned to a first set: the first sets it refused, and
    /// those it dropped. It never pins one of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) refused: Vec<Vec<WorkerId>>,
}

/// An open tenure as stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct StoredTenure {
    pub(crate) token: (u64, u64),
    pub(crate) holder: WorkerId,
    pub(crate) holder_incarnation: u64,
    pub(crate) proven: bool,
    pub(crate) signs: bool,
}

impl From<OpenTenure> for StoredTenure {
    fn from(o: OpenTenure) -> Self {
        let Tenure { token, holder } = o.tenure;
        Self {
            token: (token.epoch, token.sequence),
            holder: holder.worker,
            holder_incarnation: holder.incarnation,
            proven: o.proven,
            signs: o.signs,
        }
    }
}

impl From<StoredTenure> for OpenTenure {
    fn from(s: StoredTenure) -> Self {
        Self {
            tenure: Tenure {
                token: Token {
                    epoch: s.token.0,
                    sequence: s.token.1,
                },
                holder: Holder {
                    worker: s.holder,
                    incarnation: s.holder_incarnation,
                },
            },
            proven: s.proven,
            signs: s.signs,
        }
    }
}

impl Stored {
    pub(crate) fn new(
        worker: WorkerId,
        d: VoterDurable,
        voters: Option<Vec<WorkerId>>,
        moving: &MoveDurable,
    ) -> Self {
        Self {
            worker,
            voters,
            highest: (d.highest.epoch, d.highest.sequence),
            holder: d.holder.map(|h| h.worker),
            holder_incarnation: d.holder.map(|h| h.incarnation),
            released: Some(d.released),
            version: d.version,
            open: d.open.iter().map(|&o| o.into()).collect(),
            awaits: None,
            moving: (*moving != MoveDurable::default())
                .then(|| crate::hold::move_state_to_wire(moving)),
            lost: false,
            recovered: Vec::new(),
            named: Vec::new(),
            refused: Vec::new(),
        }
    }

    fn refused(mut self, refused: &[Vec<WorkerId>]) -> Self {
        self.refused = refused.to_vec();
        self
    }

    fn lost(mut self, lost: bool, named: &BTreeSet<NamedSet>) -> Self {
        self.lost = lost;
        if lost {
            self.named = named.iter().cloned().collect();
        }
        self
    }

    fn awaits(mut self, awaits: Option<NamedSet>) -> Self {
        self.awaits = awaits;
        self
    }

    fn recovered(mut self, recorded: &BTreeMap<WorkerId, Incarnation>) -> Self {
        self.recovered = recorded.iter().map(|(&w, &i)| (w, i)).collect();
        self
    }

    /// What a start reads back.
    pub(crate) fn loaded(&self) -> Option<Loaded> {
        Some(Loaded {
            durable: self.durable(),
            pinned: self.voters.clone(),
            awaits: self.awaits.clone(),
            moving: self.moving()?,
            lost: self.lost,
            recorded: self.recovered.iter().copied().collect(),
            named: self.named.iter().cloned().collect(),
            refused: self.refused.clone(),
        })
    }

    /// What the voter keeps of moves; `None` if a stored seal is
    /// malformed.
    pub(crate) fn moving(&self) -> Option<MoveDurable> {
        match &self.moving {
            None => Some(MoveDurable::default()),
            Some(m) => crate::hold::move_state_from_wire(m.clone()),
        }
    }

    /// The voter's state. A record without `released` names no holder the
    /// voter keeps the hold for: its holder counts as released, and the
    /// next grant takes the epoch after `highest`.
    pub(crate) fn durable(&self) -> VoterDurable {
        VoterDurable {
            highest: Token {
                epoch: self.highest.0,
                sequence: self.highest.1,
            },
            holder: self.holder.map(|worker| Holder {
                worker,
                incarnation: self.holder_incarnation.unwrap_or(0),
            }),
            released: self.released.unwrap_or(true),
            version: self.version,
            open: self.open.iter().map(|&o| o.into()).collect(),
        }
    }
}

/// A voter's state as a start reads it back.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub(crate) durable: VoterDurable,
    /// The set it is pinned to.
    pub(crate) pinned: Option<Vec<WorkerId>>,
    /// The set it awaits the moves to.
    pub(crate) awaits: Option<NamedSet>,
    /// What it keeps of moves.
    pub(crate) moving: MoveDurable,
    /// It lost its state and has not recovered yet.
    pub(crate) lost: bool,
    /// The recoveries it recorded.
    pub(crate) recorded: BTreeMap<WorkerId, Incarnation>,
    /// While it recovers: the sets named for the hold.
    pub(crate) named: BTreeSet<NamedSet>,
    /// The first sets it refused or dropped.
    pub(crate) refused: Vec<Vec<WorkerId>>,
}

/// What the voter decided before it stores.
enum Decided {
    /// A vote, with the set it pins and the one it is pinned to then.
    Vote(Vote, Option<Vec<WorkerId>>, Option<Vec<WorkerId>>),
    /// The decision, with nothing to store.
    Now(Decision),
    /// A refusal for a set pinned to `.0`, once the bytes that keep the
    /// refused set are stored.
    Refuse(Vec<WorkerId>, Vec<u8>),
}

/// What the desk decided.
#[derive(Debug)]
pub(crate) enum Decision {
    /// The answer, stored first if it changed anything; with the voter
    /// set the voter pinned with this decision, if it did.
    Reply {
        reply: HoldReply,
        pinned: Option<Vec<WorkerId>>,
    },
    /// The request named a voter set other than the pinned one, which is the
    /// hold's first.
    Voters(Vec<WorkerId>),
    /// The request named another voter set than the pinned one, which a move
    /// made: the moves, from the first set of the hold to the pinned one.
    Moved(Vec<MoveCertificate>),
    /// The voter is not pinned, and the request named a set other than the
    /// one placement over its base gives.
    Disagree,
    /// The state could not be stored: nothing changed, and the answer is
    /// `recovering`, which promises nothing.
    Failed(std::io::Error),
    /// A copy of a request that still waits for its answer.
    Copy,
}

impl DeskState {
    /// Whether the voter refuses to pin `set`: it refused or dropped it,
    /// and no holder showed this worker a certificate of it since. A set
    /// with a certificate had a majority, so no voter counted it as
    /// refused.
    fn refuses(&self, set: &[WorkerId]) -> bool {
        self.refused.iter().any(|r| r == set) && self.shown.as_deref() != Some(set)
    }
}

struct DeskState {
    voter: HoldVoter,
    pinned: Option<Vec<WorkerId>>,
    /// While it is not pinned: the set that a move made, which others named
    /// for the hold, with the set it grew from. Its name alone says nothing
    /// of the epochs granted before the move, so the voter votes on nothing
    /// until an install brings the moves.
    awaits: Option<NamedSet>,
    /// The voter started with the state it stored.
    loaded: bool,
    /// The voter lost its state: its worker was a member before, and the
    /// voter's state is gone. Its votes before the loss may yet count in a
    /// round that has not ended, and it remembers none of them, so it
    /// votes on nothing until it has recovered.
    lost: bool,
    /// The recoveries it recorded, by voter: the newest incarnation each
    /// recovered in.
    recorded: BTreeMap<WorkerId, Incarnation>,
    /// While it recovers: the sets named for the hold.
    named: BTreeSet<NamedSet>,
    /// While it is pinned to a first set: the first sets it refused, and
    /// those it dropped. It never pins one of them (docs/protocol.md,
    /// voter set, rule 7).
    refused: Vec<Vec<WorkerId>>,
    /// The set a holder showed this worker a certificate of, in this
    /// start: the voter pins it also if it refused it.
    shown: Option<Vec<WorkerId>>,
    /// The one first set its worker knows in use, in this start.
    in_use: Option<Vec<WorkerId>>,
}

impl DeskState {
    /// Whether `worker` is in a set that this voter may vote on as it is.
    fn members(&self, worker: WorkerId) -> bool {
        let sealed = self.voter.moving().sealed.as_ref();
        let sets = [
            self.pinned.as_ref(),
            self.awaits.as_ref().map(|(set, _)| set),
            sealed.map(|(_, to)| to),
        ];
        sets.into_iter().flatten().any(|s| s.contains(&worker))
    }
}

/// One worker's voter of one hold.
pub(crate) struct Desk {
    me: WorkerId,
    /// `None` without durable storage: the voter answers `recovering`.
    store: Option<Arc<dyn VoterStore>>,
    state: Mutex<DeskState>,
    /// Held across a whole decision, write included.
    turn: tokio::sync::Mutex<()>,
    /// The requests that wait for their answer, by candidate and round.
    waiting: Mutex<BTreeSet<(WorkerId, RoundId)>>,
}

/// A request that waits for its answer, until dropped.
struct Waiting<'a> {
    desk: &'a Desk,
    request: (WorkerId, RoundId),
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut waiting = self.desk.waiting.lock().expect("waiting lock");
        waiting.remove(&self.request);
    }
}

impl Desk {
    /// A voter on worker `me` with the state it stored, if any, storing to
    /// `store`; without a store, the voter answers every request with
    /// `recovering`.
    pub(crate) fn new(
        me: WorkerId,
        store: Option<Arc<dyn VoterStore>>,
        stored: Option<Loaded>,
    ) -> Self {
        let loaded = stored.is_some();
        let Loaded {
            durable,
            pinned,
            awaits,
            moving,
            lost,
            recorded,
            named,
            refused,
        } = stored.unwrap_or_default();
        Self {
            me,
            store,
            state: Mutex::new(DeskState {
                voter: HoldVoter::from_durable(durable).with_moving(moving),
                awaits: awaits.filter(|_| pinned.is_none()),
                pinned,
                loaded: loaded && !lost,
                lost,
                recorded,
                named,
                refused,
                shown: None,
                in_use: None,
            }),
            turn: tokio::sync::Mutex::new(()),
            waiting: Mutex::new(BTreeSet::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DeskState> {
        self.state.lock().expect("voter lock")
    }

    /// The durable state the voter holds now.
    pub(crate) fn durable(&self) -> VoterDurable {
        self.lock().voter.durable()
    }

    /// Marks the voter as one that lost its state, unless it started with
    /// the state it stored: its worker was a member before this start, and
    /// its data directory holds no state of an earlier start. Stored with
    /// the next write, which [`Desk::keep_lost`] makes before the worker's
    /// catch-up ends.
    pub(crate) fn lose(&self) {
        let mut st = self.lock();
        if !st.loaded {
            st.lost = true;
        }
    }

    /// Whether the voter lost its state and has not recovered yet.
    pub(crate) fn is_lost(&self) -> bool {
        self.lock().lost
    }

    /// The recoveries the voter recorded, which its replies name.
    pub(crate) fn recorded(&self) -> Vec<(WorkerId, Incarnation)> {
        self.lock().recorded.iter().map(|(&w, &i)| (w, i)).collect()
    }

    /// The bytes of the voter's state: `durable`, `pinned` and `moving`,
    /// with what `st` says of its loss and the recoveries it recorded.
    /// One that is pinned awaits no moves.
    fn bytes(
        &self,
        st: &DeskState,
        durable: VoterDurable,
        pinned: Option<Vec<WorkerId>>,
        moving: &MoveDurable,
    ) -> Vec<u8> {
        self.bytes_recorded(st, &st.recorded, durable, pinned, moving)
    }

    fn bytes_recorded(
        &self,
        st: &DeskState,
        recorded: &BTreeMap<WorkerId, Incarnation>,
        durable: VoterDurable,
        pinned: Option<Vec<WorkerId>>,
        moving: &MoveDurable,
    ) -> Vec<u8> {
        let awaits = st.awaits.clone().filter(|_| pinned.is_none());
        let refused = match moving.moves.is_empty() {
            true => st.refused.as_slice(),
            false => &[],
        };
        wire::to_cbor(
            &Stored::new(self.me, durable, pinned, moving)
                .refused(refused)
                .awaits(awaits)
                .lost(st.lost, &st.named)
                .recovered(recorded),
        )
    }

    /// Answers a recovery read of voter `from`, which recovers in its
    /// incarnation `incarnation` and reads the set `asked`: records the
    /// recovery, stored, and only then answers with its state. One that
    /// recovers itself says so, and nothing else. `None` without storage.
    ///
    /// It records one of a worker that is in no set it may vote on, or that
    /// `asked` does not show it is on with it, not at all: no quorum there
    /// counts an answer of that worker. So it keeps at most one recovery for
    /// each member of its sets.
    pub(crate) async fn answer_recovery(
        &self,
        driver: &Driver,
        from: WorkerId,
        incarnation: Incarnation,
        asked: &[WorkerId],
    ) -> Result<Option<RecoveryAnswer>, std::io::Error> {
        let Some(store) = &self.store else {
            return Ok(None);
        };
        let _turn = self.turn.lock().await;
        let bytes = {
            let st = self.lock();
            if st.lost {
                return Ok(Some(RecoveryAnswer {
                    resolved: false,
                    durable: VoterDurable::default(),
                    moving: MoveDurable::default(),
                    set: Vec::new(),
                    awaits: Vec::new(),
                    recorded: Vec::new(),
                }));
            }
            let known = st.recorded.get(&from).copied().unwrap_or_default();
            let counts = asked.contains(&self.me) && asked.contains(&from) || st.members(from);
            (counts && incarnation > known).then(|| {
                let mut next = st.recorded.clone();
                next.insert(from, incarnation);
                let bytes = self.bytes_recorded(
                    &st,
                    &next,
                    st.voter.durable(),
                    st.pinned.clone(),
                    st.voter.moving(),
                );
                (bytes, next)
            })
        };
        if let Some((bytes, next)) = bytes {
            let store = store.clone();
            driver.block(move || store.write(&bytes)).await.flatten()?;
            self.lock().recorded = next;
        }
        let st = self.lock();
        let (awaited, from) = st.awaits.clone().unwrap_or_default();
        Ok(Some(RecoveryAnswer {
            resolved: true,
            durable: st.voter.durable(),
            moving: st.voter.moving().clone(),
            set: st.pinned.clone().unwrap_or(awaited),
            awaits: from,
            recorded: st.recorded.iter().map(|(&w, &i)| (w, i)).collect(),
        }))
    }

    /// Takes the state the voter recovered, in this worker's incarnation
    /// `incarnation`: stored with the recoveries the voters it read
    /// recorded and its own, and only then does it vote again. Returns
    /// whether that is stored.
    pub(crate) async fn recovered(
        &self,
        driver: &Driver,
        recovered: Recovered,
        incarnation: Incarnation,
    ) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        let _turn = self.turn.lock().await;
        let mut recorded = self.lock().recorded.clone();
        for (w, inc) in recovered
            .recorded
            .iter()
            .copied()
            .chain([(self.me, incarnation)])
        {
            let known = recorded.entry(w).or_default();
            *known = (*known).max(inc);
        }
        // Recoveries of workers outside its sets say nothing to them.
        let sealed = recovered.moving.sealed.iter().flat_map(|(_, to)| to);
        let members: BTreeSet<WorkerId> = recovered.set.iter().chain(sealed).copied().collect();
        recorded.retain(|w, _| members.contains(w));
        let bytes = wire::to_cbor(
            &Stored::new(
                self.me,
                recovered.durable.clone(),
                Some(recovered.set.clone()).filter(|set| !set.is_empty()),
                &recovered.moving,
            )
            .recovered(&recorded),
        );
        let store = store.clone();
        if driver
            .block(move || store.write(&bytes))
            .await
            .flatten()
            .is_err()
        {
            return false;
        }
        let mut st = self.lock();
        st.voter.stored(recovered.durable);
        st.voter.stored_moving(recovered.moving);
        st.pinned = Some(recovered.set).filter(|set| !set.is_empty());
        st.awaits = None;
        st.recorded = recorded;
        st.lost = false;
        st.named.clear();
        true
    }

    /// Stores that the voter lost its state, if it did, so that a later
    /// start, whose data directory no longer says the worker lost it,
    /// keeps answering `recovering`, and the sets `named` for the hold,
    /// which its recovery reads. Returns whether that is stored.
    pub(crate) async fn keep_lost(&self, driver: &Driver, named: BTreeSet<NamedSet>) -> bool {
        let Some(store) = &self.store else {
            return true;
        };
        let _turn = self.turn.lock().await;
        let bytes = {
            let mut st = self.lock();
            if !st.lost {
                return true;
            }
            st.named.extend(named);
            self.bytes(
                &st,
                st.voter.durable(),
                st.pinned.clone(),
                &st.voter.moving().clone(),
            )
        };
        let store = store.clone();
        driver
            .block(move || store.write(&bytes))
            .await
            .flatten()
            .is_ok()
    }

    /// The sets named for the hold, while its voter recovers.
    pub(crate) fn named(&self) -> BTreeSet<NamedSet> {
        self.lock().named.clone()
    }

    /// The voter set the voter is pinned to.
    pub(crate) fn pinned(&self) -> Option<Vec<WorkerId>> {
        self.lock().pinned.clone()
    }

    /// Whether the voter refuses to pin `set` for good: it refused or
    /// dropped it, and no holder showed a certificate of it since.
    pub(crate) fn refuses(&self, set: &[WorkerId]) -> bool {
        self.lock().refuses(set)
    }

    /// The set the voter is pinned to, with the moves that led to it.
    pub(crate) fn pinned_moves(&self) -> Option<(Vec<WorkerId>, Vec<MoveCertificate>)> {
        let st = self.lock();
        Some((st.pinned.clone()?, st.voter.moving().moves.clone()))
    }

    /// The set the voter is pinned to, with the set it grew from.
    pub(crate) fn named_pin(&self) -> Option<NamedSet> {
        let st = self.lock();
        let set = st.pinned.clone()?;
        let last = st.voter.moving().moves.last().filter(|m| m.to == set);
        Some((set, last.map(|m| m.from.clone()).unwrap_or_default()))
    }

    /// Takes in that a holder showed this worker a certificate of `set`.
    pub(crate) fn shown(&self, set: &[WorkerId]) {
        self.lock().shown = Some(set.to_vec());
    }

    /// Takes in the one first set its worker knows in use, if any (rule 3).
    pub(crate) fn in_use(&self, set: Option<Vec<WorkerId>>) {
        self.lock().in_use = set;
    }

    /// Drops the voter's pin to the first set `set`, which more than half
    /// of its voters refused, each pinned to another first set: no majority
    /// of it ever granted an epoch, nor ever will, so its grants there
    /// count for nothing. It keeps the highest epoch, holds no tenure, and
    /// never pins `set` again (rule 7). Whether it dropped it, stored.
    pub(crate) async fn drop_pin(
        &self,
        driver: &Driver,
        set: &[WorkerId],
    ) -> std::io::Result<bool> {
        let Some(store) = &self.store else {
            return Ok(false);
        };
        let _turn = self.turn.lock().await;
        let (bytes, voter) = {
            let mut st = self.lock();
            let first = st.voter.moving().moves.is_empty();
            if st.pinned.as_deref() != Some(set) || !first {
                return Ok(false);
            }
            let d = st.voter.durable();
            let voter = HoldVoter::from_durable(VoterDurable {
                highest: d.highest,
                holder: None,
                released: true,
                version: d.version,
                open: Vec::new(),
            })
            .with_moving(st.voter.moving().clone());
            let durable = voter.durable();
            if !st.refused.iter().any(|r| r == set) {
                st.refused.push(set.to_vec());
            }
            (self.bytes(&st, durable, None, voter.moving()), voter)
        };
        let store = store.clone();
        driver.block(move || store.write(&bytes)).await.flatten()?;
        let mut st = self.lock();
        st.voter = voter;
        st.pinned = None;
        Ok(true)
    }

    /// The workers whose lifetimes the voter's state names: its newest
    /// vote's and those that may hold besides.
    pub(crate) fn holders(&self) -> BTreeSet<WorkerId> {
        let d = self.durable();
        let open = d.open.iter().map(|o| o.tenure.holder);
        d.holder.into_iter().chain(open).map(|h| h.worker).collect()
    }

    /// The set whose moves the voter awaits, with the set it grew from.
    pub(crate) fn awaits(&self) -> Option<NamedSet> {
        self.lock().awaits.clone()
    }

    /// The moves that brought the hold to the set the voter is pinned to.
    pub(crate) fn moves(&self) -> Vec<MoveCertificate> {
        self.lock().voter.moving().moves.clone()
    }

    /// Takes in membership's verdict on `member`'s lifetime.
    pub(crate) fn verdict(&self, member: WorkerId, verdict: Verdict) {
        self.lock().voter.verdict(member, verdict);
    }

    /// Takes in that `member` runs incarnation `incarnation` now.
    pub(crate) fn lifetime(&self, member: WorkerId, incarnation: u64) {
        self.lock().voter.lifetime(member, incarnation);
    }

    /// Takes in `set`, which grew from `from`, as the hold's voter set: other
    /// workers named it as this one caught up, a set chosen before this
    /// worker joined, or that it lost. A voter that is not pinned yet is
    /// pinned to a first set (`from` empty), and awaits the moves to one
    /// that a move made: its name says nothing of the epochs granted before
    /// that. Returns whether that is stored.
    pub(crate) async fn learn(
        &self,
        driver: &Driver,
        set: Vec<WorkerId>,
        from: Vec<WorkerId>,
    ) -> bool {
        let Some(store) = &self.store else {
            return true;
        };
        let _turn = self.turn.lock().await;
        let (bytes, pinned, awaits) = {
            let mut st = self.lock();
            let newer = |(known, _): &NamedSet| !from.is_empty() && precedes(known, &set);
            if st.pinned.is_some() || st.awaits.as_ref().is_some_and(|a| !newer(a)) {
                return true;
            }
            let (pinned, awaits) = match from.is_empty() {
                true => (Some(set), None),
                false => (None, Some((set, from))),
            };
            let before = std::mem::replace(&mut st.awaits, awaits.clone());
            let moving = st.voter.moving().clone();
            let bytes = self.bytes(&st, st.voter.durable(), pinned.clone(), &moving);
            st.awaits = before;
            (bytes, pinned, awaits)
        };
        let store = store.clone();
        let stored = driver.block(move || store.write(&bytes)).await.flatten();
        if stored.is_ok() {
            let mut st = self.lock();
            (st.pinned, st.awaits) = (pinned, awaits);
        }
        stored.is_ok()
    }

    /// Decides on `request` from `from`, which names `voters`; stores the
    /// change, if any, before it returns the answer. A candidate sends a
    /// request again while it has no answer: a copy of one that still waits
    /// here is dropped, as its answer is on the way. `agreed` is the set
    /// placement over this worker's base gives, which a voter not pinned
    /// yet requires; `None` while this worker catches up, when a voter not
    /// pinned yet answers `recovering`. `proves` says whether the request
    /// carries a valid certificate, for a voter on the set it is given, that
    /// the moves it is given led to ([`HoldRequest::proves`]).
    pub(crate) async fn vote(
        &self,
        driver: &Driver,
        from: WorkerId,
        voters: &[WorkerId],
        request: &HoldRequest,
        agreed: Option<&[WorkerId]>,
        proves: impl FnOnce(&[WorkerId], &[MoveCertificate]) -> bool,
    ) -> Decision {
        let recovering = || Decision::Reply {
            reply: recovering(request),
            pinned: None,
        };
        let Some(store) = &self.store else {
            return recovering();
        };
        let request_id = (from, request.round());
        if !(self.waiting.lock().expect("waiting lock")).insert(request_id) {
            return Decision::Copy;
        }
        let _waiting = Waiting {
            desk: self,
            request: request_id,
        };
        let _turn = self.turn.lock().await;
        let decided = self.decide(from, voters, request, agreed, proves);
        let (vote, pin, pinned) = match decided {
            Decided::Vote(vote, pin, pinned) => (vote, pin, pinned),
            Decided::Now(decision) => return decision,
            // Pinned to another first set, the voter never pins the one
            // asked, and stores that before it says so (rule 7).
            Decided::Refuse(own, bytes) => {
                let store = store.clone();
                if let Err(e) = driver.block(move || store.write(&bytes)).await.flatten() {
                    self.lock().refused.retain(|r| r != voters);
                    return Decision::Failed(e);
                }
                return Decision::Voters(own);
            }
        };
        if let Some(durable) = vote.store {
            let bytes = {
                let st = self.lock();
                self.bytes(&st, durable.clone(), pinned, &st.voter.moving().clone())
            };
            let store = store.clone();
            let write = move || store.write(&bytes);
            if let Err(e) = driver.block(write).await.flatten() {
                return Decision::Failed(e);
            }
            let mut st = self.lock();
            st.voter.stored(durable);
            if pin.is_some() {
                st.pinned.clone_from(&pin);
            }
        }
        Decision::Reply {
            reply: vote.reply,
            pinned: pin,
        }
    }

    /// What the voter decides on `request` before it stores anything, as
    /// [`Desk::vote`] says.
    fn decide(
        &self,
        from: WorkerId,
        voters: &[WorkerId],
        request: &HoldRequest,
        agreed: Option<&[WorkerId]>,
        proves: impl FnOnce(&[WorkerId], &[MoveCertificate]) -> bool,
    ) -> Decided {
        let recovering = || Decision::Reply {
            reply: recovering(request),
            pinned: None,
        };
        let mut st = self.lock();
        if st.lost || st.awaits.is_some() {
            return Decided::Now(recovering());
        }
        // A voter not pinned yet has no set to vote for while its
        // worker catches up; a pinned one, by a grant it stored or a
        // move it installed, has.
        let Some(agreed) = agreed.or(st.pinned.as_ref().map(|_| voters)) else {
            return Decided::Now(recovering());
        };
        // Not pinned, the voter stands on the set its worker knows in use,
        // held the hold on, or was shown a certificate of, as on a pin
        // (rule 1); pinned to a first set not in use, on the set in use.
        let in_use = st.in_use.as_deref().or(st.shown.as_deref());
        let first = st.voter.moving().moves.is_empty();
        let own = match st.pinned.as_deref() {
            Some(p) if p == voters && first && Pins::pin_in_use(p, in_use) != p => {
                return Decided::Now(Decision::Voters(Pins::pin_in_use(p, in_use).to_vec()));
            }
            Some(p) => Some(p),
            None => Pins::first_granted(in_use, || agreed).used(),
        };
        match own {
            // A set that a move made is never named without its moves:
            // the candidate follows them, or has more of them and
            // installs the voter.
            Some(p) if p != voters => {
                let moves = st.voter.moving().moves.clone();
                if !moves.is_empty() {
                    return Decided::Now(Decision::Moved(moves));
                }
                let own = p.to_vec();
                if st.refused.iter().any(|r| r == voters) {
                    return Decided::Now(Decision::Voters(own));
                }
                st.refused.push(voters.to_vec());
                let moving = st.voter.moving().clone();
                let bytes = self.bytes(&st, st.voter.durable(), st.pinned.clone(), &moving);
                return Decided::Refuse(own, bytes);
            }
            // A set placement does not give, or one the voter refused
            // or dropped: the voter votes for none but the one it
            // gives, and names none, since a set it computes is no pin.
            None if agreed != voters || st.refuses(voters) => {
                return Decided::Now(Decision::Disagree);
            }
            _ => {}
        }
        let proven = proves(voters, &st.voter.moving().moves);
        let vote = st.voter.vote(from, request, proven);
        let pin = (vote.store.is_some() && st.pinned.is_none()).then(|| voters.to_vec());
        Decided::Vote(vote, pin.clone(), pin.or_else(|| st.pinned.clone()))
    }

    /// Decides on a step of a move of the voter set by `decide`, given the
    /// voter and the set it is pinned to (empty if none), as
    /// [`noxerve_replication::hold::decide`] says; stores the change, if
    /// any, before it returns the answer, with the set the voter is pinned
    /// to from now on if that changes. `None` without durable storage,
    /// when the voter takes no part in moves.
    pub(crate) async fn step_move(
        &self,
        driver: &Driver,
        decide: impl FnOnce(&HoldVoter, &[WorkerId]) -> MoveVote,
    ) -> Result<Option<(MoveReply, Option<Vec<WorkerId>>)>, std::io::Error> {
        let Some(store) = &self.store else {
            return Ok(None);
        };
        let _turn = self.turn.lock().await;
        let (vote, durable, pinned) = {
            let st = self.lock();
            // A voter that lost its state may have promised a ballot or
            // sealed a move it no longer knows of: it takes no part.
            if st.lost {
                return Ok(None);
            }
            let set = st.pinned.clone().unwrap_or_default();
            let vote = decide(&st.voter, &set);
            (vote, st.voter.durable(), st.pinned.clone())
        };
        if vote.store.is_some() || vote.moving.is_some() || vote.pin.is_some() {
            let durable = vote.store.clone().unwrap_or(durable);
            let moving = vote
                .moving
                .clone()
                .unwrap_or_else(|| self.lock().voter.moving().clone());
            let pinned = vote.pin.clone().or(pinned);
            let (bytes, recorded) = {
                let st = self.lock();
                let mut recorded = st.recorded.clone();
                // Recoveries of workers outside the set it installs say
                // nothing to it.
                if let Some(set) = &vote.pin {
                    recorded.retain(|w, _| set.contains(w));
                }
                let bytes = self.bytes_recorded(&st, &recorded, durable, pinned, &moving);
                (bytes, recorded)
            };
            let store = store.clone();
            driver.block(move || store.write(&bytes)).await.flatten()?;
            let mut st = self.lock();
            if let Some(d) = vote.store {
                st.voter.stored(d);
            }
            st.voter.stored_moving(moving);
            st.recorded = recorded;
            if vote.pin.is_some() {
                st.pinned.clone_from(&vote.pin);
                st.awaits = None;
            }
        }
        Ok(Some((vote.reply, vote.pin)))
    }
}

#[cfg(test)]
mod looks;

#[cfg(test)]
// The tests act as programs do: they start tasks and wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests;
