use std::collections::BTreeMap;

use super::*;

mod losses;

/// A cheap signature scheme for tests: a key names its worker in its first
/// 8 bytes, and a signature is a keyed hash of the message. Nothing here
/// forges another worker's signature, so it stands in for Ed25519.
struct TestScheme;

impl SignatureScheme for TestScheme {
    fn name(&self) -> &'static str {
        "test"
    }

    fn verify(&self, key: &VoterKey, message: &[u8], signature: &Signature) -> bool {
        *signature == test_signature(key, message)
    }

    fn owner(&self, key: &VoterKey) -> WorkerId {
        u64::from_be_bytes(key[..8].try_into().unwrap())
    }
}

static TEST: TestScheme = TestScheme;

fn scheme() -> Scheme {
    Scheme::new(&TEST)
}

fn test_signature(key: &VoterKey, message: &[u8]) -> Signature {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(message);
    let mut out = [0u8; 64];
    h.finalize_xof().fill(&mut out);
    out
}

/// The test key of worker `w`.
struct Key(WorkerId);

impl Key {
    fn bytes(&self) -> VoterKey {
        let mut k = [0u8; 32];
        k[..8].copy_from_slice(&self.0.to_be_bytes());
        k[8] = 0xa5;
        k
    }
}

impl Signer for Key {
    fn key(&self) -> VoterKey {
        self.bytes()
    }

    fn sign(&self, message: &[u8]) -> Signature {
        test_signature(&self.bytes(), message)
    }
}

/// `reply`, signed by voter `voter`, to candidate `to`.
fn sign(voter: WorkerId, to: WorkerId, reply: HoldReply) -> SignedReply {
    SignedReply::sign(reply, to, &Instance::default(), 0, &Key(voter))
}

fn lifetime(worker: WorkerId) -> Holder {
    Holder {
        worker,
        incarnation: 1,
    }
}

fn config() -> HoldConfig {
    HoldConfig::new([1, 2, 3])
        .unwrap()
        .with_scheme(scheme())
        .with_step(2)
        .with_retry(3)
        .with_resend(2)
        .with_attempt(6)
        .with_confirm(3, 10)
        .unwrap()
}

/// Three voters (1, 2, 3) and some candidates. Every message is delivered
/// at once, except to and from voters that are down.
struct World {
    voters: BTreeMap<WorkerId, HoldVoter>,
    down: BTreeSet<WorkerId>,
    cands: BTreeMap<WorkerId, HoldCandidate>,
    events: Vec<(WorkerId, HoldEvent)>,
}

impl World {
    fn new(cands: &[(WorkerId, u32)]) -> Self {
        Self {
            voters: [1, 2, 3]
                .into_iter()
                .map(|v| (v, HoldVoter::new()))
                .collect(),
            down: BTreeSet::new(),
            cands: cands
                .iter()
                .map(|&(id, rank)| (id, HoldCandidate::new(id, 1, config(), rank)))
                .collect(),
            events: Vec::new(),
        }
    }

    /// Delivers everything `from` asked for, and what follows from it.
    fn run(&mut self, from: WorkerId, out: Vec<Output>) {
        let mut queue: Vec<(WorkerId, Output)> = out.into_iter().map(|o| (from, o)).collect();
        while !queue.is_empty() {
            let (from, o) = queue.remove(0);
            let (by, next) = match o {
                Output::Request(v, req) => {
                    if self.down.contains(&v) {
                        continue;
                    }
                    let reply = self.voters.get_mut(&v).unwrap().handle(from, &req);
                    match self.cands.get_mut(&from) {
                        Some(c) => (from, c.handle(v, sign(v, from, reply))),
                        None => continue,
                    }
                }
                Output::Peer(to, msg) => match self.cands.get_mut(&to) {
                    Some(c) => (to, c.handle_peer(from, msg)),
                    None => continue,
                },
                Output::Event(e) => {
                    self.events.push((from, e));
                    continue;
                }
            };
            queue.extend(next.into_iter().map(|o| (by, o)));
        }
    }

    fn tick(&mut self, id: WorkerId) {
        let out = self.cands.get_mut(&id).unwrap().tick();
        self.run(id, out);
    }

    /// `n` rounds: every candidate ticks once per round.
    fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            let ids: Vec<_> = self.cands.keys().copied().collect();
            for id in ids {
                self.tick(id);
            }
        }
    }

    fn holders(&self) -> Vec<(WorkerId, Stamp)> {
        self.cands
            .iter()
            .filter_map(|(&id, c)| Some((id, c.holding()?)))
            .collect()
    }

    fn take_events(&mut self) -> Vec<(WorkerId, HoldEvent)> {
        std::mem::take(&mut self.events)
    }

    fn stopped(&mut self) -> Vec<(WorkerId, StopReason)> {
        self.take_events()
            .into_iter()
            .filter_map(|(id, e)| match e {
                HoldEvent::Stopped { reason, .. } => Some((id, reason)),
                _ => None,
            })
            .collect()
    }

    /// Tells every voter membership's verdict on `member`.
    fn verdict(&mut self, member: WorkerId, verdict: Verdict) {
        for v in self.voters.values_mut() {
            v.verdict(member, verdict);
        }
    }
}

fn r(seq: u64) -> RoundId {
    RoundId {
        incarnation: 1,
        seq,
    }
}

fn token(epoch: u64) -> Stamp {
    Stamp { epoch, sequence: 0 }
}

fn grant(seq: u64, epoch: u64) -> HoldRequest {
    HoldRequest::Grant {
        round: r(seq),
        token: token(epoch),
        version: 0,
    }
}

fn pre_vote(seq: u64) -> HoldRequest {
    HoldRequest::PreVote {
        round: r(seq),
        version: 0,
    }
}

fn refusal(reply: &HoldReply) -> Option<Refusal> {
    match reply {
        HoldReply::PreVote { refusal, .. } => *refusal,
        HoldReply::Refused { refusal, .. } => Some(*refusal),
        _ => None,
    }
}

#[test]
fn config_checks_the_round_counts() {
    assert_eq!(
        HoldConfig::new(Vec::<WorkerId>::new()),
        Err(Error::NoVoters)
    );
    let c = HoldConfig::new([3, 1, 2, 1]).unwrap();
    assert_eq!(c.voters(), &[1, 2, 3]);
    assert_eq!(c.quorum(), 2);
    for (every, stop) in [(0, 5), (5, 5), (6, 5)] {
        assert!(matches!(
            c.clone().with_confirm(every, stop),
            Err(Error::HoldRounds { .. })
        ));
    }
    assert!(c.clone().with_confirm(0, 0).is_ok());
    assert!(c.clone().with_confirm(4, 0).is_ok());
    assert_eq!(c.with_resend(0).resend(), 1);
}

#[test]
fn succession_ranks_every_member_the_same_way() {
    let salt = GroupSalt::derive(b"test");
    let view = View::new(1, [10, 20, 30, 40]);
    let order = succession(&salt, &view, b"leader");
    assert_eq!(order.len(), 4);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![10, 20, 30, 40]);
    assert_eq!(order, succession(&salt, &view, b"leader"));
    assert_ne!(
        (0..8)
            .map(|i| succession(&salt, &view, &[i])[0])
            .collect::<BTreeSet<_>>()
            .len(),
        1,
        "different holds prefer different members"
    );
}

#[test]
fn a_candidate_waits_its_rank_in_rounds() {
    let mut c = HoldCandidate::new(7, 1, config(), 2);
    for _ in 0..4 {
        assert!(c.tick().is_empty());
    }
    let out = c.tick();
    assert_eq!(out.len(), 3);
    assert!(
        out.iter()
            .all(|o| matches!(o, Output::Request(_, HoldRequest::PreVote { .. })))
    );
}

#[test]
fn the_preferred_candidate_wins_without_a_race() {
    let mut w = World::new(&[(10, 0), (20, 1), (30, 2)]);
    w.rounds(12);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    let acquired = w
        .take_events()
        .into_iter()
        .filter(|(_, e)| matches!(e, HoldEvent::Acquired { .. }))
        .count();
    assert_eq!(acquired, 1);
}

#[test]
fn the_next_epoch_follows_any_stored_token() {
    assert_eq!(next_token(Stamp::default()), token(1));
    // Voter state of the earlier form, with sequences: the next token is
    // the next epoch, newer than any of them.
    let old = Stamp {
        epoch: 3,
        sequence: 7,
    };
    assert_eq!(next_token(old), token(4));
    assert!(next_token(old) > old);
    let mut w = World::new(&[(10, 0)]);
    for v in w.voters.values_mut() {
        v.stored(VoterDurable {
            highest: old,
            holder: Some(Holder {
                worker: 99,
                incarnation: 1,
            }),
            released: true,
            ..VoterDurable::default()
        });
    }
    w.rounds(3);
    assert_eq!(w.holders(), vec![(10, token(4))]);
}

#[test]
fn a_holder_keeps_the_hold_until_it_lets_go_or_is_declared_dead() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.rounds(3);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    // However many rounds pass, with confirms, the voters keep it for 10.
    w.rounds(200);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    assert!(w.stopped().is_empty());
    // 10 goes quiet; 20 is refused while the voters think 10 alive.
    let quiet = w.cands.remove(&10).unwrap();
    w.rounds(50);
    assert_eq!(w.holders(), vec![]);
    assert_eq!(w.voters[&1].holding().map(|h| h.worker), Some(10));
    // Membership declares 10 dead: 20 takes a newer epoch.
    w.verdict(10, Verdict::Dead);
    w.rounds(10);
    assert_eq!(w.holders(), vec![(20, token(2))]);
    // 10 comes back from a pause, still holding epoch 1 in its own eyes;
    // its next confirm finds a majority on epoch 2, and it stops.
    w.cands.insert(10, quiet);
    w.take_events();
    w.rounds(4);
    assert_eq!(w.stopped(), vec![(10, StopReason::Superseded)]);
    assert_eq!(w.holders(), vec![(20, token(2))]);
}

#[test]
fn a_holder_cut_off_from_the_voters_stops_after_its_rounds() {
    let mut w = World::new(&[(10, 0)]);
    // It acquires within its first round.
    w.rounds(1);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    w.take_events();
    w.down.extend([1, 2, 3]);
    // Ten rounds without a confirm: it still holds.
    w.rounds(10);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    w.rounds(1);
    assert_eq!(w.holders(), vec![]);
    assert_eq!(w.stopped(), vec![(10, StopReason::Unconfirmed)]);
}

#[test]
fn a_voter_grants_another_only_after_release_death_or_a_new_lifetime() {
    let mut v = HoldVoter::new();
    assert!(matches!(
        v.handle(10, &grant(1, 1)),
        HoldReply::Granted { .. }
    ));
    assert_eq!(
        refusal(&v.handle(20, &grant(2, 2))),
        Some(Refusal::Held { holder: 10 })
    );
    // A suspicion is not a verdict.
    v.verdict(10, Verdict::Suspect);
    assert_eq!(
        refusal(&v.handle(20, &grant(2, 2))),
        Some(Refusal::Held { holder: 10 })
    );
    // 10's worker runs a new lifetime: the old one's grant is over.
    let mut w = v.clone();
    w.lifetime(10, 2);
    assert!(matches!(
        w.handle(20, &grant(2, 2)),
        HoldReply::Granted { .. }
    ));
    // Declared dead: the same. A token not newer is still refused.
    v.verdict(10, Verdict::Dead);
    assert_eq!(refusal(&v.handle(20, &grant(2, 1))), Some(Refusal::Stale));
    assert!(matches!(
        v.handle(20, &grant(2, 2)),
        HoldReply::Granted { .. }
    ));
    let d = v.durable();
    assert_eq!(d.highest, token(2));
    assert_eq!(d.holder.map(|h| h.worker), Some(20));
    // The old holder can no longer confirm or release.
    let confirm = HoldRequest::Confirm {
        round: r(3),
        token: token(1),
        version: 0,
    };
    assert_eq!(refusal(&v.handle(10, &confirm)), Some(Refusal::Superseded));
    // Back from the dead, it is refused while 20 holds.
    v.verdict(10, Verdict::Alive);
    assert_eq!(
        refusal(&v.handle(10, &grant(4, 3))),
        Some(Refusal::Held { holder: 20 })
    );
    // The holder itself may ask again, for a newer epoch.
    assert!(matches!(
        v.handle(20, &grant(5, 3)),
        HoldReply::Granted { .. }
    ));
}

