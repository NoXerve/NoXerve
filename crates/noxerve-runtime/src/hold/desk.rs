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

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use noxerve_placement::{GroupSalt, WorkerId};
use noxerve_replication::hold::{
    HoldReply, HoldRequest, HoldVoter, Holder, RoundId, Verdict, VoterDurable, recovering,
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

/// A voter's state in a file of the worker's data directory.
pub(crate) struct FileStore(pub(crate) StoragePath);

impl VoterStore for FileStore {
    fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        self.0.write(bytes)
    }
}

/// The voter's durable state as stored, with the voter set it is pinned to.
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
}

impl Stored {
    pub(crate) fn new(worker: WorkerId, d: VoterDurable, voters: Option<Vec<WorkerId>>) -> Self {
        Self {
            worker,
            voters,
            highest: (d.highest.epoch, d.highest.sequence),
            holder: d.holder.map(|h| h.worker),
            holder_incarnation: d.holder.map(|h| h.incarnation),
            released: Some(d.released),
            version: d.version,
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

/// What the desk decided.
#[derive(Debug)]
pub(crate) enum Decision {
    /// The answer, stored first if it changed anything; with the voter
    /// set the voter pinned with this decision, if it did, and the answers
    /// to waiting pre-votes that are due now.
    Reply {
        reply: HoldReply,
        pinned: Option<Vec<WorkerId>>,
        due: Vec<(From, HoldReply)>,
    },
    /// The request named a voter set other than the pinned one.
    Voters(Vec<WorkerId>),
    /// The state could not be stored: nothing changed, and the answer is
    /// `recovering`, which promises nothing.
    Failed(std::io::Error),
    /// A copy of a request that still waits for its answer.
    Copy,
}

struct DeskState {
    voter: HoldVoter,
    pinned: Option<Vec<WorkerId>>,
}

impl DeskState {
    /// The answers to waiting pre-votes that are due now, each with the
    /// link to send it on.
    fn due(&mut self) -> Vec<(From, HoldReply)> {
        let mut due = Vec::new();
        while let Some((to, reply)) = self.voter.due() {
            let link = self.voter.link(to).unwrap_or_default();
            due.push(((to, link), reply));
        }
        due
    }
}

/// The candidate that a request came from, and the link it came on: 0 for
/// this worker's own.
pub(crate) type From = (WorkerId, u64);

/// One worker's voter of one hold.
pub(crate) struct Desk {
    me: WorkerId,
    /// `None` without durable storage: the voter answers `recovering`.
    store: Option<Arc<dyn VoterStore>>,
    state: Mutex<DeskState>,
    /// Held across a whole decision, write included.
    turn: tokio::sync::Mutex<()>,
    /// The requests that wait for their answer, by the link they came on
    /// and their round.
    waiting: Mutex<BTreeSet<(From, RoundId)>>,
    /// Told of every decision taken and every membership event heard: for
    /// the tests.
    #[cfg(test)]
    decided: tokio::sync::Notify,
}

/// A request that waits for its answer, until dropped.
struct Waiting<'a> {
    desk: &'a Desk,
    request: (From, RoundId),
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
        stored: Option<(VoterDurable, Option<Vec<WorkerId>>)>,
    ) -> Self {
        let (durable, pinned) = stored.unwrap_or_default();
        Self {
            me,
            store,
            state: Mutex::new(DeskState {
                voter: HoldVoter::from_durable(durable),
                pinned,
            }),
            turn: tokio::sync::Mutex::new(()),
            waiting: Mutex::new(BTreeSet::new()),
            #[cfg(test)]
            decided: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DeskState> {
        self.state.lock().expect("voter lock")
    }

    /// The durable state the voter holds now.
    pub(crate) fn durable(&self) -> VoterDurable {
        self.lock().voter.durable()
    }

    /// The voter set the voter is pinned to.
    pub(crate) fn pinned(&self) -> Option<Vec<WorkerId>> {
        self.lock().pinned.clone()
    }

    /// Takes in membership's verdict on start `start` of `member`: the one
    /// the record that membership took the verdict on names, which may be
    /// older than the start the voter learned from a hello since, as when
    /// news of a death comes late. The verdict is on that lifetime alone.
    ///
    /// A record that names no start says nothing the voter can take, and no
    /// worker sends one: every worker names its start in its membership
    /// metadata (protocol.md, section 9.2), and a tombstone keeps it. A
    /// guess at the start, as the one the voter knows, could take a later
    /// start for dead and let another worker hold beside it.
    pub(crate) fn verdict(&self, member: WorkerId, start: Option<u64>, verdict: Verdict) {
        if let Some(incarnation) = start {
            self.lock().voter.verdict_on(member, incarnation, verdict);
        }
    }

    /// Takes in that `member` runs incarnation `incarnation` now.
    pub(crate) fn lifetime(&self, member: WorkerId, incarnation: u64) {
        self.lock().voter.lifetime(member, incarnation);
    }

    /// Ranks waiting pre-votes by the succession order of the hold `name`
    /// in the group with salt `salt`.
    pub(crate) fn rank_by(&self, salt: &GroupSalt, name: &str) {
        let mut st = self.lock();
        if !st.voter.is_ranked() {
            st.voter.rank_by(salt.clone(), name.as_bytes());
        }
    }

    /// `from` withdrew its pre-votes of `round` and older ones.
    pub(crate) fn withdraw(&self, from: From, round: RoundId) {
        self.lock().voter.withdraw(from.0, round);
    }

    /// Link `from` closed: a pre-vote that waited on it waits no more.
    pub(crate) fn link_closed(&self, from: From) {
        self.lock().voter.link_closed(from.0, from.1);
    }

    /// The answers to waiting pre-votes that are due now. A decision under
    /// way gives them itself, once it is stored.
    pub(crate) fn due(&self) -> Vec<(From, HoldReply)> {
        let Ok(_turn) = self.turn.try_lock() else {
            return Vec::new();
        };
        self.lock().due()
    }

    /// Decides on `request` from `from`, as a voter that sees a path from
    /// every member: for tests.
    #[cfg(test)]
    pub(crate) async fn vote(
        &self,
        driver: &Driver,
        from: From,
        voters: &[WorkerId],
        request: &HoldRequest,
    ) -> Decision {
        self.vote_seeing(driver, from, voters, request, |_| true)
            .await
    }

    /// Decides on `request` from `from`, which names `voters`; stores the
    /// change, if any, before it returns the answer. A candidate sends a
    /// request again while it has no answer: a copy of one that still waits
    /// here is dropped, as its answer is on the way. One that came on
    /// another link is answered too: the first link may have closed, and the
    /// first answer is lost with it. `reaches` says whether this worker sees a path to it from a member:
    /// it votes for the successor of a handover only if it sees one
    /// ([`HoldVoter::vote_seeing`](noxerve_replication::hold::HoldVoter::vote_seeing)).
    pub(crate) async fn vote_seeing(
        &self,
        driver: &Driver,
        from: From,
        voters: &[WorkerId],
        request: &HoldRequest,
        reaches: impl Fn(WorkerId) -> bool,
    ) -> Decision {
        let Some(store) = &self.store else {
            return Decision::Reply {
                reply: recovering(request),
                pinned: None,
                due: Vec::new(),
            };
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
        let (vote, pin, pinned) = {
            let st = self.lock();
            if let Some(p) = &st.pinned
                && p.as_slice() != voters
            {
                return Decision::Voters(p.clone());
            }
            let vote = st.voter.vote_seeing(from.0, request, reaches);
            let pin = (vote.store.is_some() && st.pinned.is_none()).then(|| voters.to_vec());
            (vote, pin.clone(), pin.or_else(|| st.pinned.clone()))
        };
        if let Some(durable) = vote.store {
            let bytes = wire::to_cbor(&Stored::new(self.me, durable, pinned));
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
        let mut st = self.lock();
        st.voter.take_pre_vote(from.0, from.1, request, &vote.reply);
        #[cfg(test)]
        self.decided.notify_waiters();
        Decision::Reply {
            reply: vote.reply,
            pinned: pin,
            due: st.due(),
        }
    }
}

/// What the sim tests see of a worker's voter.
#[cfg(test)]
impl super::HoldRt {
    /// Waits until `ready` holds of this worker's voter: each decision the
    /// voter takes, and each membership event it hears, is an event to look
    /// again on.
    pub(crate) async fn until_voter(&self, ready: impl Fn(&HoldVoter) -> bool) {
        loop {
            let decided = self.desk.decided.notified();
            tokio::pin!(decided);
            decided.as_mut().enable();
            // A copy, so that `ready` may take other locks.
            let voter = self.desk.lock().voter.clone();
            if ready(&voter) {
                return;
            }
            decided.await;
        }
    }

    /// Tells those that wait in [`until_voter`](Self::until_voter) that a
    /// membership event came.
    pub(super) fn heard(&self) {
        self.desk.decided.notify_waiters();
    }

    /// Whether this worker's voter takes lifetime `incarnation` of `member`
    /// for over by membership's verdict.
    pub(crate) fn takes_for_dead(&self, member: WorkerId, incarnation: u64) -> bool {
        self.desk.lock().voter.takes_for_dead(member, incarnation)
    }
}

#[cfg(test)]
// The tests act as programs do: they start tasks and wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests {
    use std::sync::mpsc;

    use noxerve_replication::hold::Refusal;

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
    async fn a_failed_write_changes_nothing() {
        let (store, _entered, _go) = hook(true);
        let desk = Desk::new(7, Some(store.clone()), None);
        for _ in 0..2 {
            let d = desk.vote(&os(), (10, 1), &[7], &grant(1, 1)).await;
            assert!(matches!(d, Decision::Failed(_)), "{d:?}");
            assert_eq!(desk.durable(), VoterDurable::default());
            assert_eq!(desk.pinned(), None);
        }
        // Another candidate is not refused for a grant that was never
        // stored.
        let d = desk.vote(&os(), (20, 1), &[7], &grant(1, 1)).await;
        assert!(matches!(d, Decision::Failed(_)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_write_holds_the_answer_and_the_next_decision_but_no_thread() {
        let (store, entered, go) = hook(false);
        let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
        let first = tokio::spawn({
            let desk = desk.clone();
            async move { desk.vote(&os(), (10, 1), &[7], &grant(1, 1)).await }
        });
        // The write is under way, on another thread.
        while entered.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        // This thread runs on, the voter's lock is free, and the voter has
        // not taken the new state.
        desk.verdict(30, Some(1), Verdict::Suspect);
        assert_eq!(desk.durable(), VoterDurable::default());
        // A rival's request waits for its turn.
        let second = tokio::spawn({
            let desk = desk.clone();
            async move { desk.vote(&os(), (20, 1), &[7], &grant(1, 1)).await }
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!first.is_finished() && !second.is_finished());
        go.send(()).unwrap();
        let Decision::Reply { reply, pinned, .. } = first.await.unwrap() else {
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
    async fn a_copy_of_a_request_that_waits_is_dropped() {
        let (store, entered, go) = hook(false);
        let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
        let first = tokio::spawn({
            let desk = desk.clone();
            async move { desk.vote(&os(), (10, 1), &[7], &grant(1, 1)).await }
        });
        while entered.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        for _ in 0..3 {
            let copy = desk.vote(&os(), (10, 1), &[7], &grant(1, 1)).await;
            assert!(matches!(copy, Decision::Copy), "{copy:?}");
        }
        go.send(()).unwrap();
        assert!(matches!(first.await.unwrap(), Decision::Reply { .. }));
        // Its answer may be lost: asked again, the voter answers again, and
        // stores nothing more.
        let again = desk.vote(&os(), (10, 1), &[7], &grant(1, 1)).await;
        assert!(matches!(
            again,
            Decision::Reply {
                reply: HoldReply::Granted { .. },
                ..
            }
        ));
        assert_eq!(store.written.lock().unwrap().len(), 1);
    }

    /// A link closes while the voter stores: the answer to the request that
    /// came on it is lost, and the candidate asks again on another link.
    /// That copy has its own answer, after the same write.
    #[tokio::test(flavor = "current_thread")]
    async fn a_copy_on_another_link_is_answered() {
        let (store, entered, go) = hook(false);
        let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
        let ask = |link| {
            let desk = desk.clone();
            let vote = async move { desk.vote(&os(), (10, link), &[7], &grant(1, 1)).await };
            tokio::spawn(vote)
        };
        let first = ask(1);
        while entered.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        let second = ask(2);
        tokio::task::yield_now().await;
        go.send(()).unwrap();
        for answer in [first, second] {
            let answer = answer.await.unwrap();
            assert!(
                matches!(
                    answer,
                    Decision::Reply {
                        reply: HoldReply::Granted { .. },
                        ..
                    }
                ),
                "{answer:?}"
            );
        }
        assert_eq!(store.written.lock().unwrap().len(), 1);
    }

    /// A store whose writes arrive, and are reported as failed.
    #[derive(Default)]
    struct HalfWay(Mutex<Option<Vec<u8>>>);

    impl VoterStore for HalfWay {
        fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
            *self.0.lock().unwrap() = Some(bytes.to_vec());
            Err(std::io::Error::other("written, but not synced"))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_write_that_failed_half_way_makes_the_next_start_only_stricter() {
        let store = Arc::new(HalfWay::default());
        let desk = Desk::new(7, Some(store.clone()), None);
        let d = desk.vote(&os(), (10, 1), &[7], &grant(1, 5)).await;
        assert!(matches!(d, Decision::Failed(_)), "{d:?}");
        assert_eq!(desk.durable(), VoterDurable::default());

        let bytes = store.0.lock().unwrap().clone().unwrap();
        let stored: Stored = wire::from_cbor(&bytes).unwrap();
        let before = HoldVoter::new();
        let after = HoldVoter::from_durable(stored.durable());
        assert_eq!(after.durable().highest.epoch, 5);
        for (from, epoch) in (1..8).flat_map(|e| [(10, e), (20, e)]) {
            let request = grant(1, epoch);
            let granted =
                |v: &HoldVoter| matches!(v.vote(from, &request).reply, HoldReply::Granted { .. });
            assert!(!granted(&after) || granted(&before), "{from} {epoch}");
        }
        // It refuses the others, names worker 10, and takes its release.
        let refused =
            |v: &HoldVoter| !matches!(v.vote(20, &grant(1, 6)).reply, HoldReply::Granted { .. });
        assert!(refused(&after) && !refused(&before));
        let round = RoundId {
            incarnation: 1,
            seq: 2,
        };
        let release = after.vote(
            10,
            &HoldRequest::Release {
                round,
                token: Token {
                    epoch: 5,
                    sequence: 0,
                },
                successor: None,
                version: 0,
                waits: false,
            },
        );
        assert_eq!(release.reply, HoldReply::Released { round });
        assert!(!refused(&HoldVoter::from_durable(release.store.unwrap())));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_voter_without_storage_answers_recovering() {
        let desk = Desk::new(7, None, None);
        let Decision::Reply { reply, pinned, .. } =
            desk.vote(&os(), (10, 1), &[7], &grant(1, 1)).await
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
            Some((VoterDurable::default(), Some(vec![5, 7, 9]))),
        );
        let d = desk.vote(&os(), (10, 1), &[7], &grant(1, 1)).await;
        assert!(matches!(d, Decision::Voters(set) if set == vec![5, 7, 9]));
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
        let again = Stored::new(7, voter.durable(), stored.voters.clone());
        let bytes = wire::to_cbor(&again);
        let back: Stored = wire::from_cbor(&bytes).unwrap();
        assert_eq!(back.durable(), voter.durable());
    }
}
