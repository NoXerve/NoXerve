//! A hold voter at its desk: it decides, stores, and only then answers.
//!
//! The decisions are taken one at a time, in the order they reach the desk,
//! so that two requests are never decided from the same state when the
//! first one changes it. A decision that changes the voter's durable state
//! is written to stable storage on a blocking thread, outside every lock;
//! the voter takes the new state, and the answer leaves, only once the
//! write completed. A write that fails leaves the voter as it was, and no
//! answer leaves.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;
use noxerve_replication::Incarnation;
use noxerve_replication::hold::{
    HoldReply, HoldRequest, HoldVoter, Holder, MoveCertificate, MoveDurable, MoveReply, MoveVote,
    Recovered, RecoveryAnswer, Verdict, VoterDurable, recovering,
};
use serde::{Deserialize, Serialize};

use crate::driver::Driver;
use crate::hold::Token;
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
    pub(crate) named: Vec<(Vec<WorkerId>, Vec<WorkerId>)>,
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
            moving: (*moving != MoveDurable::default())
                .then(|| crate::hold::move_state_to_wire(moving)),
            lost: false,
            recovered: Vec::new(),
            named: Vec::new(),
        }
    }

    fn lost(mut self, lost: bool, named: &BTreeSet<NamedSet>) -> Self {
        self.lost = lost;
        if lost {
            self.named = named.iter().cloned().collect();
        }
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
            moving: self.moving()?,
            lost: self.lost,
            recorded: self.recovered.iter().copied().collect(),
            named: self.named.iter().cloned().collect(),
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
        }
    }
}

/// A voter's state as a start reads it back.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub(crate) durable: VoterDurable,
    /// The set it is pinned to.
    pub(crate) pinned: Option<Vec<WorkerId>>,
    /// What it keeps of moves.
    pub(crate) moving: MoveDurable,
    /// It lost its state and has not recovered yet.
    pub(crate) lost: bool,
    /// The recoveries it recorded.
    pub(crate) recorded: BTreeMap<WorkerId, Incarnation>,
    /// While it recovers: the sets named for the hold.
    pub(crate) named: BTreeSet<NamedSet>,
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
    /// The request named a voter set other than the pinned one.
    Voters(Vec<WorkerId>),
    /// The request named a voter set that moved: the moves, from the first
    /// set of the hold to the one the voter is pinned to.
    Moved(Vec<MoveCertificate>),
    /// The voter is not pinned, and the request named a set other than the
    /// one placement over its base gives: no answer.
    Disagree,
    /// The state could not be stored: nothing changed, nothing is sent.
    Failed(std::io::Error),
}

struct DeskState {
    voter: HoldVoter,
    pinned: Option<Vec<WorkerId>>,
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
}

