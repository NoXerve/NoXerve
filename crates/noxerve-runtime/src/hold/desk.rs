//! A hold voter at its desk: it decides, stores, and only then answers.
//!
//! The decisions are taken one at a time, in the order they reach the desk,
//! so that two requests are never decided from the same state when the
//! first one changes it. A decision that changes the voter's durable state
//! is written to stable storage on a blocking thread, outside every lock;
//! the voter takes the new state, and the answer leaves, only once the
//! write completed. A write that fails leaves the voter as it was, and no
//! answer leaves.

use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;
use noxerve_replication::hold::{
    HoldReply, HoldRequest, HoldVoter, Holder, MoveCertificate, MoveDurable, MoveReply, MoveVote,
    Verdict, VoterDurable, recovering,
};
use serde::{Deserialize, Serialize};

use crate::hold::Token;
use crate::wire;

/// Where a voter's durable state goes.
pub(crate) trait VoterStore: Send + Sync + 'static {
    /// Writes `bytes` so that a crash leaves either the old or the new
    /// contents. Called on a blocking thread.
    fn write(&self, bytes: &[u8]) -> std::io::Result<()>;
}

/// A voter's state in a file of the worker's data directory.
pub(crate) struct FileStore(pub(crate) std::path::PathBuf);

impl VoterStore for FileStore {
    fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        crate::hold::write_atomic(&self.0, bytes)
    }
}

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
    /// The voter lost its state once: it answers `recovering` from then on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lost: bool,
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
        }
    }

    fn lost(mut self, lost: bool) -> Self {
        self.lost = lost;
        self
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

/// A voter's state as a start reads it back: its durable state, the set it
/// is pinned to, what it keeps of moves, and whether it lost its state.
pub(crate) type Loaded = (VoterDurable, Option<Vec<WorkerId>>, MoveDurable, bool);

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
    /// votes on nothing.
    lost: bool,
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
        let (durable, pinned, moving, lost) = stored.unwrap_or_default();
        Self {
            me,
            store,
            state: Mutex::new(DeskState {
                voter: HoldVoter::from_durable(durable).with_moving(moving),
                pinned,
                loaded,
                lost,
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

    /// Whether the voter lost its state.
    #[cfg(test)]
    pub(crate) fn is_lost(&self) -> bool {
        self.lock().lost
    }

    /// Stores that the voter lost its state, if it did, so that a later
    /// start, whose data directory no longer says the worker lost it,
    /// keeps answering `recovering`. Returns whether that is stored.
    pub(crate) async fn keep_lost(&self) -> bool {
        let Some(store) = &self.store else {
            return true;
        };
        let _turn = self.turn.lock().await;
        let bytes = {
            let st = self.lock();
            if !st.lost {
                return true;
            }
            wire::to_cbor(
                &Stored::new(
                    self.me,
                    st.voter.durable(),
                    st.pinned.clone(),
                    st.voter.moving(),
                )
                .lost(true),
            )
        };
        let store = store.clone();
        matches!(
            tokio::task::spawn_blocking(move || store.write(&bytes)).await,
            Ok(Ok(()))
        )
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
    pub(crate) async fn pin(&self, set: Vec<WorkerId>) -> bool {
        let Some(store) = &self.store else {
            return true;
        };
        let _turn = self.turn.lock().await;
        let (durable, moving, lost) = {
            let st = self.lock();
            if st.pinned.is_some() {
                return true;
            }
            (st.voter.durable(), st.voter.moving().clone(), st.lost)
        };
        let bytes =
            wire::to_cbor(&Stored::new(self.me, durable, Some(set.clone()), &moving).lost(lost));
        let store = store.clone();
        match tokio::task::spawn_blocking(move || store.write(&bytes)).await {
            Ok(Ok(())) => {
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
            let moving = self.lock().voter.moving().clone();
            let bytes = wire::to_cbor(&Stored::new(self.me, durable, pinned, &moving));
            let store = store.clone();
            match tokio::task::spawn_blocking(move || store.write(&bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Decision::Failed(e),
                Err(e) => return Decision::Failed(std::io::Error::other(e.to_string())),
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
            let bytes = wire::to_cbor(&Stored::new(self.me, durable, pinned, &moving));
            let store = store.clone();
            match tokio::task::spawn_blocking(move || store.write(&bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(e) => return Err(std::io::Error::other(e.to_string())),
            }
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
            let d = desk.vote(10, &[7], &grant(1, 1), Some(&[7])).await;
            assert!(matches!(d, Decision::Failed(_)), "{d:?}");
            assert_eq!(desk.durable(), VoterDurable::default());
            assert_eq!(desk.pinned(), None);
        }
        // Another candidate is not refused for a grant that was never
        // stored.
        let d = desk.vote(20, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(matches!(d, Decision::Failed(_)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_write_holds_the_answer_and_the_next_decision_but_no_thread() {
        let (store, entered, go) = hook(false);
        let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
        let first = tokio::spawn({
            let desk = desk.clone();
            async move { desk.vote(10, &[7], &grant(1, 1), Some(&[7])).await }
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
            async move { desk.vote(20, &[7], &grant(1, 1), Some(&[7])).await }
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
        let Decision::Reply { reply, pinned } = desk.vote(10, &[7], &grant(1, 1), Some(&[7])).await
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
            Some((
                VoterDurable::default(),
                Some(vec![5, 7, 9]),
                MoveDurable::default(),
                false,
            )),
        );
        let d = desk.vote(10, &[7], &grant(1, 1), Some(&[7])).await;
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
            .step_move(|voter, set| {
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
        let d = desk.vote(10, &from, &grant(1, 5), None).await;
        assert!(matches!(&d, Decision::Moved(c) if *c == chain), "{d:?}");
        // One for the new set is voted on, though the worker catches up.
        let d = desk.vote(10, &to, &grant(1, 5), None).await;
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
        assert!(desk.keep_lost().await);
        assert!(desk.pin(vec![5, 7, 9]).await);
        for agreed in [None, Some(&[5, 7, 9][..])] {
            let d = desk.vote(10, &[5, 7, 9], &grant(1, 1), agreed).await;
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
            .step_move(|_, _| panic!("a voter that lost its state decides no move"))
            .await
            .unwrap();
        assert_eq!(moved, None);
        // A later start reads the mark back.
        let bytes = kept.0.lock().unwrap().last().unwrap().clone();
        let stored: Stored = wire::from_cbor(&bytes).unwrap();
        assert!(stored.lost);
        assert_eq!(stored.voters, Some(vec![5, 7, 9]));
        let again = Desk::new(
            7,
            Some(kept.clone()),
            Some((
                stored.durable(),
                stored.voters.clone(),
                stored.moving().unwrap(),
                stored.lost,
            )),
        );
        assert!(again.is_lost());
        // A voter that read back a state of its own keeps it.
        let kept_state = Desk::new(
            7,
            Some(kept),
            Some((
                VoterDurable::default(),
                Some(vec![7]),
                MoveDurable::default(),
                false,
            )),
        );
        kept_state.lose();
        assert!(!kept_state.is_lost());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_answers_recovering_while_its_worker_catches_up() {
        let desk = Desk::new(7, Some(Arc::new(Kept::default())), None);
        let Decision::Reply { reply, pinned } = desk.vote(10, &[7], &grant(1, 1), None).await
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
        let d = desk.vote(10, &[7], &grant(1, 1), Some(&agreed)).await;
        assert!(matches!(d, Decision::Disagree), "{d:?}");
        assert_eq!(desk.pinned(), None);
        let d = desk.vote(10, &agreed, &grant(1, 1), Some(&agreed)).await;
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
        assert!(desk.pin(vec![1]).await);
        let stored: Stored = wire::from_cbor(&store.0.lock().unwrap()[0]).unwrap();
        assert_eq!(stored.voters, Some(vec![1]));
        // A voter set the worker learned is a pin: placement no longer
        // counts, and a later pin changes nothing.
        let d = desk.vote(10, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(
            matches!(&d, Decision::Voters(set) if *set == vec![1]),
            "{d:?}"
        );
        assert!(desk.pin(vec![7]).await);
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