#[test]
fn a_vote_changes_nothing_until_it_is_stored() {
    let mut v = HoldVoter::new();
    let before = v.clone();
    let vote = v.vote(10, &grant(1, 1));
    assert_eq!(v, before, "deciding changed the voter");
    assert!(matches!(vote.reply, HoldReply::Granted { .. }));
    let stored = vote.store.expect("a grant is stored");
    // The write failed: the voter keeps its old state, and a copy of the
    // request is decided from it, needing the same write again.
    assert_eq!(v.vote(10, &grant(1, 1)).store, Some(stored));
    // A rival's request meanwhile is decided from the old state too, but
    // it is never answered from a state that was not stored.
    assert!(v.vote(20, &grant(1, 2)).store.is_some());
    v.stored(stored);
    assert_eq!(
        refusal(&v.vote(20, &grant(1, 2)).reply),
        Some(Refusal::Held { holder: 10 })
    );
    // A copy of the grant now changes nothing: it needs no write.
    let again = v.vote(10, &grant(1, 1));
    assert!(matches!(again.reply, HoldReply::Granted { .. }));
    assert_eq!(again.store, None);
}

#[test]
fn a_pre_vote_records_nothing() {
    let mut v = HoldVoter::new();
    v.handle(
        10,
        &HoldRequest::Grant {
            round: r(1),
            token: token(4),
            version: 3,
        },
    );
    for (from, version) in [(10, 3), (20, 3), (20, 1), (20, 9)] {
        let vote = v.vote(
            from,
            &HoldRequest::PreVote {
                round: r(9),
                version,
            },
        );
        assert_eq!(vote.store, None);
        assert!(matches!(vote.reply, HoldReply::PreVote { highest, .. } if highest == token(4)));
    }
    // And the answers say what a grant would get.
    let answer = |v: &HoldVoter, from| {
        refusal(
            &v.vote(
                from,
                &HoldRequest::PreVote {
                    round: r(9),
                    version: 3,
                },
            )
            .reply,
        )
    };
    assert_eq!(answer(&v, 20), Some(Refusal::Held { holder: 10 }));
    assert_eq!(answer(&v, 10), None);
    v.verdict(10, Verdict::Dead);
    assert_eq!(answer(&v, 20), None);
}

#[test]
fn a_restarted_voter_goes_on_at_once() {
    let mut v = HoldVoter::new();
    v.handle(10, &grant(1, 1));
    v.handle(
        10,
        &HoldRequest::Release {
            round: r(2),
            token: token(1),
            successor: None,
            version: 0,
        },
    );
    // The process restarts with only the durable state, and grants at once.
    let mut v = HoldVoter::from_durable(v.durable());
    assert!(matches!(
        v.handle(20, &grant(3, 2)),
        HoldReply::Granted { .. }
    ));
    // Without a verdict, the holder of record is still alive to it.
    let mut v = HoldVoter::from_durable(v.durable());
    assert_eq!(
        refusal(&v.handle(30, &grant(4, 3))),
        Some(Refusal::Held { holder: 20 })
    );
}

#[test]
fn a_voter_without_state_answers_recovering() {
    assert_eq!(
        refusal(&recovering(&pre_vote(1))),
        Some(Refusal::Recovering)
    );
    assert!(matches!(
        recovering(&grant(1, 1)),
        HoldReply::Refused {
            refusal: Refusal::Recovering,
            highest,
            ..
        } if highest == Stamp::default()
    ));
}

#[test]
fn a_voter_refuses_a_candidate_whose_state_is_behind() {
    let mut v = HoldVoter::new();
    v.handle(
        10,
        &HoldRequest::Grant {
            round: r(1),
            token: token(1),
            version: 5,
        },
    );
    v.handle(
        10,
        &HoldRequest::Release {
            round: r(2),
            token: token(1),
            successor: None,
            version: 0,
        },
    );
    assert_eq!(v.durable().version, 5);
    let behind = Some(Refusal::Behind { version: 5 });
    let ask = |version| HoldRequest::Grant {
        round: r(3),
        token: token(2),
        version,
    };
    assert_eq!(
        refusal(&v.handle(
            20,
            &HoldRequest::PreVote {
                round: r(3),
                version: 4
            }
        )),
        behind
    );
    assert_eq!(refusal(&v.handle(20, &ask(4))), behind);
    v.stored(v.observe_version(8).unwrap());
    assert_eq!(v.observe_version(8), None);
    assert_eq!(
        refusal(&v.handle(20, &ask(5))),
        Some(Refusal::Behind { version: 8 })
    );
    assert!(matches!(v.handle(20, &ask(8)), HoldReply::Granted { .. }));
}

#[test]
fn a_behind_candidate_never_acquires() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.cands.get_mut(&10).unwrap().set_version(4);
    w.rounds(3);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    let out = w.cands.get_mut(&10).unwrap().release();
    w.run(10, out);
    w.cands.remove(&10);
    w.rounds(100);
    assert!(w.holders().is_empty());
    w.cands.get_mut(&20).unwrap().set_version(4);
    w.rounds(20);
    assert_eq!(w.holders(), vec![(20, token(2))]);
}

#[test]
fn epochs_grow_from_grant_to_grant() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    let mut tokens = Vec::new();
    for i in 0..6 {
        w.rounds(20);
        let holders = w.holders();
        assert_eq!(holders.len(), 1, "round {i}");
        let (who, t) = holders[0];
        tokens.push(t);
        let out = w.cands.get_mut(&who).unwrap().release();
        w.run(who, out);
    }
    assert!(tokens.windows(2).all(|p| p[0] < p[1]), "{tokens:?}");
    assert!(tokens.iter().all(|t| t.sequence == 0));
}

#[test]
fn release_lets_the_next_candidate_in_at_once() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.rounds(3);
    assert_eq!(w.holders()[0].0, 10);
    let out = w.cands.get_mut(&10).unwrap().release();
    assert!(w.cands[&10].holding().is_none(), "stops before asking");
    w.run(10, out);
    w.cands.remove(&10);
    // 20 asks at its next attempt; no voter waits for anything.
    w.rounds(8);
    assert_eq!(w.holders()[0].0, 20);
}

#[test]
fn a_release_runs_until_a_quorum_took_it_or_cannot() {
    let mut w = World::new(&[(10, 0)]);
    w.rounds(3);
    assert_eq!(w.holders()[0].0, 10);
    // Voters 2 and 3 are cut off: only voter 1 takes the release.
    w.down.extend([2, 3]);
    let out = w.cands.get_mut(&10).unwrap().release();
    w.run(10, out);
    w.rounds(50);
    assert!(w.cands[&10].is_releasing(), "a release has no deadline");
    // One voter gone: the release can still finish once voter 2 is back.
    let c = w.cands.get_mut(&10).unwrap();
    assert!(c.voters_gone(&BTreeSet::from([3])).is_empty());
    assert!(c.is_releasing());
    // Two gone, voter 1 having taken it: no quorum can.
    let out = c.voters_gone(&BTreeSet::from([2, 3]));
    w.run(10, out);
    assert!(w.cands[&10].is_idle(), "it ends unfinished");
    assert!(
        !w.take_events()
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::Released { .. })),
        "and does not report a release"
    );
}

#[test]
fn a_planned_handover_has_no_gap() {
    let mut w = World::new(&[(10, 0), (20, 1), (30, 2)]);
    w.rounds(3);
    let (_, old) = w.holders()[0];
    w.take_events();
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    assert!(w.cands[&10].holding().is_none(), "the holder stops first");
    let mut v = w.voters[&1].clone();
    w.run(10, out);
    let events = w.take_events();
    assert!(events.contains(&(
        10,
        HoldEvent::Stopped {
            token: old,
            reason: StopReason::HandingOver {
                successor: lifetime(30)
            }
        }
    )));
    let next = next_token(old);
    let handed = events
        .iter()
        .find_map(|(id, e)| match e {
            HoldEvent::HandedOver {
                token,
                successor,
                certificate,
            } if *id == 10 => Some((*token, *successor, certificate.clone())),
            _ => None,
        })
        .expect("handed over");
    assert_eq!((handed.0, handed.1), (old, lifetime(30)));
    // The successor holds the next epoch at once, under the certificate
    // the former holder gathered, with no attempt of its own.
    assert_eq!(w.holders(), vec![(30, next)]);
    let acquired = events
        .iter()
        .find_map(|(id, e)| match e {
            HoldEvent::Acquired { token, certificate } if *id == 30 => {
                Some((*token, certificate.clone()))
            }
            _ => None,
        })
        .expect("the successor acquired");
    assert_eq!(acquired, (next, handed.2.clone()));
    assert_eq!(w.cands[&30].certificate(), Some(&handed.2));
    assert!(
        handed
            .2
            .verify_by_worker(&Instance::default(), &[1, 2, 3], Faults::Crash, scheme())
            .is_ok()
    );
    assert!(
        !events
            .iter()
            .any(|(id, e)| *id == 30 && matches!(e, HoldEvent::Stopped { .. }))
    );
    // A voter that takes the handover grants the next epoch to the
    // successor, and refuses others while the successor lives.
    let handover = HoldRequest::Release {
        round: r(50),
        token: old,
        successor: Some(lifetime(30)),
        version: 0,
    };
    assert_eq!(
        v.handle(10, &handover),
        HoldReply::Granted {
            round: r(50),
            token: next,
            holder: lifetime(30)
        }
    );
    // A copy of the request gets the same vote again.
    assert!(matches!(
        v.vote(10, &handover),
        Vote {
            reply: HoldReply::Granted { token, holder, .. },
            store: None,
        } if token == next && holder == lifetime(30)
    ));
    assert_eq!(
        refusal(&v.handle(20, &pre_vote(1))),
        Some(Refusal::Held { holder: 30 })
    );
    v.verdict(30, Verdict::Dead);
    assert_eq!(refusal(&v.handle(20, &pre_vote(1))), None);
}

#[test]
fn a_handover_to_a_lifetime_that_is_over_is_a_release() {
    let mut v = HoldVoter::new();
    v.handle(10, &grant(1, 1));
    v.verdict(30, Verdict::Dead);
    let handover = HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: Some(lifetime(30)),
        version: 0,
    };
    assert!(matches!(
        v.handle(10, &handover),
        HoldReply::Released { .. }
    ));
    assert_eq!(v.holding(), None);
    assert_eq!(v.durable().highest, token(1));
    // So is one to a lifetime that the voter knows has been replaced.
    let mut v = HoldVoter::new();
    v.handle(10, &grant(1, 1));
    v.lifetime(30, 2);
    assert!(matches!(
        v.handle(10, &handover),
        HoldReply::Released { .. }
    ));
    // A member that never held the token cannot hand it over.
    let mut v = HoldVoter::new();
    v.handle(10, &grant(1, 1));
    assert_eq!(refusal(&v.handle(20, &handover)), Some(Refusal::Superseded));
}