/// One worker's voter of one hold.
pub(crate) struct Desk {
    me: WorkerId,
    /// `None` without durable storage: the voter answers `recovering`.
    store: Option<Arc<dyn VoterStore>>,
    state: Mutex<DeskState>,
    /// Held across a whole decision, write included.
    turn: tokio::sync::Mutex<()>,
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
            moving,
            lost,
            recorded,
            named,
        } = stored.unwrap_or_default();
        Self {
            me,
            store,
            state: Mutex::new(DeskState {
                voter: HoldVoter::from_durable(durable).with_moving(moving),
                pinned,
                loaded: loaded && !lost,
                lost,
                recorded,
                named,
            }),
            turn: tokio::sync::Mutex::new(()),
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
        wire::to_cbor(
            &Stored::new(self.me, durable, pinned, moving)
                .lost(st.lost, &st.named)
                .recovered(recorded),
        )
    }

    /// Answers a recovery read of voter `from`, which recovers in its
    /// incarnation `incarnation`: records the recovery, stored, and only
    /// then answers with its state. One that recovers itself says so, and
    /// nothing else. `None` without storage.
    pub(crate) async fn answer_recovery(
        &self,
        driver: &Driver,
        from: WorkerId,
        incarnation: Incarnation,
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
                    recorded: Vec::new(),
                }));
            }
            let known = st.recorded.get(&from).copied().unwrap_or_default();
            (incarnation > known).then(|| {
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
        Ok(Some(RecoveryAnswer {
            resolved: true,
            durable: st.voter.durable(),
            moving: st.voter.moving().clone(),
            set: st.pinned.clone().unwrap_or_default(),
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
        let bytes = wire::to_cbor(
            &Stored::new(
                self.me,
                recovered.durable,
                Some(recovered.set.clone()),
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
        st.pinned = Some(recovered.set);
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

    /// Pins the voter, if it is not pinned yet, to `set`, which other
    /// workers named as this one caught up: a voter set chosen before this
    /// worker joined, or that it lost. Returns whether the pin is stored.
    pub(crate) async fn pin(&self, driver: &Driver, set: Vec<WorkerId>) -> bool {
        let Some(store) = &self.store else {
            return true;
        };
        let _turn = self.turn.lock().await;
        let bytes = {
            let st = self.lock();
            if st.pinned.is_some() {
                return true;
            }
            self.bytes(
                &st,
                st.voter.durable(),
                Some(set.clone()),
                &st.voter.moving().clone(),
            )
        };
        let store = store.clone();
        match driver.block(move || store.write(&bytes)).await.flatten() {
            Ok(()) => {
                self.lock().pinned = Some(set);
                true
            }
            _ => false,
        }
    }

    /// Decides on `request` from `from`, which names `voters`; stores the
    /// change, if any, before it returns the answer. `agreed` is the set
    /// placement over this worker's base gives, which a voter not pinned
    /// yet requires; `None` while this worker catches up, when a voter not
    /// pinned yet answers `recovering`.
    pub(crate) async fn vote(
        &self,
        driver: &Driver,
        from: WorkerId,
        voters: &[WorkerId],
        request: &HoldRequest,
        agreed: Option<&[WorkerId]>,
    ) -> Decision {
        let recovering = || Decision::Reply {
            reply: recovering(request),
            pinned: None,
        };
        let Some(store) = &self.store else {
            return recovering();
        };
        let _turn = self.turn.lock().await;
        let (vote, pin, pinned) = {
            let st = self.lock();
            if st.lost {
                return recovering();
            }
            // A voter not pinned yet has no set to vote for while its
            // worker catches up; a pinned one, by a grant it stored or a
            // move it installed, has.
            let Some(agreed) = agreed.or(st.pinned.as_ref().map(|_| voters)) else {
                return recovering();
            };
            match &st.pinned {
                // A set that moved on to the pinned one: the candidate is
                // told the moves, and follows them.
                Some(p)
                    if p.as_slice() != voters
                        && st.voter.moving().moves.iter().any(|m| m.from == voters) =>
                {
                    return Decision::Moved(st.voter.moving().moves.clone());
                }
                Some(p) if p.as_slice() != voters => return Decision::Voters(p.clone()),
                // A set placement does not give: the voter votes for none
                // but the one it gives, and names none, since a set it
                // computes is no pin.
                None if agreed != voters => return Decision::Disagree,
                _ => {}
            }
            let vote = st.voter.vote(from, request);
            let pin = (vote.store.is_some() && st.pinned.is_none()).then(|| voters.to_vec());
            (vote, pin.clone(), pin.or_else(|| st.pinned.clone()))
        };
        if let Some(durable) = vote.store {
            let bytes = {
                let st = self.lock();
                self.bytes(&st, durable, pinned, &st.voter.moving().clone())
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
            let durable = vote.store.unwrap_or(durable);
            let moving = vote
                .moving
                .clone()
                .unwrap_or_else(|| self.lock().voter.moving().clone());
            let pinned = vote.pin.clone().or(pinned);
            let bytes = self.bytes(&self.lock(), durable, pinned, &moving);
            let store = store.clone();
            driver.block(move || store.write(&bytes)).await.flatten()?;
            let mut st = self.lock();
            if let Some(d) = vote.store {
                st.voter.stored(d);
            }
            st.voter.stored_moving(moving);
            if vote.pin.is_some() {
                st.pinned.clone_from(&vote.pin);
            }
        }
        Ok(Some((vote.reply, vote.pin)))
    }
}

#[cfg(test)]
// The tests act as programs do: they start tasks and wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests {
    use std::sync::mpsc;

    use noxerve_replication::hold::{Refusal, RoundId};

    use super::*;

    fn grant(from_incarnation: u64, epoch: u64) -> HoldRequest {
        HoldRequest::Grant {
            round: RoundId {
                incarnation: from_incarnation,
                seq: 1,
            },
            token: Token { epoch, sequence: 0 },
            version: 0,
        }
    }

    /// A store that fails, or blocks each write until the test lets it go.
    struct Hook {
        fail: bool,
        entered: Mutex<mpsc::Sender<()>>,
        go: Mutex<mpsc::Receiver<()>>,
        written: Mutex<Vec<Vec<u8>>>,
    }

    impl VoterStore for Hook {
        fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
            let _ = self.entered.lock().unwrap().send(());
            if self.fail {
                return Err(std::io::Error::other("the disk is full"));
            }
            self.go
                .lock()
                .unwrap()
                .recv()
                .expect("the test lets the write go");
            self.written.lock().unwrap().push(bytes.to_vec());
            Ok(())
        }
    }

    fn os() -> Arc<Driver> {
        Driver::os(Arc::new(noxerve_net::PeerKey::generate().unwrap()))
    }

    fn hook(fail: bool) -> (Arc<Hook>, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, entered_rx) = mpsc::channel();
        let (go_tx, go) = mpsc::channel();
        let hook = Arc::new(Hook {
            fail,
            entered: Mutex::new(entered),
            go: Mutex::new(go),
            written: Mutex::new(Vec::new()),
        });
        (hook, entered_rx, go_tx)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_write_changes_nothing_and_answers_nothing() {
        let (store, _entered, _go) = hook(true);
        let desk = Desk::new(7, Some(store.clone()), None);
        for _ in 0..2 {
            let d = desk.vote(&os(), 10, &[7], &grant(1, 1), Some(&[7])).await;
            assert!(matches!(d, Decision::Failed(_)), "{d:?}");
            assert_eq!(desk.durable(), VoterDurable::default());
            assert_eq!(desk.pinned(), None);
        }
        // Another candidate is not refused for a grant that was never
        // stored.
        let d = desk.vote(&os(), 20, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(matches!(d, Decision::Failed(_)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_write_holds_the_answer_and_the_next_decision_but_no_thread() {
        let (store, entered, go) = hook(false);
        let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
        let first = tokio::spawn({
            let desk = desk.clone();
            async move { desk.vote(&os(), 10, &[7], &grant(1, 1), Some(&[7])).await }
        });
        // The write is under way, on another thread.
        while entered.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        // This thread runs on, the voter's lock is free, and the voter has
        // not taken the new state.
        desk.verdict(30, Verdict::Suspect);
        assert_eq!(desk.durable(), VoterDurable::default());
        // A rival's request waits for its turn.
        let second = tokio::spawn({
            let desk = desk.clone();
            async move { desk.vote(&os(), 20, &[7], &grant(1, 1), Some(&[7])).await }
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!first.is_finished() && !second.is_finished());
        go.send(()).unwrap();
        let Decision::Reply { reply, pinned } = first.await.unwrap() else {
            panic!("the first grant is answered")
        };
        assert!(matches!(reply, HoldReply::Granted { .. }));
        assert_eq!(pinned, Some(vec![7]));
        // Decided from the stored state: no second grant of epoch 1.
        let Decision::Reply { reply, .. } = second.await.unwrap() else {
            panic!("the rival is answered")
        };
        assert!(matches!(
            reply,
            HoldReply::Refused {
                refusal: Refusal::Held { holder: 10 },
                ..
            }
        ));
        let d = desk.durable();
        assert_eq!(d.holder.map(|h| h.worker), Some(10));
        let stored: Stored = wire::from_cbor(&store.written.lock().unwrap()[0]).unwrap();
        assert_eq!(stored.durable(), d);
        assert_eq!(stored.voters, Some(vec![7]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_without_storage_answers_recovering() {
        let desk = Desk::new(7, None, None);
        let Decision::Reply { reply, pinned } =
            desk.vote(&os(), 10, &[7], &grant(1, 1), Some(&[7])).await
        else {
            panic!()
        };
        assert_eq!(pinned, None);
        assert!(matches!(
            reply,
            HoldReply::Refused {
                refusal: Refusal::Recovering,
                ..
            }
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_pinned_voter_names_its_set() {
        let desk = Desk::new(
            7,
            Some(hook(false).0),
            Some(Loaded {
                pinned: Some(vec![5, 7, 9]),
                ..Loaded::default()
            }),
        );
        let d = desk.vote(&os(), 10, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(matches!(d, Decision::Voters(set) if set == vec![5, 7, 9]));
    }

    /// A store that writes at once.
    #[derive(Default)]
    struct Kept(Mutex<Vec<Vec<u8>>>);

    impl VoterStore for Kept {
        fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().push(bytes.to_vec());
            Ok(())
        }
    }

    /// A voter a move installed: pinned to the new set, it names the moves
    /// to a request for the old set, and votes on the new one while its
    /// worker still catches up.
    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_a_move_installed_names_the_moves_and_votes() {
        use noxerve_replication::hold::{
            Ballot, Faults, MoveCertificate, MoveContext, MoveRequest, MoveSeal, Scheme, Signer,
            worker_of_key,
        };
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
        let first = worker_of_key(&key.key());
        let instance = noxerve_replication::hold::Instance::default();
        let from = vec![first];
        let mut to = vec![first, 7, 9];
        to.sort_unstable();
        let ballot = Ballot {
            round: 1,
            mover: first,
        };
        let held = Token {
            epoch: 4,
            sequence: 0,
        };
        let holder = Holder {
            worker: first,
            incarnation: 1,
        };
        let seal = MoveSeal::sign(&instance, 0, ballot, &from, &to, held, Some(holder), &key);
        let chain = vec![MoveCertificate {
            ballot,
            from: from.clone(),
            to: to.clone(),
            seals: vec![seal],
        }];
        let desk = Desk::new(7, Some(Arc::new(Kept::default())), None);
        let mine = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let install = MoveRequest::Install {
            chain: chain.clone(),
        };
        let (reply, pin) = desk
            .step_move(&os(), |voter, set| {
                let cx = MoveContext {
                    me: 7,
                    instance: &instance,
                    faults: Faults::Crash,
                    scheme: Scheme::ED25519,
                    trust: 0,
                    signer: &mine,
                };
                voter.move_vote(set, &install, &cx)
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, MoveReply::Installed);
        assert_eq!(pin.as_ref(), Some(&to));
        assert_eq!(desk.pinned(), Some(to.clone()));
        assert_eq!(desk.durable().highest, held);
        assert_eq!(desk.moves(), chain);
        // A request for the old set gets the moves.
        let d = desk.vote(&os(), 10, &from, &grant(1, 5), None).await;
        assert!(matches!(&d, Decision::Moved(c) if *c == chain), "{d:?}");
        // One for the new set is voted on, though the worker catches up.
        let d = desk.vote(&os(), 10, &to, &grant(1, 5), None).await;
        assert!(
            matches!(
                d,
                Decision::Reply {
                    reply: HoldReply::Refused {
                        refusal: Refusal::Held { .. },
                        ..
                    },
                    ..
                }
            ),
            "{d:?}"
        );
    }

    /// A voter whose worker lost its state votes on nothing, before and
    /// after it is pinned, and takes no part in moves; a later start reads
    /// the mark back, and a voter that read back a state of its own is not
    /// marked.
    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_that_lost_its_state_votes_on_nothing() {
        let kept = Arc::new(Kept::default());
        let desk = Desk::new(7, Some(kept.clone()), None);
        desk.lose();
        assert!(desk.is_lost());
        // The sets named for the hold are stored too: without them a later
        // start could not tell the hold's first set from another one.
        let named = BTreeSet::from([(vec![5, 7], vec![]), (vec![5, 7, 9], vec![])]);
        assert!(desk.keep_lost(&os(), named.clone()).await);
        assert_eq!(desk.named(), named);
        assert!(desk.pin(&os(), vec![5, 7, 9]).await);
        for agreed in [None, Some(&[5, 7, 9][..])] {
            let d = desk.vote(&os(), 10, &[5, 7, 9], &grant(1, 1), agreed).await;
            assert!(
                matches!(
                    d,
                    Decision::Reply {
                        reply: HoldReply::Refused {
                            refusal: Refusal::Recovering,
                            ..
                        },
                        pinned: None,
                    }
                ),
                "{d:?}"
            );
        }
        assert_eq!(desk.durable(), VoterDurable::default());
        let moved = desk
            .step_move(&os(), |_, _| {
                panic!("a voter that lost its state decides no move")
            })
            .await
            .unwrap();
        assert_eq!(moved, None);
        // A later start reads the mark back.
        let bytes = kept.0.lock().unwrap().last().unwrap().clone();
        let stored: Stored = wire::from_cbor(&bytes).unwrap();
        assert!(stored.lost);
        assert_eq!(stored.voters, Some(vec![5, 7, 9]));
        let again = Desk::new(7, Some(kept.clone()), stored.loaded());
        assert!(again.is_lost());
        // A voter that read back a state of its own keeps it.
        let kept_state = Desk::new(
            7,
            Some(kept),
            Some(Loaded {
                pinned: Some(vec![7]),
                ..Loaded::default()
            }),
        );
        kept_state.lose();
        assert!(!kept_state.is_lost());
    }

    /// A voter answers a recovery read only once it stored the recovery,
    /// and names it from then on; one that recovers itself says so. The
    /// voter that recovered takes the state read, released, stores it with
    /// its own recovery and those it read, and votes again: only above the
    /// newest epoch it read.
    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_that_lost_its_state_recovers_from_the_others() {
        let kept = Arc::new(Kept::default());
        let other = Desk::new(5, Some(kept.clone()), None);
        let d = other
            .vote(&os(), 10, &[5, 7, 9], &grant(1, 4), Some(&[5, 7, 9]))
            .await;
        assert!(matches!(d, Decision::Reply { .. }), "{d:?}");
        let answer = other.answer_recovery(&os(), 7, 3).await.unwrap().unwrap();
        let stored: Stored = wire::from_cbor(kept.0.lock().unwrap().last().unwrap()).unwrap();
        assert_eq!(stored.recovered, [(7, 3)]);
        assert_eq!(answer.recorded, [(7, 3)]);
        assert_eq!(other.recorded(), [(7, 3)]);
        assert_eq!(answer.set, [5, 7, 9]);
        assert_eq!(answer.durable.highest.epoch, 4);

        let lost = Desk::new(7, Some(Arc::new(Kept::default())), None);
        lost.lose();
        // It knows nothing yet, and says so.
        let unknown = lost.answer_recovery(&os(), 9, 2).await.unwrap().unwrap();
        assert!(!unknown.resolved && unknown.set.is_empty());
        let recovered = Recovered {
            durable: VoterDurable {
                released: true,
                ..answer.durable
            },
            moving: answer.moving,
            set: answer.set,
            recorded: answer.recorded,
        };
        assert!(lost.recovered(&os(), recovered, 3).await);
        assert!(!lost.is_lost());
        assert_eq!(lost.pinned(), Some(vec![5, 7, 9]));
        assert_eq!(lost.recorded(), [(7, 3)]);
        // Epoch 4 is never granted again; epoch 5 is.
        let d = lost.vote(&os(), 11, &[5, 7, 9], &grant(1, 4), None).await;
        assert!(
            matches!(
                d,
                Decision::Reply {
                    reply: HoldReply::Refused { .. },
                    ..
                }
            ),
            "{d:?}"
        );
        let d = lost.vote(&os(), 11, &[5, 7, 9], &grant(1, 5), None).await;
        assert!(
            matches!(
                d,
                Decision::Reply {
                    reply: HoldReply::Granted { .. },
                    ..
                }
            ),
            "{d:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_answers_recovering_while_its_worker_catches_up() {
        let desk = Desk::new(7, Some(Arc::new(Kept::default())), None);
        let Decision::Reply { reply, pinned } =
            desk.vote(&os(), 10, &[7], &grant(1, 1), None).await
        else {
            panic!()
        };
        assert_eq!(pinned, None);
        assert!(matches!(
            reply,
            HoldReply::Refused {
                refusal: Refusal::Recovering,
                ..
            }
        ));
        assert_eq!(desk.durable(), VoterDurable::default());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_unpinned_voter_votes_only_for_the_set_placement_gives() {
        let desk = Desk::new(7, Some(Arc::new(Kept::default())), None);
        let agreed = [5, 7, 9];
        let d = desk
            .vote(&os(), 10, &[7], &grant(1, 1), Some(&agreed))
            .await;
        assert!(matches!(d, Decision::Disagree), "{d:?}");
        assert_eq!(desk.pinned(), None);
        let d = desk
            .vote(&os(), 10, &agreed, &grant(1, 1), Some(&agreed))
            .await;
        assert!(
            matches!(&d, Decision::Reply { pinned: Some(p), .. } if *p == agreed),
            "{d:?}"
        );
        assert_eq!(desk.pinned(), Some(agreed.to_vec()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_pinned_as_its_worker_caught_up_names_that_set() {
        let store = Arc::new(Kept::default());
        let desk = Desk::new(7, Some(store.clone()), None);
        assert!(desk.pin(&os(), vec![1]).await);
        let stored: Stored = wire::from_cbor(&store.0.lock().unwrap()[0]).unwrap();
        assert_eq!(stored.voters, Some(vec![1]));
        // A voter set the worker learned is a pin: placement no longer
        // counts, and a later pin changes nothing.
        let d = desk.vote(&os(), 10, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(
            matches!(&d, Decision::Voters(set) if *set == vec![1]),
            "{d:?}"
        );
        assert!(desk.pin(&os(), vec![7]).await);
        assert_eq!(desk.pinned(), Some(vec![1]));
    }

    /// A record that keeps only the newest token, the holder and the
    /// version: the voter goes on from it, and the next grant takes the
    /// next epoch.
    #[derive(Serialize)]
    #[serde(rename_all = "kebab-case")]
    struct ShortRecord {
        worker: WorkerId,
        voters: Option<Vec<WorkerId>>,
        highest: (u64, u64),
        holder: Option<WorkerId>,
        version: u64,
    }

    #[test]
    fn a_short_record_takes_the_next_epoch() {
        let bytes = wire::to_cbor(&ShortRecord {
            worker: 7,
            voters: Some(vec![5, 7, 9]),
            highest: (3, 12),
            holder: Some(10),
            version: 4,
        });
        let stored: Stored = wire::from_cbor(&bytes).unwrap();
        let d = stored.durable();
        assert_eq!(
            d.highest,
            Token {
                epoch: 3,
                sequence: 12
            }
        );
        assert!(d.released);
        assert_eq!(d.version, 4);
        let mut voter = HoldVoter::from_durable(d);
        let next = noxerve_replication::hold::next_token(d.highest);
        assert_eq!(
            next,
            Token {
                epoch: 4,
                sequence: 0
            }
        );
        let reply = voter.handle(
            20,
            &HoldRequest::Grant {
                round: RoundId {
                    incarnation: 1,
                    seq: 1,
                },
                token: next,
                version: 4,
            },
        );
        assert!(matches!(reply, HoldReply::Granted { token, .. } if token == next));
        // Once stored again, the record keeps everything.
        let again = Stored::new(7, voter.durable(), stored.voters.clone(), voter.moving());
        let bytes = wire::to_cbor(&again);
        let back: Stored = wire::from_cbor(&bytes).unwrap();
        assert_eq!(back.durable(), voter.durable());
    }
}
