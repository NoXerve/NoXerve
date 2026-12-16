//! A lease voter at its desk: it decides, stores, and only then answers.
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
use noxerve_replication::lease::{
    Holder, LeaseReply, LeaseRequest, LeaseVoter, Verdict, VoterDurable, recovering,
};
use serde::{Deserialize, Serialize};

use crate::lease::Token;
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
        crate::lease::write_atomic(&self.0, bytes)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reserved: Option<WorkerId>,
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
            reserved: d.reserved,
            version: d.version,
        }
    }

    /// The voter's state. A record without `released` names no holder the
    /// voter keeps the lease for: its holder counts as released, and the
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
            reserved: self.reserved.filter(|_| self.released == Some(true)),
            version: self.version,
        }
    }
}

/// What the desk decided.
#[derive(Debug)]
pub(crate) enum Decision {
    /// The answer, stored first if it changed anything; with the voter
    /// set the voter pinned with this decision, if it did.
    Reply {
        reply: LeaseReply,
        pinned: Option<Vec<WorkerId>>,
    },
    /// The request named a voter set other than the pinned one.
    Voters(Vec<WorkerId>),
    /// The state could not be stored: nothing changed, nothing is sent.
    Failed(std::io::Error),
}

struct DeskState {
    voter: LeaseVoter,
    pinned: Option<Vec<WorkerId>>,
}

/// One worker's voter of one lease.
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
        stored: Option<(VoterDurable, Option<Vec<WorkerId>>)>,
    ) -> Self {
        let (durable, pinned) = stored.unwrap_or_default();
        Self {
            me,
            store,
            state: Mutex::new(DeskState {
                voter: LeaseVoter::from_durable(durable),
                pinned,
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

    /// The voter set the voter is pinned to.
    pub(crate) fn pinned(&self) -> Option<Vec<WorkerId>> {
        self.lock().pinned.clone()
    }

    /// Takes in membership's verdict on `member`'s lifetime.
    pub(crate) fn verdict(&self, member: WorkerId, verdict: Verdict) {
        self.lock().voter.verdict(member, verdict);
    }

    /// Takes in that `member` runs incarnation `incarnation` now.
    pub(crate) fn lifetime(&self, member: WorkerId, incarnation: u64) {
        self.lock().voter.lifetime(member, incarnation);
    }

    /// Decides on `request` from `from`, which names `voters`; stores the
    /// change, if any, before it returns the answer.
    pub(crate) async fn vote(
        &self,
        from: WorkerId,
        voters: &[WorkerId],
        request: &LeaseRequest,
    ) -> Decision {
        let Some(store) = &self.store else {
            return Decision::Reply {
                reply: recovering(request),
                pinned: None,
            };
        };
        let _turn = self.turn.lock().await;
        let (vote, pin, pinned) = {
            let st = self.lock();
            if let Some(p) = &st.pinned
                && p.as_slice() != voters
            {
                return Decision::Voters(p.clone());
            }
            let vote = st.voter.vote(from, request);
            let pin = (vote.store.is_some() && st.pinned.is_none()).then(|| voters.to_vec());
            (vote, pin.clone(), pin.or_else(|| st.pinned.clone()))
        };
        if let Some(durable) = vote.store {
            let bytes = wire::to_cbor(&Stored::new(self.me, durable, pinned));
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
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use noxerve_replication::lease::{Refusal, RoundId};

    use super::*;

    fn grant(from_incarnation: u64, epoch: u64) -> LeaseRequest {
        LeaseRequest::Grant {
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
            let d = desk.vote(10, &[7], &grant(1, 1)).await;
            assert!(matches!(d, Decision::Failed(_)), "{d:?}");
            assert_eq!(desk.durable(), VoterDurable::default());
            assert_eq!(desk.pinned(), None);
        }
        // Another candidate is not refused for a grant that was never
        // stored.
        let d = desk.vote(20, &[7], &grant(1, 1)).await;
        assert!(matches!(d, Decision::Failed(_)));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_write_holds_the_answer_and_the_next_decision_but_no_thread() {
        let (store, entered, go) = hook(false);
        let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
        let first = tokio::spawn({
            let desk = desk.clone();
            async move { desk.vote(10, &[7], &grant(1, 1)).await }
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
            async move { desk.vote(20, &[7], &grant(1, 1)).await }
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!first.is_finished() && !second.is_finished());
        go.send(()).unwrap();
        let Decision::Reply { reply, pinned } = first.await.unwrap() else {
            panic!("the first grant is answered")
        };
        assert!(matches!(reply, LeaseReply::Granted { .. }));
        assert_eq!(pinned, Some(vec![7]));
        // Decided from the stored state: no second grant of epoch 1.
        let Decision::Reply { reply, .. } = second.await.unwrap() else {
            panic!("the rival is answered")
        };
        assert!(matches!(
            reply,
            LeaseReply::Refused {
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
        let Decision::Reply { reply, pinned } = desk.vote(10, &[7], &grant(1, 1)).await else {
            panic!()
        };
        assert_eq!(pinned, None);
        assert!(matches!(
            reply,
            LeaseReply::Refused {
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
        let d = desk.vote(10, &[7], &grant(1, 1)).await;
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
        let mut voter = LeaseVoter::from_durable(d);
        let next = noxerve_replication::lease::next_token(d.highest);
        assert_eq!(
            next,
            Token {
                epoch: 4,
                sequence: 0
            }
        );
        let reply = voter.handle(
            20,
            &LeaseRequest::Grant {
                round: RoundId {
                    incarnation: 1,
                    seq: 1,
                },
                token: next,
                version: 4,
            },
        );
        assert!(matches!(reply, LeaseReply::Granted { token, .. } if token == next));
        // Once stored again, the record keeps everything.
        let again = Stored::new(7, voter.durable(), stored.voters.clone());
        let bytes = wire::to_cbor(&again);
        let back: Stored = wire::from_cbor(&bytes).unwrap();
        assert_eq!(back.durable(), voter.durable());
    }
}
