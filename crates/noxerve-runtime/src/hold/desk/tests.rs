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

/// What `desk` answers to a request that shows no certificate, which came
/// on link 1, as a voter that sees a path from every member.
async fn vote(
    desk: &Desk,
    from: WorkerId,
    voters: &[WorkerId],
    request: &HoldRequest,
    agreed: Option<&[WorkerId]>,
) -> Decision {
    vote_on(desk, (from, 1), voters, request, agreed).await
}

/// The same, for a request that came on the link `from` names.
async fn vote_on(
    desk: &Desk,
    from: From,
    voters: &[WorkerId],
    request: &HoldRequest,
    agreed: Option<&[WorkerId]>,
) -> Decision {
    let proves = |_: &[WorkerId], _: &[MoveCertificate]| false;
    let agreed = |_| agreed.map(<[WorkerId]>::to_vec);
    (desk.vote(&os(), from, voters, request, agreed, proves, |_| true)).await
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
        let d = vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(matches!(d, Decision::Failed(_)), "{d:?}");
        assert_eq!(desk.durable(), VoterDurable::default());
        assert_eq!(desk.pinned(), None);
    }
    // Another candidate is not refused for a grant that was never
    // stored.
    let d = vote(&desk, 20, &[7], &grant(1, 1), Some(&[7])).await;
    assert!(matches!(d, Decision::Failed(_)));
}