#[test]
fn a_handover_without_a_quorum_becomes_a_release_and_the_successor_asks() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.rounds(3);
    let (_, old) = w.holders()[0];
    w.take_events();
    // Voter 2 knows 20 is gone in this lifetime, voter 3 is down: only
    // voter 1 grants the next epoch to 20.
    w.voters.get_mut(&2).unwrap().lifetime(20, 9);
    w.down.insert(3);
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(20));
    w.run(10, out);
    for _ in 0..12 {
        w.tick(10);
    }
    let events = w.take_events();
    assert!(events.contains(&(
        10,
        HoldEvent::NotHandedOver {
            token: old,
            successor: lifetime(20)
        }
    )));
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::HandedOver { .. }))
    );
    // Told to ask, 20 is granted a newer epoch once voter 3 is back.
    w.voters.get_mut(&2).unwrap().lifetime(20, 1);
    w.down.clear();
    w.cands.remove(&10);
    w.rounds(10);
    assert_eq!(w.holders()[0].0, 20);
    assert!(w.holders()[0].1 > old);
}

#[test]
fn a_contender_keeps_its_epoch_for_the_handover_it_asks_for() {
    // 10 holds epoch 1; 30, ranked first, came back.
    let mut w = World::new(&[(10, 1)]);
    w.rounds(5);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    w.cands.insert(30, HoldCandidate::new(30, 1, config(), 0));
    // Two voters answered its pre-vote before they heard 10 was back, and
    // it asks for epoch 2: the one 10 would hand over.
    let out = w.cands.get_mut(&30).unwrap().tick();
    let mut grants = Vec::new();
    for o in out {
        if let Output::Request(v, HoldRequest::PreVote { round, .. }) = o
            && v != 3
        {
            let reply = HoldReply::PreVote {
                round,
                refusal: None,
                highest: token(1),
            };
            grants.extend(w.cands.get_mut(&30).unwrap().handle(v, sign(v, 30, reply)));
        }
    }
    assert!(
        grants
            .iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::Grant { token: t, .. }) if *t == token(2))),
        "{grants:?}"
    );
    // The voters refuse the grant, held by 10; 30 tells 10 it is back, and
    // 10 hands it the next epoch, which 30 does not release under it.
    w.take_events();
    w.run(30, grants);
    for _ in 0..config().attempt {
        w.tick(30);
        w.tick(10);
    }
    assert_eq!(w.holders(), vec![(30, token(2))]);
    assert!(
        !w.stopped().iter().any(|(id, _)| *id == 30),
        "30 keeps the hold"
    );
}

#[test]
fn a_contender_that_gives_up_releases_the_epoch_it_kept() {
    // 10, ranked first, holds epoch 1, and will not hand it to 30.
    let mut w = World::new(&[(10, 0)]);
    w.rounds(5);
    w.cands.insert(30, HoldCandidate::new(30, 1, config(), 5));
    let out = loop {
        let out = w.cands.get_mut(&30).unwrap().tick();
        if !out.is_empty() {
            break out;
        }
    };
    let mut grants = Vec::new();
    for o in out {
        if let Output::Request(v, HoldRequest::PreVote { round, .. }) = o
            && v != 3
        {
            let reply = HoldReply::PreVote {
                round,
                refusal: None,
                highest: token(1),
            };
            grants.extend(w.cands.get_mut(&30).unwrap().handle(v, sign(v, 30, reply)));
        }
    }
    w.run(30, grants);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    assert!(w.cands[&30].is_idle());
    // No longer wanting the hold, it releases the epoch it asked for.
    let out = w.cands.get_mut(&30).unwrap().abandon();
    assert!(
        out.iter().any(|o| matches!(
            o,
            Output::Request(_, HoldRequest::Release { token: t, successor: None, .. }) if *t == token(2)
        )),
        "{out:?}"
    );
    w.run(30, out);
    assert!(w.cands[&30].is_idle());
    assert!(w.cands.get_mut(&30).unwrap().abandon().is_empty());
}

#[test]
fn a_successor_told_of_its_handover_before_the_take_over_claims_it() {
    let mut w = World::new(&[(10, 1)]);
    w.rounds(5);
    let (_, old) = w.holders()[0];
    // 10 hands the hold to 30, whose take-over is late.
    w.take_events();
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.run(10, out);
    let certificate = w
        .take_events()
        .into_iter()
        .find_map(|(_, e)| match e {
            HoldEvent::HandedOver { certificate, .. } => Some(certificate),
            _ => None,
        })
        .expect("handed over");
    let next = next_token(old);
    // A contender refused for 30 tells it so first. 30 wants the hold: it
    // asks for it, rather than releasing what the voters keep for it.
    let mut c = HoldCandidate::new(30, 1, config(), 0);
    let asked = c.handle_peer(
        20,
        PeerMessage::Back {
            rank: 2,
            version: 0,
            incarnation: 1,
            token: next,
        },
    );
    assert!(c.is_attempting());
    assert!(
        !asked
            .iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::Release { .. })))
    );
    // The take-over then arrives while 30 reads the voters: it holds the
    // handed epoch once their answers show no newer one.
    let out = c.handle_peer(
        10,
        PeerMessage::TakeOver {
            token: next,
            certificate: Some(certificate),
            version: 0,
        },
    );
    assert_eq!(c.holding(), None);
    w.cands.insert(30, c);
    w.run(30, out);
    w.run(30, asked);
    assert_eq!(w.cands[&30].holding(), Some(next));
}

#[test]
fn a_late_handover_is_taken_once_enough_voters_answered() {
    let mut w = World::new(&[(10, 1)]);
    w.rounds(5);
    let (_, old) = w.holders()[0];
    // 10 hands the hold to 30 through voters 1 and 3, while voter 2 is
    // cut off; the take-over is late.
    w.down.insert(2);
    w.take_events();
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.run(10, out);
    let certificate = w
        .take_events()
        .into_iter()
        .find_map(|(_, e)| match e {
            HoldEvent::HandedOver { certificate, .. } => Some(certificate),
            _ => None,
        })
        .expect("handed over");
    let next = next_token(old);
    // Then voter 3 is cut off instead. 30 asks: voter 1 says yes, voter 2
    // names 10, and the attempt waits for voter 3.
    w.down = BTreeSet::from([3]);
    let mut c = HoldCandidate::new(30, 1, config(), 0);
    let asked = c.tick();
    w.cands.insert(30, c);
    w.run(30, asked);
    assert!(w.cands[&30].is_attempting());
    // The take-over arrives: the two answers show no newer epoch, and 30
    // holds at once.
    let out = w.cands.get_mut(&30).unwrap().handle_peer(
        10,
        PeerMessage::TakeOver {
            token: next,
            certificate: Some(certificate),
            version: 0,
        },
    );
    w.run(30, out);
    assert_eq!(w.cands[&30].holding(), Some(next));
}

#[test]
fn an_attempt_takes_a_late_handover_only_if_no_newer_epoch_exists() {
    let mut w = World::new(&[(10, 1)]);
    w.rounds(5);
    let (_, old) = w.holders()[0];
    // 10 hands the hold to 30, whose take-over is late.
    w.take_events();
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.run(10, out);
    let certificate = w
        .take_events()
        .into_iter()
        .find_map(|(_, e)| match e {
            HoldEvent::HandedOver { certificate, .. } => Some(certificate),
            _ => None,
        })
        .expect("handed over");
    let next = next_token(old);
    // Membership declares 30 dead meanwhile, and 20 is granted a newer
    // epoch.
    w.verdict(30, Verdict::Dead);
    w.cands.insert(20, HoldCandidate::new(20, 1, config(), 0));
    w.rounds(10);
    assert!(w.holders().iter().any(|&(_, t)| t > next));
    // 30 starts an attempt after that, and the take-over reaches it while
    // it reads the voters: their answers show the newer epoch, and 30
    // never holds the one handed to it.
    let mut c = HoldCandidate::new(30, 1, config(), 0);
    let asked = c.tick();
    assert!(c.is_attempting());
    let out = c.handle_peer(
        10,
        PeerMessage::TakeOver {
            token: next,
            certificate: Some(certificate),
            version: 0,
        },
    );
    w.cands.insert(30, c);
    w.run(30, out);
    w.run(30, asked);
    assert!(!w.take_events().iter().any(
        |(id, e)| *id == 30 && matches!(e, HoldEvent::Acquired { token, .. } if *token == next)
    ));
    w.rounds(20);
    assert!(w.holders().iter().all(|&(_, t)| t != next));
}

#[test]
fn a_candidate_releasing_an_older_epoch_takes_a_newer_handover() {
    let mut w = World::new(&[(10, 1)]);
    w.rounds(5);
    let (_, old) = w.holders()[0];
    w.take_events();
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.run(10, out);
    let certificate = w
        .take_events()
        .into_iter()
        .find_map(|(_, e)| match e {
            HoldEvent::HandedOver { certificate, .. } => Some(certificate),
            _ => None,
        })
        .expect("handed over");
    let next = next_token(old);
    // 30, not wanting the hold when a contender named it, releases the
    // epoch it knew of, which is older than the handed one; then it wants
    // the hold, and the take-over arrives.
    let mut c = HoldCandidate::new(30, 1, config(), 0);
    c.set_contending(false);
    c.handle_peer(
        20,
        PeerMessage::Back {
            rank: 2,
            version: 0,
            incarnation: 1,
            token: old,
        },
    );
    assert!(c.is_releasing());
    c.set_contending(true);
    c.handle_peer(
        10,
        PeerMessage::TakeOver {
            token: next,
            certificate: Some(certificate),
            version: 0,
        },
    );
    assert_eq!(c.holding(), Some(next));
}

#[test]
fn a_successor_away_from_its_handover_clears_it_on_back() {
    // The take-over sent to 30 is lost, and 30, ranked far back, does not
    // ask: voters keep the next epoch for it.
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.rounds(3);
    let (_, old) = w.holders()[0];
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.run(10, out);
    assert_eq!(w.voters[&1].holding(), Some(lifetime(30)));
    w.cands.remove(&10);
    w.cands
        .insert(30, HoldCandidate::new(30, 1, config(), 1_000));
    // 20 asks, is held up by 30, and tells it so with the newest epoch it
    // knows; 30, idle, releases it, and 20 holds a newer epoch.
    w.take_events();
    w.rounds(20);
    assert_eq!(w.holders().len(), 1);
    assert_eq!(w.holders()[0].0, 20);
    assert!(w.holders()[0].1 > next_token(old));
    // The certificate arriving late is not taken: 30 let the epoch go.
    let mut voters: Vec<SignedVote> = Vec::new();
    for v in [1u64, 2] {
        voters.push(SignedVote::sign(
            &Instance::default(),
            0,
            next_token(old),
            lifetime(30),
            &Key(v),
        ));
    }
    let late = Certificate::from_votes(next_token(old), lifetime(30), voters);
    let c30 = w.cands.get_mut(&30).unwrap();
    assert!(c30.certified(&late));
    c30.handle_peer(
        10,
        PeerMessage::TakeOver {
            token: next_token(old),
            certificate: Some(late),
            version: 0,
        },
    );
    assert_eq!(c30.holding(), None);
}