#[tokio::test(flavor = "current_thread")]
async fn a_slow_write_holds_the_answer_and_the_next_decision_but_no_thread() {
    let (store, entered, go) = hook(false);
    let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
    let first = tokio::spawn({
        let desk = desk.clone();
        async move { vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await }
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
        async move { vote(&desk, 20, &[7], &grant(1, 1), Some(&[7])).await }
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
        async move { vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await }
    });
    while entered.try_recv().is_err() {
        tokio::task::yield_now().await;
    }
    for _ in 0..3 {
        let copy = vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(matches!(copy, Decision::Copy), "{copy:?}");
    }
    go.send(()).unwrap();
    assert!(matches!(first.await.unwrap(), Decision::Reply { .. }));
    // Its answer may be lost: asked again, the voter answers again, and
    // stores nothing more.
    let again = vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await;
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
/// came on it is lost, and the candidate asks again on another link. That
/// copy has its own answer, after the same write.
#[tokio::test(flavor = "current_thread")]
async fn a_copy_on_another_link_is_answered() {
    let (store, entered, go) = hook(false);
    let desk = Arc::new(Desk::new(7, Some(store.clone()), None));
    let ask = |link| {
        let desk = desk.clone();
        let vote = async move { vote_on(&desk, (10, link), &[7], &grant(1, 1), Some(&[7])).await };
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
    let d = vote(&desk, 10, &[7], &grant(1, 5), Some(&[7])).await;
    assert!(matches!(d, Decision::Failed(_)), "{d:?}");
    assert_eq!(desk.durable(), VoterDurable::default());

    let bytes = store.0.lock().unwrap().clone().unwrap();
    let stored: Stored = wire::from_cbor(&bytes).unwrap();
    let before = HoldVoter::new();
    let after = HoldVoter::from_durable(stored.durable());
    assert_eq!(after.durable().highest.epoch, 5);
    for (from, epoch) in (1..8).flat_map(|e| [(10, e), (20, e)]) {
        let request = grant(1, epoch);
        let granted = |v: &HoldVoter| {
            matches!(
                v.vote(from, &request, false).reply,
                HoldReply::Granted { .. }
            )
        };
        assert!(!granted(&after) || granted(&before), "{from} {epoch}");
    }
    // It refuses the others, names worker 10, and takes its release.
    let refused = |v: &HoldVoter| {
        !matches!(
            v.vote(20, &grant(1, 6), false).reply,
            HoldReply::Granted { .. }
        )
    };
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
        false,
    );
    assert_eq!(release.reply, HoldReply::Released { round });
    assert!(!refused(&HoldVoter::from_durable(release.store.unwrap())));
}

#[tokio::test(flavor = "current_thread")]
async fn a_voter_without_storage_answers_recovering() {
    let desk = Desk::new(7, None, None);
    let Decision::Reply { reply, pinned, .. } =
        vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await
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
    let kept = Arc::new(Kept::default());
    let desk = Desk::new(
        7,
        Some(kept.clone()),
        Some(Loaded {
            pinned: Some(vec![5, 7, 9]),
            ..Loaded::default()
        }),
    );
    // It stores that it refuses the other first set before it answers,
    // and once only (voter set, rule 7).
    for _ in 0..2 {
        let d = vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await;
        assert!(matches!(d, Decision::Voters(set) if set == vec![5, 7, 9]));
    }
    assert_eq!(kept.0.lock().unwrap().len(), 1);
}

/// A voter pinned to a first set names it to a move's `look` from a set
/// that does not contain it, as one of another lineage, and is ready for
/// one from its own set or a set grown from it.
#[test]
fn a_voter_pinned_to_a_first_set_names_it_to_a_move_of_another_lineage() {
    let pinned = Some(vec![5, 7, 9]);
    let loaded = Loaded {
        pinned: pinned.clone(),
        ..Loaded::default()
    };
    let desk = Desk::new(7, None, Some(loaded));
    let pinned = pinned.map(super::super::split::Elsewhere::First);
    assert_eq!(desk.looks_elsewhere(&[7]), pinned);
    assert_eq!(desk.looks_elsewhere(&[3, 7]), pinned);
    assert_eq!(desk.looks_elsewhere(&[5, 7, 9]), None);
    assert_eq!(desk.looks_elsewhere(&[3, 5, 7, 9]), None);
    assert_eq!(Desk::new(7, None, None).looks_elsewhere(&[7]), None);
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
        Ballot, Faults, MoveCertificate, MoveContext, MoveOf, MoveRequest, MoveSeal, Scheme,
        SealedState, Signer, worker_of_key,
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
    let of = MoveOf {
        instance: &instance,
        ballot,
        from: &from,
        to: &to,
    };
    let state = SealedState {
        highest: held,
        holder: Some(holder),
        ..SealedState::default()
    };
    let seal = MoveSeal::sign(of, 0, state, &key);
    let chain = vec![MoveCertificate {
        ballot,
        from: from.clone(),
        to: to.clone(),
        seals: vec![seal],
    }];
    let kept = Arc::new(Kept::default());
    let desk = Desk::new(7, Some(kept.clone()), None);
    // Its worker learned the set by name alone: the voter waits for the
    // moves, also after its worker starts again, cannot vote yet, and
    // says so to one that recovers.
    assert!(desk.learn(&os(), to.clone(), from.clone()).await);
    assert_eq!((desk.pinned(), desk.named_pin()), (None, None));
    let d = vote(&desk, 10, &to, &grant(1, 1), Some(&to)).await;
    assert!(matches!(d, Decision::NotYet), "{d:?}");
    let asked = desk.answer_recovery(&os(), 9, 2, &to).await;
    let answer = asked.unwrap().unwrap();
    assert_eq!((&answer.set, &answer.awaits), (&to, &from));
    let stored: Stored = wire::from_cbor(kept.0.lock().unwrap().last().unwrap()).unwrap();
    let desk = Desk::new(7, Some(kept), stored.loaded());
    assert_eq!(desk.awaits(), Some((to.clone(), from.clone())));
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
    assert_eq!(desk.awaits(), None);
    assert_eq!(desk.named_pin(), Some((to.clone(), from.clone())));
    // It is ready for a move from a set its moves passed through, and
    // names them to one of another lineage.
    use super::super::split::Elsewhere;
    assert_eq!(desk.looks_elsewhere(&from), None);
    assert_eq!(desk.looks_elsewhere(&to), None);
    let other = desk.looks_elsewhere(&[7]);
    assert_eq!(other, Some(Elsewhere::Moved(chain.clone())));
    // A request for the old set gets the moves.
    let d = vote(&desk, 10, &from, &grant(1, 5), None).await;
    assert!(matches!(&d, Decision::Moved(c) if *c == chain), "{d:?}");
    // One for the new set is voted on, though the worker catches up.
    let d = vote(&desk, 10, &to, &grant(1, 5), None).await;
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
    assert!(desk.learn(&os(), vec![5, 7, 9], Vec::new()).await);
    for agreed in [None, Some(&[5, 7, 9][..])] {
        let d = vote(&desk, 10, &[5, 7, 9], &grant(1, 1), agreed).await;
        assert!(matches!(d, Decision::NotYet), "{d:?}");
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
    assert_eq!(again.named(), named);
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
    let d = vote(&other, 10, &[5, 7, 9], &grant(1, 4), Some(&[5, 7, 9])).await;
    assert!(matches!(d, Decision::Reply { .. }), "{d:?}");
    let answer = other
        .answer_recovery(&os(), 7, 3, &[5, 7, 9])
        .await
        .unwrap()
        .unwrap();
    let stored: Stored = wire::from_cbor(kept.0.lock().unwrap().last().unwrap()).unwrap();
    assert_eq!(stored.recovered, [(7, 3)]);
    assert_eq!(answer.recorded, [(7, 3)]);
    assert_eq!(other.recorded(), [(7, 3)]);
    // Only a voter of the set had votes to lose: of another worker's
    // recovery the voter keeps nothing.
    let asked = other.answer_recovery(&os(), 30, 1, &[5, 7, 9]).await;
    assert_eq!(asked.unwrap().unwrap().recorded, [(7, 3)]);
    assert_eq!(answer.set, [5, 7, 9]);
    assert_eq!(answer.durable.highest.epoch, 4);

    let lost = Desk::new(7, Some(Arc::new(Kept::default())), None);
    lost.lose();
    // It knows nothing yet, and says so.
    let unknown = lost
        .answer_recovery(&os(), 9, 2, &[5, 7, 9])
        .await
        .unwrap()
        .unwrap();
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
    let d = vote(&lost, 11, &[5, 7, 9], &grant(1, 4), None).await;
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
    let d = vote(&lost, 11, &[5, 7, 9], &grant(1, 5), None).await;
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

/// A voter not pinned yet cannot vote while its worker catches up: it
/// answers nothing, and the runtime keeps the request for later.
#[tokio::test(flavor = "current_thread")]
async fn a_voter_cannot_vote_yet_while_its_worker_catches_up() {
    let desk = Desk::new(7, Some(Arc::new(Kept::default())), None);
    let d = vote(&desk, 10, &[7], &grant(1, 1), None).await;
    assert!(matches!(d, Decision::NotYet), "{d:?}");
    assert_eq!(desk.durable(), VoterDurable::default());
}

#[tokio::test(flavor = "current_thread")]
async fn an_unpinned_voter_votes_only_for_the_set_placement_gives() {
    let desk = Desk::new(7, Some(Arc::new(Kept::default())), None);
    let agreed = [5, 7, 9];
    let d = vote(&desk, 10, &[7], &grant(1, 1), Some(&agreed)).await;
    assert!(matches!(d, Decision::Disagree(_)), "{d:?}");
    assert_eq!(desk.pinned(), None);
    let d = vote(&desk, 10, &agreed, &grant(1, 1), Some(&agreed)).await;
    assert!(
        matches!(&d, Decision::Reply { pinned: Some(p), .. } if *p == agreed),
        "{d:?}"
    );
    assert_eq!(desk.pinned(), Some(agreed.to_vec()));
}

/// A voter that is not pinned, whose worker held the hold on a set or was
/// shown a certificate of it, stands on that set as on a pin, whatever
/// placement gives: it names it to a request for another first set, and
/// stores, once, that it refused that one; it grants the set itself.
#[tokio::test(flavor = "current_thread")]
async fn an_unpinned_voter_stands_on_the_set_its_worker_held_on() {
    let kept = Arc::new(Kept::default());
    let desk = Desk::new(7, Some(kept.clone()), None);
    let (held, placed) = ([3, 7, 9], [5, 7, 9]);
    desk.shown(&held);
    for _ in 0..2 {
        let d = vote(&desk, 10, &placed, &grant(1, 1), Some(&placed)).await;
        assert!(matches!(&d, Decision::Voters(set) if *set == held), "{d:?}");
    }
    assert_eq!(kept.0.lock().unwrap().len(), 1);
    assert!(desk.refuses(&placed));
    assert_eq!(desk.pinned(), None);
    let d = vote(&desk, 10, &held, &grant(1, 1), Some(&placed)).await;
    assert!(
        matches!(&d, Decision::Reply { pinned: Some(p), .. } if *p == held),
        "{d:?}"
    );
    assert_eq!(desk.pinned(), Some(held.to_vec()));
}

/// A voter pinned to a first set that is not in use, whose worker knows
/// another first set in use, stands on that one: to a request for its own
/// set it names the set in use, and stores nothing, since its worker keeps
/// what it knows in memory alone. Knowing none, it grants its pin again,
/// also once it was shown a certificate of another set: that set may have
/// grown since, into its own.
#[tokio::test(flavor = "current_thread")]
async fn a_voter_pinned_to_a_set_not_in_use_names_the_set_in_use() {
    let kept = Arc::new(Kept::default());
    let desk = Desk::new(7, Some(kept.clone()), None);
    let (pin, in_use) = ([5, 7, 9], [3]);
    let d = vote(&desk, 10, &pin, &grant(1, 1), Some(&pin)).await;
    assert!(
        matches!(&d, Decision::Reply { pinned: Some(p), .. } if *p == pin),
        "{d:?}"
    );
    let stored = kept.0.lock().unwrap().len();
    desk.in_use(Some(in_use.to_vec()));
    let d = vote(&desk, 10, &pin, &grant(2, 2), Some(&pin)).await;
    assert!(
        matches!(&d, Decision::Voters(set) if *set == in_use),
        "{d:?}"
    );
    assert_eq!(kept.0.lock().unwrap().len(), stored);
    assert!(!desk.refuses(&pin));
    desk.in_use(None);
    desk.shown(&in_use);
    let d = vote(&desk, 10, &pin, &grant(2, 2), Some(&pin)).await;
    assert!(matches!(&d, Decision::Reply { .. }), "{d:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_voter_pinned_as_its_worker_caught_up_names_that_set() {
    let store = Arc::new(Kept::default());
    let desk = Desk::new(7, Some(store.clone()), None);
    assert!(desk.learn(&os(), vec![1], Vec::new()).await);
    let stored: Stored = wire::from_cbor(&store.0.lock().unwrap()[0]).unwrap();
    assert_eq!(stored.voters, Some(vec![1]));
    // A voter set the worker learned is a pin: placement no longer
    // counts, and a later pin changes nothing.
    let d = vote(&desk, 10, &[7], &grant(1, 1), Some(&[7])).await;
    assert!(
        matches!(&d, Decision::Voters(set) if *set == vec![1]),
        "{d:?}"
    );
    assert!(desk.learn(&os(), vec![7], Vec::new()).await);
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
    let mut voter = HoldVoter::from_durable(d.clone());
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

/// A request that comes while the drop of the voter's pin is stored is
/// decided in its turn, after the drop. What the voter's worker heard, and
/// placement, are read then, as of a voter not pinned, which is kept from
/// voting while its worker hears the others again, so it answers nothing yet.
/// Read before, as of the pinned voter, they would give the set asked,
/// which the voter would grant once not pinned (voter set, rule 7).
#[tokio::test(flavor = "current_thread")]
async fn a_request_that_comes_during_a_drop_is_decided_after_it() {
    let (store, entered, go) = hook(false);
    let pinned = Some(vec![7, 8, 9]);
    let loaded = Loaded {
        pinned,
        ..Loaded::default()
    };
    let desk = Arc::new(Desk::new(7, Some(store.clone()), Some(loaded)));
    let dropped = tokio::spawn({
        let desk = desk.clone();
        async move { desk.drop_pin(&os(), &[7, 8, 9]).await.unwrap() }
    });
    while entered.try_recv().is_err() {
        tokio::task::yield_now().await;
    }
    // Not pinned, the worker hearing the others again keeps the voter from
    // voting; pinned, nothing does.
    let asked = vec![5, 7, 9];
    let request = tokio::spawn({
        let (desk, asked) = (desk.clone(), asked.clone());
        async move {
            let proves = |_: &[WorkerId], _: &[MoveCertificate]| false;
            let agreed = |unpinned: bool| (!unpinned).then(|| asked.clone());
            let request = grant(1, 9);
            (desk.vote(&os(), (10, 1), &asked, &request, agreed, proves, |_| true)).await
        }
    });
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    // The drop's write goes, and a grant's would, so that a voter that
    // grants answers rather than waits.
    go.send(()).unwrap();
    go.send(()).unwrap();
    assert!(dropped.await.unwrap());
    let d = request.await.unwrap();
    assert!(matches!(d, Decision::NotYet), "{d:?}");
    assert_eq!(desk.pinned(), None);
}

/// A voter not pinned that refuses a first set beside the one in use it
/// stands on dropped no pin, so its worker does not hear the others again
/// at each start. A voter that dropped its pin did, and its stored state
/// says so (voter set, rule 7).
#[tokio::test(flavor = "current_thread")]
async fn a_voter_that_only_refused_a_set_dropped_no_pin() {
    let kept = Arc::new(Kept::default());
    let stored = || -> Stored { wire::from_cbor(kept.0.lock().unwrap().last().unwrap()).unwrap() };
    let desk = Desk::new(7, Some(kept.clone()), None);
    desk.in_use(Some(vec![5, 7, 9]));
    let d = vote(&desk, 10, &[7, 8, 9], &grant(1, 1), Some(&[7, 8, 9])).await;
    assert!(
        matches!(&d, Decision::Voters(set) if *set == vec![5, 7, 9]),
        "{d:?}"
    );
    assert!(desk.refuses(&[7, 8, 9]) && !desk.dropped());
    assert!(!Desk::new(7, None, stored().loaded()).dropped());
    let loaded = Loaded {
        pinned: Some(vec![7, 8, 9]),
        ..Loaded::default()
    };
    let desk = Desk::new(7, Some(kept.clone()), Some(loaded));
    assert!(desk.drop_pin(&os(), &[7, 8, 9]).await.unwrap());
    assert!(desk.refuses(&[7, 8, 9]) && desk.dropped());
    assert!(Desk::new(7, None, stored().loaded()).dropped());
}