#[test]
fn a_take_over_needs_a_valid_certificate_for_this_lifetime() {
    let votes = |token: Stamp, holder: Holder, voters: &[WorkerId]| {
        Certificate::from_votes(
            token,
            holder,
            voters
                .iter()
                .map(|&v| SignedVote::sign(&Instance::default(), 0, token, holder, &Key(v))),
        )
    };
    let take = |c: &mut HoldCandidate, certificate: Certificate| {
        c.handle_peer(
            10,
            PeerMessage::TakeOver {
                token: certificate.token,
                certificate: Some(certificate),
                version: 0,
            },
        )
    };
    // A minority, another lifetime, a non-voter, a forged vote: the
    // successor asks instead of holding.
    for bad in [
        votes(token(4), lifetime(30), &[1]),
        votes(
            token(4),
            Holder {
                worker: 30,
                incarnation: 2,
            },
            &[1, 2],
        ),
        votes(token(4), lifetime(30), &[1, 9]),
        {
            let mut c = votes(token(4), lifetime(30), &[1, 2]);
            c.votes[1].signature[3] ^= 1;
            c
        },
    ] {
        let mut c = HoldCandidate::new(30, 1, config(), 5);
        let out = take(&mut c, bad);
        assert_eq!(c.holding(), None);
        assert!(
            out.iter()
                .all(|o| matches!(o, Output::Request(_, HoldRequest::PreVote { .. })))
        );
    }
    let mut c = HoldCandidate::new(30, 1, config(), 5);
    let good = votes(token(4), lifetime(30), &[1, 3]);
    let out = take(&mut c, good.clone());
    assert_eq!(
        out,
        vec![Output::Event(HoldEvent::Acquired {
            token: token(4),
            certificate: good.clone()
        })]
    );
    // A voter evicted for lying does not count toward a certificate.
    let mut c = HoldCandidate::new(30, 1, config(), 5);
    c.evict(Key(3).bytes());
    assert!(!c.certified(&good));
    take(&mut c, good);
    assert_eq!(c.holding(), None);
}

#[test]
fn a_holder_yields_to_an_earlier_candidate_that_is_back() {
    let mut w = World::new(&[(20, 1), (30, 2)]);
    w.rounds(6);
    assert_eq!(w.holders()[0].0, 20);
    // The preferred member comes back.
    w.cands.insert(10, HoldCandidate::new(10, 1, config(), 0));
    w.take_events();
    w.rounds(4);
    let events = w.take_events();
    assert!(events.iter().any(|(id, e)| *id == 20
        && matches!(
            e,
            HoldEvent::Stopped {
                reason: StopReason::HandingOver {
                    successor: Holder {
                        worker: 10,
                        incarnation: 1
                    }
                },
                ..
            }
        )));
    assert_eq!(w.holders()[0].0, 10);
    // A later candidate coming back does not take it.
    w.cands.remove(&30);
    w.cands.insert(30, HoldCandidate::new(30, 2, config(), 2));
    w.rounds(100);
    assert_eq!(w.holders()[0].0, 10);
}

#[test]
fn a_rival_that_never_won_does_not_stop_the_holder() {
    let mut w = World::new(&[(10, 0)]);
    w.down.insert(3);
    w.rounds(3);
    let (_, t) = w.holders()[0];
    // A rival's attempt got voter 3 alone to grant a newer epoch, and
    // failed.
    let v3 = w.voters.get_mut(&3).unwrap();
    assert!(matches!(
        v3.handle(11, &grant(1, t.epoch + 1)),
        HoldReply::Granted { .. }
    ));
    // Voter 3 refuses every confirm now, with a newer token than the
    // holder's; voters 1 and 2 confirm, and the holder keeps the hold.
    w.down.clear();
    w.take_events();
    w.rounds(100);
    assert_eq!(w.holders(), vec![(10, t)]);
    let events = w.take_events();
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::Stopped { .. })),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::Confirmed { .. }))
    );
    // Once a majority refuses, the holder stops at once.
    w.down.insert(1);
    w.voters.get_mut(&2).unwrap().verdict(10, Verdict::Dead);
    w.voters
        .get_mut(&2)
        .unwrap()
        .handle(11, &grant(2, t.epoch + 2));
    w.down.clear();
    w.rounds(4);
    assert_eq!(w.holders(), vec![]);
    assert_eq!(w.stopped(), vec![(10, StopReason::Superseded)]);
}

#[test]
fn a_holder_ignores_a_refusal_of_its_own_older_confirm() {
    let mut w = World::new(&[(10, 0)]);
    w.cands.get_mut(&10).unwrap().set_version(22);
    w.rounds(3);
    let (_, t) = w.holders()[0];
    w.take_events();
    let c = w.cands.get_mut(&10).unwrap();
    // A confirm round starts with version 22, and the holder's version
    // rises to 23 before any voter answers; the resend carries 23.
    let first = c.confirm();
    assert_eq!(first.len(), 3);
    c.set_version(23);
    assert!(c.tick().is_empty());
    let resend = c.tick();
    assert_eq!(resend.len(), 3);
    let request = |out: &[Output], to: WorkerId| {
        out.iter()
            .find_map(|o| match o {
                Output::Request(v, req) if *v == to => Some(req.clone()),
                _ => None,
            })
            .unwrap()
    };
    // At voter 1 the resend overtakes the first copy, which is then
    // refused as behind version 23, and that refusal reaches the holder
    // first.
    let v1 = w.voters.get_mut(&1).unwrap();
    let granted = v1.handle(10, &request(&resend, 1));
    let refused = v1.handle(10, &request(&first, 1));
    assert_eq!(refusal(&refused), Some(Refusal::Behind { version: 23 }));
    let c = w.cands.get_mut(&10).unwrap();
    assert!(c.handle(1, sign(1, 10, refused)).is_empty());
    assert_eq!(c.holding(), Some(t));
    assert!(c.handle(1, sign(1, 10, granted)).is_empty());
    let reply = w
        .voters
        .get_mut(&2)
        .unwrap()
        .handle(10, &request(&resend, 2));
    let c = w.cands.get_mut(&10).unwrap();
    assert_eq!(
        c.handle(2, sign(2, 10, reply)),
        vec![Output::Event(HoldEvent::Confirmed { token: t })]
    );

    // A voter that knows a newer version than the holder's own stops it at
    // once: the holder's state is behind.
    let v3 = w.voters.get_mut(&3).unwrap();
    v3.stored(v3.observe_version(24).unwrap());
    let c = w.cands.get_mut(&10).unwrap();
    let next = c.confirm();
    let reply = w.voters.get_mut(&3).unwrap().handle(10, &request(&next, 3));
    let c = w.cands.get_mut(&10).unwrap();
    let out = c.handle(3, sign(3, 10, reply));
    assert_eq!(
        out[0],
        Output::Event(HoldEvent::Stopped {
            token: t,
            reason: StopReason::Behind
        })
    );
    assert_eq!(c.holding(), None);
}

#[test]
fn a_voter_that_missed_the_grant_takes_the_confirm_as_the_grant() {
    let mut w = World::new(&[(10, 0)]);
    w.down.insert(3);
    w.rounds(3);
    let (_, t) = w.holders()[0];
    assert_eq!(w.voters[&3].durable().highest, Stamp::default());
    // Voter 3 is reachable again; then voter 1 is gone for good. The holder
    // confirms with 2 and 3.
    w.down.clear();
    w.rounds(4);
    let d = w.voters[&3].durable();
    assert_eq!((d.highest, d.holder.map(|h| h.worker)), (t, Some(10)));
    w.down.insert(1);
    w.take_events();
    w.rounds(100);
    assert_eq!(w.holders(), vec![(10, t)]);
    assert!(w.stopped().is_empty());

    // A confirm is not a grant where the voter's own check fails.
    let mut v = HoldVoter::new();
    v.handle(20, &grant(1, 1));
    let confirm = HoldRequest::Confirm {
        round: r(2),
        token: token(2),
        version: 0,
    };
    assert_eq!(
        refusal(&v.handle(10, &confirm)),
        Some(Refusal::Held { holder: 20 })
    );
    v.verdict(20, Verdict::Dead);
    assert!(matches!(v.handle(10, &confirm), HoldReply::Granted { .. }));
}

#[test]
fn a_release_takes_a_token_before_a_late_grant_can() {
    // A candidate's grant round failed and it released its token to every
    // voter; at voter 1 the release overtakes the grant.
    let mut v = HoldVoter::new();
    let release = HoldRequest::Release {
        round: r(2),
        token: token(5),
        successor: None,
        version: 0,
    };
    assert!(matches!(v.handle(10, &release), HoldReply::Released { .. }));
    assert_eq!(v.durable().highest, token(5));
    assert_eq!(v.holding(), None);
    assert_eq!(
        refusal(&v.handle(10, &grant(1, 5))),
        Some(Refusal::Superseded)
    );
    // Where another member has the hold, a release of a token the voter
    // never granted changes nothing: no grant of it could come.
    let mut v = HoldVoter::new();
    v.handle(20, &grant(1, 1));
    assert_eq!(refusal(&v.handle(10, &release)), Some(Refusal::Superseded));
    assert_eq!(v.holding().map(|h| h.worker), Some(20));
}

#[test]
fn handovers_that_reached_different_voters_settle() {
    // 102 was handed epoch 8 at voter 1 only, and then lost; voter 3 holds
    // epoch 7 released; voter 2 is gone. 101 asks and is granted epoch 9.
    let mut w = World::new(&[(101, 0)]);
    w.voters.insert(
        1,
        HoldVoter::from_durable(VoterDurable {
            highest: token(8),
            holder: Some(Holder {
                worker: 102,
                incarnation: 1,
            }),
            released: false,
            version: 0,
        }),
    );
    w.voters.get_mut(&1).unwrap().verdict(102, Verdict::Dead);
    w.voters.insert(
        3,
        HoldVoter::from_durable(VoterDurable {
            highest: token(7),
            holder: Some(Holder {
                worker: 30,
                incarnation: 1,
            }),
            released: true,
            version: 0,
        }),
    );
    w.down.insert(2);
    w.rounds(40);
    assert_eq!(w.holders(), vec![(101, token(9))]);
}

#[test]
fn a_voter_with_a_newer_version_ends_the_attempt() {
    // Voter 1 knows version 5; the candidate is at version 0, and voters 2
    // and 3 would grant it.
    let mut w = World::new(&[(10, 0)]);
    w.voters.insert(
        1,
        HoldVoter::from_durable(VoterDurable {
            version: 5,
            ..VoterDurable::default()
        }),
    );
    w.rounds(40);
    assert!(
        !w.take_events()
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::Acquired { .. })),
        "acquired under a version a voter showed behind"
    );
    for v in w.voters.values() {
        assert_eq!(v.holding(), None);
    }
    // Once the candidate's version catches up, it is granted the hold.
    w.cands.get_mut(&10).unwrap().set_version(5);
    w.rounds(40);
    assert_eq!(w.holders().len(), 1);
}

#[test]
fn an_abandoned_attempt_leaves_no_grant_behind() {
    // 10 asks for a grant; voters 1 and 2 grant it, but before their
    // replies arrive, 10 no longer wants the hold.
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    let mut voters: BTreeMap<WorkerId, HoldVoter> = [1, 2, 3]
        .into_iter()
        .map(|v| (v, HoldVoter::new()))
        .collect();
    let mut out = c.tick();
    while !c.is_attempting() || out.is_empty() {
        out = c.tick();
    }
    // Pre-votes: every voter would grant.
    for o in out {
        if let Output::Request(v, req) = o {
            let reply = voters.get_mut(&v).unwrap().handle(10, &req);
            let next = c.handle(v, sign(v, 10, reply));
            for n in next {
                if let Output::Request(v, req @ HoldRequest::Grant { .. }) = n
                    && v != 3
                {
                    voters.get_mut(&v).unwrap().handle(10, &req);
                }
            }
        }
    }
    assert_eq!(voters[&1].holding().map(|h| h.worker), Some(10));
    let release = c.abandon();
    assert!(c.is_releasing() && !c.is_attempting());
    for o in release {
        if let Output::Request(v, req) = o {
            assert!(matches!(req, HoldRequest::Release { token: t, .. } if t == token(1)));
            voters.get_mut(&v).unwrap().handle(10, &req);
        }
    }
    // No voter keeps a grant for 10; voter 3, which never saw the grant,
    // takes the token as used.
    for v in voters.values() {
        assert_eq!(v.holding(), None);
        assert_eq!(v.durable().highest, token(1));
    }
    // An idle or holding candidate has nothing to abandon.
    let mut idle = HoldCandidate::new(20, 1, config(), 0);
    assert!(idle.abandon().is_empty());
}

#[test]
fn a_member_that_holds_nothing_clears_what_a_voter_keeps_for_it() {
    // 20's grant round reached voters 2 and 3 but no reply came back; it
    // gave the round up, and its first releases were lost too.
    let mut w = World::new(&[(10, 0)]);
    let mut c20 = HoldCandidate::new(20, 1, config(), 1);
    let out = c20.handle_peer(
        30,
        PeerMessage::TakeOver {
            token: token(0),
            certificate: None,
            version: 0,
        },
    );
    for o in out {
        if let Output::Request(v, req) = o {
            let reply = w.voters.get_mut(&v).unwrap().handle(20, &req);
            for o in c20.handle(v, sign(v, 20, reply)) {
                if let Output::Request(v, req @ HoldRequest::Grant { .. }) = o
                    && v != 1
                {
                    w.voters.get_mut(&v).unwrap().handle(20, &req);
                }
            }
        }
    }
    while c20.is_attempting() {
        c20.tick();
    }
    w.cands.insert(20, c20);
    // 10 asks, is held up by 20 at two voters, and tells 20 it is back;
    // 20's release, asked again, reaches them, and 10 holds.
    w.rounds(20);
    assert_eq!(w.holders().len(), 1);
    assert_eq!(w.holders()[0].0, 10);
}

#[test]
fn a_minority_of_voters_is_not_enough() {
    let mut w = World::new(&[(10, 0)]);
    w.down.extend([2, 3]);
    w.rounds(50);
    assert!(w.holders().is_empty());
    w.down.remove(&3);
    w.rounds(20);
    assert_eq!(w.holders().len(), 1);
}

#[test]
fn a_candidate_ignores_foreign_and_repeated_replies() {
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    let out = c.tick();
    let Output::Request(_, HoldRequest::PreVote { round, .. }) = out[0] else {
        panic!()
    };
    let yes = |round| HoldReply::PreVote {
        round,
        refusal: None,
        highest: Stamp::default(),
    };
    assert!(
        c.handle(99, sign(99, 10, yes(round))).is_empty(),
        "not a voter"
    );
    assert!(
        c.handle(
            1,
            sign(
                1,
                10,
                yes(RoundId {
                    seq: round.seq + 7,
                    ..round
                })
            )
        )
        .is_empty(),
        "other round"
    );
    // Signed by another voter's key, by nobody's, or for another
    // candidate: not counted.
    assert!(c.handle(1, sign(2, 10, yes(round))).is_empty(), "key");
    let mut forged = sign(1, 10, yes(round));
    forged.signature[0] ^= 1;
    assert!(c.handle(1, forged).is_empty(), "signature");
    assert!(c.handle(1, sign(1, 11, yes(round))).is_empty(), "to 11");
    assert!(c.handle(2, sign(2, 11, yes(round))).is_empty(), "to 11");
    assert!(c.handle(1, sign(1, 10, yes(round))).is_empty());
    assert!(c.handle(1, sign(1, 10, yes(round))).is_empty(), "repeated");
    let grants = c.handle(2, sign(2, 10, yes(round)));
    assert_eq!(grants.len(), 3);
}

#[test]
fn unanswered_requests_are_resent() {
    let mut c = HoldCandidate::new(10, 1, config(), 0);
    assert_eq!(c.tick().len(), 3);
    assert!(c.tick().is_empty());
    let again = c.tick();
    let HoldRequest::PreVote { round, .. } = (match &again[..] {
        [
            Output::Request(1, r),
            Output::Request(2, _),
            Output::Request(3, _),
        ] => r.clone(),
        other => panic!("{other:?}"),
    }) else {
        panic!()
    };
    c.handle(
        2,
        sign(
            2,
            10,
            HoldReply::PreVote {
                round,
                refusal: None,
                highest: Stamp::default(),
            },
        ),
    );
    assert!(c.tick().is_empty());
    assert_eq!(c.tick().len(), 2, "voter 2 answered");
}

#[test]
fn a_suspected_holder_stops_and_holds_again_under_a_new_grant() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.rounds(3);
    assert_eq!(w.holders(), vec![(10, token(1))]);
    w.take_events();
    let out = w.cands.get_mut(&10).unwrap().suspected();
    assert!(w.cands[&10].holding().is_none(), "stops at once");
    w.run(10, out);
    assert_eq!(w.stopped(), vec![(10, StopReason::Suspected)]);
    w.rounds(2);
    assert_eq!(w.holders(), vec![(10, token(2))]);
}

#[test]
fn a_newer_epoch_from_elsewhere_stops_the_holder() {
    let mut w = World::new(&[(10, 0)]);
    w.rounds(3);
    let c = w.cands.get_mut(&10).unwrap();
    assert!(c.observe(token(1)).is_empty(), "its own epoch");
    let out = c.observe(token(2));
    assert_eq!(
        out[0],
        Output::Event(HoldEvent::Stopped {
            token: token(1),
            reason: StopReason::Superseded
        })
    );
    assert_eq!(c.highest(), token(2));
}

#[test]
fn a_confirm_asked_for_is_a_round_of_its_own() {
    let mut w = World::new(&[(10, 0)]);
    w.rounds(3);
    w.take_events();
    let c = w.cands.get_mut(&10).unwrap();
    let first = c.confirm();
    let second = c.confirm();
    assert_ne!(first[0], second[0], "a new round");
    // Replies to the dropped round are ignored.
    let Output::Request(_, old) = &first[0] else {
        panic!()
    };
    let reply = w.voters.get_mut(&1).unwrap().handle(10, old);
    assert!(
        w.cands
            .get_mut(&10)
            .unwrap()
            .handle(1, sign(1, 10, reply))
            .is_empty()
    );
    w.run(10, second);
    assert_eq!(
        w.take_events(),
        vec![(10, HoldEvent::Confirmed { token: token(1) })]
    );
    // Not holding: nothing.
    assert!(HoldCandidate::new(5, 1, config(), 0).confirm().is_empty());
}

#[test]
fn the_sink_takes_each_effect_once_and_fences_old_tokens() {
    let mut sink = SinkFence::new();
    assert_eq!(sink.accept(token(1), "a"), Ok(()));
    assert_eq!(sink.accept(token(1), "a"), Err(SinkRefusal::Duplicate));
    assert_eq!(sink.accept(token(1), "b"), Ok(()));
    // A new holder raises the fence first, then redoes "c", which the old
    // one never got answered.
    assert_eq!(sink.raise(token(2)), Ok(()));
    assert_eq!(
        sink.accept(token(1), "c"),
        Err(SinkRefusal::Stale { newest: token(2) })
    );
    assert_eq!(sink.accept(token(2), "c"), Ok(()));
    assert_eq!(sink.accept(token(2), "c"), Err(SinkRefusal::Duplicate));
    assert_eq!(
        sink.raise(token(1)),
        Err(SinkRefusal::Stale { newest: token(2) })
    );
    assert_eq!(sink.raise(token(2)), Ok(()));
    assert_eq!(sink.newest(), Some(token(2)));
    assert_eq!(sink.len(), 3);
}

mod voter_properties {
    use proptest::prelude::*;

    use super::*;

    #[derive(Clone, Debug)]
    enum Step {
        PreVote {
            from: WorkerId,
            version: u64,
        },
        Grant {
            from: WorkerId,
            inc: u64,
            epoch: u64,
            version: u64,
        },
        Confirm {
            from: WorkerId,
            inc: u64,
            epoch: u64,
            version: u64,
        },
        Release {
            from: WorkerId,
            inc: u64,
            epoch: u64,
            successor: Option<(WorkerId, u64)>,
            version: u64,
        },
        Verdict(WorkerId, Verdict),
        Lifetime(WorkerId, u64),
        Restart,
    }

    fn step() -> impl Strategy<Value = Step> {
        let from = 1u64..4;
        let inc = 1u64..3;
        prop_oneof![
            (from.clone(), 0u64..4).prop_map(|(from, version)| Step::PreVote { from, version }),
            (from.clone(), inc.clone(), 0u64..8, 0u64..4).prop_map(
                |(from, inc, epoch, version)| Step::Grant {
                    from,
                    inc,
                    epoch,
                    version
                }
            ),
            (from.clone(), inc.clone(), 0u64..8, 0u64..4).prop_map(
                |(from, inc, epoch, version)| Step::Confirm {
                    from,
                    inc,
                    epoch,
                    version
                }
            ),
            (
                from.clone(),
                inc.clone(),
                0u64..8,
                prop::option::of((1u64..4, 1u64..3)),
                0u64..4
            )
                .prop_map(|(from, inc, epoch, successor, version)| Step::Release {
                    from,
                    inc,
                    epoch,
                    successor,
                    version,
                }),
            (
                from.clone(),
                prop_oneof![
                    Just(Verdict::Alive),
                    Just(Verdict::Suspect),
                    Just(Verdict::Dead)
                ]
            )
                .prop_map(|(m, v)| Step::Verdict(m, v)),
            (from, inc).prop_map(|(m, i)| Step::Lifetime(m, i)),
            Just(Step::Restart),
        ]
    }

    proptest! {
        /// Whatever the requests, verdicts and restarts, a voter never
        /// grants one token twice, never lowers its token or version,
        /// changes nothing on a pre-vote or before it stores, and grants
        /// over a holder that has not let go only once that holder's
        /// lifetime is over, or at the holder's own handover.
        #[test]
        fn a_voter_grants_each_epoch_once_and_never_over_a_live_holder(
            steps in prop::collection::vec(step(), 1..200)
        ) {
            let mut v = HoldVoter::new();
            // The model: the tokens granted, and the members declared dead
            // or known to run another lifetime.
            let mut granted: BTreeSet<Stamp> = BTreeSet::new();
            let mut dead: BTreeSet<WorkerId> = BTreeSet::new();
            let mut lifetimes: BTreeMap<WorkerId, u64> = BTreeMap::new();
            for s in steps {
                let before = v.clone();
                let request = match s {
                    Step::Verdict(m, verdict) => {
                        v.verdict(m, verdict);
                        if verdict == Verdict::Dead {
                            dead.insert(m);
                        } else {
                            dead.remove(&m);
                        }
                        continue;
                    }
                    Step::Lifetime(m, i) => {
                        v.lifetime(m, i);
                        lifetimes.insert(m, i);
                        continue;
                    }
                    Step::Restart => {
                        v = HoldVoter::from_durable(v.durable());
                        dead.clear();
                        lifetimes.clear();
                        continue;
                    }
                    Step::PreVote { version, .. } => HoldRequest::PreVote { round: r(1), version },
                    Step::Grant { inc, epoch, version, .. } => HoldRequest::Grant {
                        round: RoundId { incarnation: inc, seq: 1 },
                        token: token(epoch),
                        version,
                    },
                    Step::Confirm { inc, epoch, version, .. } => HoldRequest::Confirm {
                        round: RoundId { incarnation: inc, seq: 1 },
                        token: token(epoch),
                        version,
                    },
                    Step::Release { inc, epoch, successor, version, .. } => HoldRequest::Release {
                        round: RoundId { incarnation: inc, seq: 1 },
                        token: token(epoch),
                        successor: successor.map(|(worker, incarnation)| Holder { worker, incarnation }),
                        version,
                    },
                };
                let from = match s {
                    Step::PreVote { from, .. }
                    | Step::Grant { from, .. }
                    | Step::Confirm { from, .. }
                    | Step::Release { from, .. } => from,
                    _ => unreachable!(),
                };
                let vote = v.vote(from, &request);
                prop_assert_eq!(&v, &before, "deciding changed the voter");
                if matches!(request, HoldRequest::PreVote { .. }) {
                    prop_assert_eq!(vote.store, None);
                }
                let d = before.durable();
                if let Some(stored) = vote.store {
                    prop_assert!(stored.highest >= d.highest);
                    prop_assert!(stored.version >= d.version);
                    if stored.highest > d.highest
                        && let HoldReply::Granted { holder: to, .. } = vote.reply
                    {
                        // A new grant: never a token granted before, and
                        // over a holder only if it let go, is gone, or
                        // hands it over itself.
                        prop_assert!(granted.insert(stored.highest));
                        let handover = matches!(request, HoldRequest::Release { .. });
                        if let Some(h) = d.holder
                            && h.worker != to.worker
                        {
                            let over = dead.contains(&h.worker)
                                || lifetimes.get(&h.worker).is_some_and(|&i| i != h.incarnation);
                            let own = handover && h.worker == from;
                            prop_assert!(
                                over || d.released || own,
                                "granted {to:?} over {h:?} in {d:?}"
                            );
                        }
                        if handover {
                            // Only to a successor whose lifetime is not
                            // over, at the epoch after the released one.
                            prop_assert!(!dead.contains(&to.worker));
                            prop_assert!(
                                lifetimes.get(&to.worker).is_none_or(|&i| i == to.incarnation)
                            );
                        }
                    }
                    v.stored(stored);
                }
                if let HoldReply::Granted { token: t, holder, .. } = vote.reply {
                    let d = v.durable();
                    prop_assert_eq!(d.highest, t);
                    prop_assert_eq!(d.holder, Some(holder));
                    prop_assert!(!d.released);
                    if !matches!(request, HoldRequest::Release { .. }) {
                        prop_assert_eq!(holder.worker, from);
                    }
                }
            }
        }
    }
}

#[test]
fn a_voter_with_a_newer_version_refuses_a_handover() {
    let mut v = HoldVoter::new();
    v.handle(
        10,
        &HoldRequest::Grant {
            round: r(1),
            token: token(1),
            version: 5,
        },
    );
    let handover = |version| HoldRequest::Release {
        round: r(2),
        token: token(1),
        successor: Some(lifetime(30)),
        version,
    };
    let before = v.durable();
    assert_eq!(
        refusal(&v.handle(10, &handover(4))),
        Some(Refusal::Behind { version: 5 })
    );
    assert_eq!(v.durable(), before, "a refused handover changes nothing");
    // A plain release under an older version is still taken: the holder
    // lets go.
    assert!(matches!(
        v.handle(
            10,
            &HoldRequest::Release {
                round: r(3),
                token: token(1),
                successor: None,
                version: 0,
            }
        ),
        HoldReply::Released { .. }
    ));
}

#[test]
fn a_handover_under_an_older_version_becomes_a_release() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.rounds(3);
    let (_, old) = w.holders()[0];
    // Voter 2 learned a newer state version than the holder's.
    w.voters.get_mut(&2).unwrap().handle(
        30,
        &HoldRequest::PreVote {
            round: r(1),
            version: 0,
        },
    );
    let mut d = w.voters[&2].durable();
    d.version = 9;
    *w.voters.get_mut(&2).unwrap() = HoldVoter::from_durable(d);
    w.voters.get_mut(&2).unwrap().lifetime(10, 1);
    w.take_events();
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(20));
    w.run(10, out);
    let events = w.take_events();
    assert!(events.contains(&(
        10,
        HoldEvent::NotHandedOver {
            token: old,
            successor: lifetime(20)
        }
    )));
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::Acquired { .. }))
    );
    assert!(w.holders().is_empty());
}

#[test]
fn a_successor_refuses_a_handover_it_cannot_act_on() {
    let votes = |token: Stamp, holder: Holder| {
        Certificate::from_votes(
            token,
            holder,
            [1, 2, 3]
                .iter()
                .map(|&v| SignedVote::sign(&Instance::default(), 0, token, holder, &Key(v))),
        )
    };
    let take = |c: &mut HoldCandidate, version| {
        c.handle_peer(
            10,
            PeerMessage::TakeOver {
                token: token(4),
                certificate: Some(votes(token(4), lifetime(30))),
                version,
            },
        )
    };
    // Behind the former holder's state version: it releases the epoch.
    let mut c = HoldCandidate::new(30, 1, config(), 5);
    c.set_version(2);
    let out = take(&mut c, 3);
    assert_eq!(c.holding(), None);
    assert!(out.iter().any(|o| matches!(
        o,
        Output::Request(_, HoldRequest::Release { token: t, successor: None, .. }) if *t == token(4)
    )));
    // Up to date, it holds at once.
    let mut c = HoldCandidate::new(30, 1, config(), 5);
    c.set_version(3);
    take(&mut c, 3);
    assert_eq!(c.holding(), Some(token(4)));
    // Knowing a newer epoch, it does not take the older one.
    let mut c = HoldCandidate::new(30, 1, config(), 5);
    c.observe(token(6));
    take(&mut c, 0);
    assert_eq!(c.holding(), None);
}

#[test]
fn a_former_holder_never_releases_its_successors_epoch() {
    let mut w = World::new(&[(10, 0), (30, 2)]);
    w.rounds(3);
    let (_, old) = w.holders()[0];
    // Voter 3 misses the handover.
    w.down.insert(3);
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.run(10, out);
    let next = next_token(old);
    assert_eq!(w.holders(), vec![(30, next)]);
    w.down.clear();
    // A contender tells the former holder, which no longer wants the hold,
    // that it is back, naming the successor's epoch: the former holder
    // releases its own epoch, not the successor's.
    w.cands.get_mut(&10).unwrap().set_contending(false);
    let out = w.cands.get_mut(&10).unwrap().handle_peer(
        20,
        PeerMessage::Back {
            rank: 1,
            version: 0,
            incarnation: 1,
            token: next,
        },
    );
    assert!(out.iter().all(|o| !matches!(
        o,
        Output::Request(_, HoldRequest::Release { token: t, .. }) if *t >= next
    )));
    w.run(10, out);
    // Voter 3 then takes the successor's confirm as its grant.
    let out = w.cands.get_mut(&30).unwrap().confirm();
    w.run(30, out);
    assert_eq!(w.voters[&3].holding(), Some(lifetime(30)));
    assert_eq!(w.holders(), vec![(30, next)]);
}

#[test]
fn a_confirm_round_asks_every_voter_again() {
    let mut w = World::new(&[(10, 0)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    // Voters 2 and 3 are cut off; voter 1 refuses while it names another
    // holder, then lets go of it.
    w.down.extend([2, 3]);
    let mut d = w.voters[&1].durable();
    d.holder = Some(lifetime(20));
    *w.voters.get_mut(&1).unwrap() = HoldVoter::from_durable(d);
    let out = w.cands.get_mut(&10).unwrap().confirm();
    w.run(10, out);
    let mut d = w.voters[&1].durable();
    d.holder = Some(lifetime(10));
    *w.voters.get_mut(&1).unwrap() = HoldVoter::from_durable(d);
    w.down.clear();
    w.take_events();
    // Within its rounds, the holder asks voter 1 again and is confirmed.
    for _ in 0..8 {
        w.tick(10);
    }
    assert!(
        w.take_events()
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::Confirmed { token } if *token == held))
    );
    assert_eq!(w.holders(), vec![(10, held)]);
}

#[test]
fn a_holder_takes_its_new_rank() {
    // 20 holds while it ranks first; once it ranks second, it hands the
    // hold to the first candidate that is back.
    let mut w = World::new(&[(20, 0)]);
    w.rounds(3);
    assert_eq!(w.holders()[0].0, 20);
    w.cands.insert(10, HoldCandidate::new(10, 1, config(), 0));
    w.rounds(12);
    assert_eq!(
        w.holders()[0].0,
        20,
        "two candidates of rank 0: no handover"
    );
    w.cands.get_mut(&20).unwrap().set_rank(1);
    w.rounds(12);
    assert_eq!(w.holders()[0].0, 10);
}

/// A release that a majority took frees the releasing holder's epoch, not
/// the voters: a voter of that majority may keep another candidate's
/// stray grant from a race the holder won, and answer the release as
/// superseded. Until that candidate releases its stray, it and the voters
/// that have not taken the release yet can refuse the next attempt.
#[test]
fn a_release_majority_may_count_a_voter_that_keeps_another_stray_grant() {
    let mut voters: Vec<HoldVoter> = (0..5).map(|_| HoldVoter::new()).collect();
    let release = |seq, epoch| HoldRequest::Release {
        round: r(seq),
        token: token(epoch),
        successor: None,
        version: 0,
    };
    // Candidate 20's grant of epoch 1 reached voter 0 alone; candidate 10
    // won epoch 2 at the other four.
    assert!(matches!(
        voters[0].handle(20, &grant(1, 1)),
        HoldReply::Granted { .. }
    ));
    assert_eq!(
        refusal(&voters[0].handle(10, &grant(1, 2))),
        Some(Refusal::Held { holder: 20 })
    );
    for v in &mut voters[1..] {
        assert!(matches!(
            v.handle(10, &grant(1, 2)),
            HoldReply::Granted { .. }
        ));
    }
    // 10 releases; voters 0, 1 and 2 answer first, a majority: voter 0 as
    // superseded, since it keeps no grant of 10's.
    assert_eq!(
        refusal(&voters[0].handle(10, &release(2, 2))),
        Some(Refusal::Superseded)
    );
    for v in &mut voters[1..3] {
        assert!(matches!(
            v.handle(10, &release(2, 2)),
            HoldReply::Released { .. }
        ));
    }
    // The next attempt, by 30, meets voter 0 keeping 20's stray and
    // voters 3 and 4, which have not taken the release yet: three of five
    // refuse it.
    let refused: Vec<Option<Refusal>> = voters
        .iter_mut()
        .map(|v| refusal(&v.handle(30, &grant(1, 3))))
        .collect();
    assert_eq!(
        refused,
        [
            Some(Refusal::Held { holder: 20 }),
            None,
            None,
            Some(Refusal::Held { holder: 10 }),
            Some(Refusal::Held { holder: 10 }),
        ]
    );
    // Once 20 releases its stray (told by the refused candidate) and the
    // release reaches the last voters, 30's next attempt is granted.
    assert!(matches!(
        voters[0].handle(20, &release(2, 1)),
        HoldReply::Released { .. }
    ));
    for v in &mut voters[3..] {
        v.handle(10, &release(2, 2));
    }
    for v in &mut voters {
        assert!(matches!(
            v.handle(30, &grant(2, 4)),
            HoldReply::Granted { .. }
        ));
    }
}

/// The hold's voters and candidates as one composite state machine: every
/// message waits in a queue until a step delivers it, or loses it, so a
/// list of steps is a schedule of the whole network.
mod composite {
    use noxerve_machine::{Machine, law};
    use proptest::prelude::*;

    use super::*;
    use crate::machine::{CandidateInput, VoterInput, VoterOutput};

    #[derive(Clone, Debug)]
    enum Step {
        Tick(usize),
        Release(usize),
        /// The first candidate hands the hold, if it holds it, to the
        /// second, and stops contending, as the runtime library does.
        HandOver(usize, usize),
        Contend(usize, bool),
        Deliver(usize),
        Lose(usize),
    }

    /// A message on its way.
    #[derive(Clone, Debug)]
    enum Wire {
        Request(WorkerId, WorkerId, HoldRequest),
        Reply(WorkerId, WorkerId, HoldReply),
        Peer(WorkerId, WorkerId, PeerMessage),
    }

    #[derive(Clone)]
    struct Net {
        voters: BTreeMap<WorkerId, HoldVoter>,
        cands: BTreeMap<WorkerId, HoldCandidate>,
        /// The candidates that want the hold. As in the runtime library,
        /// one that does not is not ticked and claims nothing from a
        /// holder; a handover to it makes it want the hold.
        wants: BTreeSet<WorkerId>,
        wire: Vec<Wire>,
    }

    const CANDIDATES: [WorkerId; 3] = [10, 20, 30];

    impl Net {
        fn new() -> Self {
            Net {
                voters: [1, 2, 3]
                    .into_iter()
                    .map(|v| (v, HoldVoter::new()))
                    .collect(),
                cands: CANDIDATES
                    .iter()
                    .zip(0..)
                    .map(|(&id, rank)| (id, HoldCandidate::new(id, 1, config(), rank)))
                    .collect(),
                wants: CANDIDATES.into_iter().collect(),
                wire: Vec::new(),
            }
        }

        fn want(&mut self, id: WorkerId, on: bool) {
            if on {
                self.wants.insert(id);
            } else {
                self.wants.remove(&id);
            }
        }

        fn candidate(&mut self, id: WorkerId, input: CandidateInput, out: &mut Vec<HoldEvent>) {
            let mut o = Vec::new();
            self.cands.get_mut(&id).unwrap().step(input, &mut o);
            for o in o {
                match o {
                    Output::Request(v, req) => self.wire.push(Wire::Request(id, v, req)),
                    Output::Peer(_, PeerMessage::Back { .. }) if !self.wants.contains(&id) => {
                        let mut kept = Vec::new();
                        self.cands
                            .get_mut(&id)
                            .unwrap()
                            .step(CandidateInput::ReleaseKept, &mut kept);
                        for k in kept {
                            match k {
                                Output::Request(v, req) => {
                                    self.wire.push(Wire::Request(id, v, req))
                                }
                                Output::Peer(to, msg) => self.wire.push(Wire::Peer(id, to, msg)),
                                Output::Event(e) => out.push(e),
                            }
                        }
                    }
                    Output::Peer(to, msg) => self.wire.push(Wire::Peer(id, to, msg)),
                    Output::Event(e) => out.push(e),
                }
            }
        }
    }

    impl Machine for Net {
        type Input = Step;
        type Output = HoldEvent;

        fn step(&mut self, step: Step, out: &mut Vec<HoldEvent>) {
            let pick = |i: usize| CANDIDATES[i % CANDIDATES.len()];
            match step {
                Step::Tick(i) if self.wants.contains(&pick(i)) => {
                    self.candidate(pick(i), CandidateInput::Tick, out)
                }
                Step::Tick(_) => {}
                Step::Release(i) => self.candidate(pick(i), CandidateInput::Release, out),
                Step::HandOver(i, j) if pick(i) != pick(j) => {
                    let to = Holder {
                        worker: pick(j),
                        incarnation: 1,
                    };
                    self.want(pick(i), false);
                    self.candidate(pick(i), CandidateInput::SetContending(false), out);
                    self.candidate(pick(i), CandidateInput::HandOver(to), out);
                }
                Step::HandOver(..) => {}
                Step::Contend(i, on) => {
                    self.want(pick(i), on);
                    self.candidate(pick(i), CandidateInput::SetContending(on), out)
                }
                Step::Lose(i) if !self.wire.is_empty() => {
                    let n = self.wire.len();
                    self.wire.remove(i % n);
                }
                Step::Deliver(i) if !self.wire.is_empty() => {
                    let n = self.wire.len();
                    match self.wire.remove(i % n) {
                        Wire::Request(from, v, request) => {
                            let mut o = Vec::new();
                            let voter = self.voters.get_mut(&v).unwrap();
                            voter.step(VoterInput::Request { from, request }, &mut o);
                            for VoterOutput { to, reply, store } in o {
                                // The state is stored before the reply leaves.
                                if let Some(d) = store {
                                    voter.step(VoterInput::Stored(d), &mut Vec::new());
                                }
                                self.wire.push(Wire::Reply(v, to, reply));
                            }
                        }
                        Wire::Reply(v, to, reply) => {
                            let signed = sign(v, to, reply);
                            self.candidate(to, CandidateInput::Reply(v, signed), out);
                        }
                        Wire::Peer(from, to, msg) => {
                            if let PeerMessage::TakeOver { .. } = msg {
                                self.want(to, true);
                            }
                            let on = self.wants.contains(&to);
                            self.candidate(to, CandidateInput::SetContending(on), out);
                            self.candidate(to, CandidateInput::Peer(from, msg), out)
                        }
                    }
                }
                Step::Lose(_) | Step::Deliver(_) => {}
            }
        }
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            3 => (0usize..3).prop_map(Step::Tick),
            1 => (0usize..3).prop_map(Step::Release),
            1 => (0usize..3, 0usize..3).prop_map(|(i, j)| Step::HandOver(i, j)),
            1 => (0usize..3, any::<bool>()).prop_map(|(i, on)| Step::Contend(i, on)),
            12 => (0usize..64).prop_map(Step::Deliver),
            1 => (0usize..64).prop_map(Step::Lose),
        ]
    }

    /// The schedules reach a holder: with every message delivered, one
    /// candidate is granted the hold.
    #[test]
    fn a_schedule_that_delivers_everything_grants_the_hold() {
        let mut net = Net::new();
        for _ in 0..30 {
            for i in 0..3 {
                net.step(Step::Tick(i), &mut Vec::new());
            }
            while !net.wire.is_empty() {
                net.step(Step::Deliver(0), &mut Vec::new());
            }
        }
        let holders: Vec<_> = net.cands.values().filter_map(|c| c.holding()).collect();
        assert_eq!(holders.len(), 1, "{holders:?}");
    }

    /// Delivers everything on the wire, then ticks every candidate, for
    /// `rounds` rounds.
    fn settle(net: &mut Net, rounds: usize, out: &mut Vec<HoldEvent>) {
        for _ in 0..rounds {
            while !net.wire.is_empty() {
                net.step(Step::Deliver(0), out);
            }
            for i in 0..3 {
                net.step(Step::Tick(i), out);
            }
        }
    }

    /// Every candidate contends. The first-ranked holds and hands the hold
    /// to the second, which hands it back, again and again: with every
    /// message delivered, each successor holds the very epoch it is handed
    /// and keeps it, though the last-ranked candidate keeps asking. A hold
    /// handed over is never lost to a later-ranked contender, and its
    /// successor never hands it on unasked.
    #[test]
    fn a_successor_holds_the_epoch_it_is_handed_and_keeps_it() {
        let mut net = Net::new();
        let mut out = Vec::new();
        settle(&mut net, 30, &mut out);
        let (mut from, mut to) = (0, 1);
        let mut held = net.cands[&CANDIDATES[0]].holding().expect("first holds");
        for round in 0..8 {
            net.step(Step::Contend(to, true), &mut Vec::new());
            out.clear();
            net.step(Step::HandOver(from, to), &mut out);
            settle(&mut net, 30, &mut out);
            let successor = &net.cands[&CANDIDATES[to]];
            assert_eq!(
                successor.holding(),
                Some(next_token(held)),
                "round {round}: {out:?}"
            );
            assert!(net.cands[&CANDIDATES[from]].holding().is_none());
            assert!(net.cands[&CANDIDATES[2]].holding().is_none());
            let stops = out
                .iter()
                .filter(|e| matches!(e, HoldEvent::Stopped { .. }))
                .count();
            assert_eq!(
                stops, 1,
                "round {round}: only the handover stops a holder: {out:?}"
            );
            held = next_token(held);
            (from, to) = (to, from);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Whatever the schedule, the network of voters and candidates
        /// is deterministic, a copy of it at any point behaves as it does,
        /// and no two candidates ever hold one epoch.
        #[test]
        fn the_hold_network_obeys_the_laws_and_grants_each_epoch_once(
            steps in prop::collection::vec(step(), 1..400)
        ) {
            prop_assert!(law::determinism(Net::new, &steps).is_ok());
            prop_assert!(law::whole_state(Net::new(), &steps).is_ok());
            let mut net = Net::new();
            let mut held: BTreeMap<Stamp, WorkerId> = BTreeMap::new();
            for s in steps {
                // A candidate hands the hold over when asked, or when one
                // that ranks before it is back; never otherwise.
                let asked = match &s {
                    Step::HandOver(..) => None,
                    Step::Deliver(i) if !net.wire.is_empty() => {
                        match &net.wire[i % net.wire.len()] {
                            Wire::Peer(from, to, PeerMessage::Back { .. }) => Some((*from, *to)),
                            _ => Some((0, 0)),
                        }
                    }
                    _ => Some((0, 0)),
                };
                let mut out = Vec::new();
                net.step(s, &mut out);
                for e in &out {
                    if let (
                        Some((back, holder)),
                        HoldEvent::Stopped {
                            reason: StopReason::HandingOver { successor },
                            ..
                        },
                    ) = (asked, e)
                    {
                        let rank = |w: WorkerId| CANDIDATES.iter().position(|&c| c == w);
                        prop_assert!(
                            successor.worker == back && rank(back) < rank(holder),
                            "handed over to {:?} unasked", successor
                        );
                    }
                }
                for (&id, c) in &net.cands {
                    if let Some(t) = c.holding() {
                        let first = *held.entry(t).or_insert(id);
                        prop_assert_eq!(first, id, "epoch {:?} held twice", t);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Moves of the voter set
// ---------------------------------------------------------------------------

/// Voters with the sets they are pinned to, candidates over sets of their
/// own, and movers. A candidate's request reaches a voter only if both
/// use one set, as the runtime library's pin check lets it.
struct Moves {
    instance: Instance,
    voters: BTreeMap<WorkerId, (HoldVoter, Vec<WorkerId>)>,
    cands: BTreeMap<WorkerId, HoldCandidate>,
    events: Vec<(WorkerId, HoldEvent)>,
}

impl Moves {
    /// Voters `all`, every one pinned to `set`; candidates `cands` over it.
    fn new(all: &[WorkerId], set: &[WorkerId], cands: &[WorkerId]) -> Self {
        let config = HoldConfig::new(set.iter().copied())
            .unwrap()
            .with_scheme(scheme())
            .with_confirm(3, 30)
            .unwrap();
        Self {
            instance: Instance::default(),
            voters: all
                .iter()
                .map(|&v| (v, (HoldVoter::new(), set.to_vec())))
                .collect(),
            cands: cands
                .iter()
                .enumerate()
                .map(|(rank, &id)| {
                    let rank = u32::try_from(rank).unwrap();
                    (id, HoldCandidate::new(id, 1, config.clone(), rank))
                })
                .collect(),
            events: Vec::new(),
        }
    }

    fn run(&mut self, from: WorkerId, out: Vec<Output>) {
        let mut queue: Vec<(WorkerId, Output)> = out.into_iter().map(|o| (from, o)).collect();
        while !queue.is_empty() {
            let (from, o) = queue.remove(0);
            let next = match o {
                Output::Request(v, req) => {
                    let Some(c) = self.cands.get_mut(&from) else {
                        continue;
                    };
                    let (voter, set) = self.voters.get_mut(&v).unwrap();
                    if *set != c.config().voters() {
                        continue;
                    }
                    let reply = voter.handle(from, &req);
                    c.handle(v, sign(v, from, reply))
                }
                Output::Peer(to, msg) => match self.cands.get_mut(&to) {
                    Some(c) => c.handle_peer(from, msg),
                    None => continue,
                },
                Output::Event(e) => {
                    self.events.push((from, e));
                    continue;
                }
            };
            queue.extend(next.into_iter().map(|o| (from, o)));
        }
    }

    fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            let ids: Vec<_> = self.cands.keys().copied().collect();
            for id in ids {
                let out = self.cands.get_mut(&id).unwrap().tick();
                self.run(id, out);
            }
        }
    }

    /// Delivers one move request to its voter and gives the answer.
    fn ask(&mut self, to: WorkerId, req: &MoveRequest) -> MoveReply {
        let key = Key(to);
        let cx = MoveContext {
            me: to,
            instance: &self.instance,
            faults: Faults::Crash,
            scheme: scheme(),
            trust: 0,
            signer: &key,
        };
        let (voter, set) = self.voters.get_mut(&to).unwrap();
        let (reply, pin) = voter.handle_move(set, req, &cx);
        if let Some(p) = pin {
            *set = p;
        }
        reply
    }

    /// Delivers `out` to the voters, and every request that follows, to
    /// the voters `only` lets through.
    fn deliver(
        &mut self,
        mover: &mut Mover,
        out: Vec<(WorkerId, MoveRequest)>,
        only: impl Fn(WorkerId, &MoveRequest) -> bool,
    ) {
        let mut queue = out;
        while !queue.is_empty() {
            let (to, req) = queue.remove(0);
            if !only(to, &req) {
                continue;
            }
            let reply = self.ask(to, &req);
            queue.extend(mover.handle(to, reply));
        }
    }

    fn mover(
        &self,
        ballot: Ballot,
        from: &[WorkerId],
        to: &[WorkerId],
    ) -> (Mover, Vec<(WorkerId, MoveRequest)>) {
        Mover::start(
            self.instance.clone(),
            Faults::Crash,
            scheme(),
            ballot,
            from.to_vec(),
            to.to_vec(),
            Vec::new(),
            2,
            20,
        )
    }
}

fn ballot(round: u64, mover: WorkerId) -> Ballot {
    Ballot { round, mover }
}

/// A hold first used on one worker moves to three while its holder holds
/// it: a confirm during the freeze is refused, never granted on the old
/// set; once the move is installed, the holder confirms its epoch on the
/// new set, a fence pinned to the old voter takes the new set's
/// certificate only with the move, and the next epoch is new.
#[test]
fn a_hold_used_alone_moves_to_three_with_its_holder() {
    let mut w = Moves::new(&[1, 2, 3], &[1], &[1, 2]);
    w.rounds(10);
    let t = w.cands[&1].holding().expect("1 holds");
    let first = w.cands[&1].certificate().unwrap().clone();

    // The freeze reaches the old voter; its seal waits.
    let (mut m, out) = w.mover(ballot(1, 1), &[1], &[1, 2, 3]);
    w.deliver(&mut m, out, |_, r| {
        matches!(r, MoveRequest::Look { .. } | MoveRequest::Freeze { .. })
    });
    // The holder's confirm is refused, and says a move is under way.
    w.events.clear();
    let out = w.cands.get_mut(&1).unwrap().confirm();
    w.run(1, out);
    assert!(w.events.iter().any(|(_, e)| *e == HoldEvent::Moving));
    assert!(
        !w.events
            .iter()
            .any(|(_, e)| matches!(e, HoldEvent::Confirmed { .. }))
    );
    // So is a grant to another candidate.
    let refused = w
        .voters
        .get_mut(&1)
        .unwrap()
        .0
        .handle(2, &grant(9, t.epoch + 1));
    assert!(matches!(
        refused,
        HoldReply::Refused {
            refusal: Refusal::Moving,
            ..
        }
    ));

    // The seal and the install go through.
    let out = m.tick();
    let out = if out.is_empty() { m.tick() } else { out };
    w.deliver(&mut m, out, |_, _| true);
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].floor(), t);
    assert_eq!(chain[0].carried(), Some(lifetime(1)));
    for v in [1, 2, 3] {
        assert_eq!(w.voters[&v].1, [1, 2, 3], "voter {v}");
        assert_eq!(w.voters[&v].0.durable().highest, t, "voter {v}");
        assert!(!w.voters[&v].0.moving().frozen(), "voter {v}");
    }

    // The holder follows the move, confirms its epoch there, and its
    // certificate carries the move.
    for c in w.cands.values_mut() {
        c.moved(chain.clone());
    }
    assert_eq!(w.cands[&1].config().voters(), [1, 2, 3]);
    w.events.clear();
    let out = w.cands.get_mut(&1).unwrap().confirm();
    w.run(1, out);
    assert!(
        w.events
            .iter()
            .any(|(_, e)| *e == HoldEvent::Confirmed { token: t })
    );
    let carried = w.cands[&1].certificate().unwrap().clone();
    assert_eq!(carried.moves, chain);

    // The holder lets go; the next epoch, on the new set, is new.
    let out = w.cands.get_mut(&1).unwrap().release();
    w.run(1, out);
    w.rounds(20);
    let (h, next) = w
        .cands
        .iter()
        .find_map(|(&id, c)| Some((id, c.holding()?)))
        .unwrap();
    assert!(next > t, "{h} holds {next:?} after {t:?}");
    let later = w.cands[&h].certificate().unwrap().clone();
    assert_eq!(later.moves, chain);

    // A fence pinned to the old voter takes the old certificate. The new
    // set's certificate, without the move, it refuses; once it took the
    // move, it takes it.
    let mut fence: Fence<u32> = Fence::with_scheme(
        VoterSet::new(Instance::default(), [Key(1).bytes()]),
        scheme(),
    );
    fence.accept(t, &first, 1).unwrap();
    let bare = Certificate {
        moves: Vec::new(),
        ..later.clone()
    };
    assert!(matches!(
        fence.accept(next, &bare, 2),
        Err(FenceRefusal::Uncertified(_))
    ));
    fence.moved(&chain).unwrap();
    fence.accept(next, &bare, 2).unwrap();
    // A fence that gets the moves with the certificate takes it at once.
    let mut other: Fence<u32> = Fence::with_scheme(
        VoterSet::new(Instance::default(), [Key(1).bytes()]),
        scheme(),
    );
    other.accept(next, &later, 1).unwrap();
    // And refuses the old set's epochs below the move's floor.
    assert!(other.accept(t, &first, 2).is_err());
}

/// Two movers race to move one set to two different sets. The later
/// ballot finds the earlier one's seal and adopts its set, so the one set
/// sealed by a quorum is the only one any certificate names, and the
/// earlier mover is refused.
#[test]
fn two_movers_with_different_sets_move_to_one() {
    let mut w = Moves::new(&[1, 2, 3, 4, 5, 6, 7], &[1, 2, 3], &[]);
    let ta = [1, 2, 3, 4, 5];
    let tb = [1, 2, 3, 6, 7];
    let (mut a, out) = w.mover(ballot(1, 10), &[1, 2, 3], &ta);
    // a freezes all three, and seals on voter 1 alone.
    w.deliver(&mut a, out, |v, r| {
        matches!(r, MoveRequest::Look { .. } | MoveRequest::Freeze { .. }) || v == 1
    });
    // b freezes 1 and 2 under a larger ballot, finds a's seal on 1, and
    // seals a's set.
    let (mut b, out) = w.mover(ballot(2, 20), &[1, 2, 3], &tb);
    w.deliver(&mut b, out, |v, r| {
        !matches!(r, MoveRequest::Freeze { .. }) || v != 3
    });
    let Some(MoveOutcome::Moved { chain }) = b.outcome() else {
        panic!("b ended {:?}", b.outcome());
    };
    assert_eq!(chain[0].to, ta);
    // a's seal requests to 2 and 3 are refused now.
    let out = (0..2).flat_map(|_| a.tick()).collect();
    w.deliver(&mut a, out, |_, _| true);
    assert!(matches!(
        a.outcome(),
        Some(MoveOutcome::Refused { .. } | MoveOutcome::Moved { .. })
    ));
    if let Some(MoveOutcome::Moved { chain: other }) = a.outcome() {
        assert_eq!(other.last().unwrap().to, ta);
    }
    for v in ta {
        assert_eq!(w.voters[&v].1, ta, "voter {v}");
    }
}

/// A voter that missed the install is installed from the moves a voter
/// that took them names; a voter outside the new set is pinned to it and
/// names the moves to anyone who asks about the old set.
#[test]
fn a_voter_that_missed_the_install_takes_it_later() {
    let mut w = Moves::new(&[1, 2, 3], &[1], &[]);
    let (mut m, out) = w.mover(ballot(1, 1), &[1], &[1, 2, 3]);
    w.deliver(&mut m, out, |v, _| v != 3);
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    assert_eq!(w.voters[&3].1, [1]);
    // A freeze of the old set reaches voter 1, which names the moves.
    let reply = w.ask(
        1,
        &MoveRequest::Freeze {
            ballot: ballot(5, 9),
            from: vec![1],
        },
    );
    assert_eq!(
        reply,
        MoveReply::Moved {
            chain: chain.clone()
        }
    );
    let reply = w.ask(3, &MoveRequest::Install { chain });
    assert_eq!(reply, MoveReply::Installed);
    assert_eq!(w.voters[&3].1, [1, 2, 3]);
}

/// An install whose certificate is not a quorum of the set it names, or
/// whose seals do not verify, changes nothing.
#[test]
fn an_install_without_a_quorum_of_the_old_set_changes_nothing() {
    let mut w = Moves::new(&[1, 2, 3, 4], &[1, 2, 3], &[]);
    let instance = Instance::default();
    let seal = MoveSeal::sign(
        &instance,
        0,
        ballot(1, 1),
        &[1, 2, 3],
        &[1, 2, 3, 4],
        token(0),
        None,
        &Key(1),
    );
    let lone = MoveCertificate {
        ballot: ballot(1, 1),
        from: vec![1, 2, 3],
        to: vec![1, 2, 3, 4],
        seals: vec![seal],
    };
    let reply = w.ask(4, &MoveRequest::Install { chain: vec![lone] });
    assert!(matches!(reply, MoveReply::Moved { .. }));
    assert_eq!(w.voters[&4].1, [1, 2, 3]);
}
