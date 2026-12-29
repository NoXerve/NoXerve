//! Moves of the voter set, and what its voters keep across one.

use super::*;

/// Voters with the sets they are pinned to, candidates over sets of their
/// own, and movers. A candidate's request reaches a voter only if both
/// use one set, as the runtime library's pin check lets it.
pub(super) struct Moves {
    pub(super) instance: Instance,
    pub(super) voters: BTreeMap<WorkerId, (HoldVoter, Vec<WorkerId>)>,
    pub(super) cands: BTreeMap<WorkerId, HoldCandidate>,
    pub(super) events: Vec<(WorkerId, HoldEvent)>,
    /// Whom each voter signed a vote for, by epoch: two would convict it.
    pub(super) signed: BTreeMap<(WorkerId, Stamp), Holder>,
}

impl Moves {
    /// Voters `all`, every one pinned to `set`; candidates `cands` over it.
    pub(super) fn new(all: &[WorkerId], set: &[WorkerId], cands: &[WorkerId]) -> Self {
        let config = HoldConfig::new(set.iter().copied())
            .unwrap()
            .with_scheme(scheme());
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
            signed: BTreeMap::new(),
        }
    }

    pub(super) fn run(&mut self, from: WorkerId, out: Vec<Output>) {
        let mut queue: Vec<(WorkerId, Output)> = out.into_iter().map(|o| (from, o)).collect();
        while !queue.is_empty() {
            let (from, o) = queue.remove(0);
            let (by, next) = match o {
                Output::Request(v, req) => {
                    let Some(c) = self.cands.get(&from) else {
                        continue;
                    };
                    let (voter, set) = self.voters.get_mut(&v).unwrap();
                    if *set != c.config().voters() {
                        continue;
                    }
                    let proven = req.proves(
                        from,
                        &self.instance,
                        set,
                        &voter.moving().moves,
                        Faults::Crash,
                        scheme(),
                    );
                    let reply = voter.handle_proven(from, &req, proven);
                    self.check_signed(v, &reply);
                    let due = self.due(v);
                    queue.extend(due);
                    let c = self.cands.get_mut(&from).unwrap();
                    (from, c.handle(v, sign(v, from, reply)))
                }
                Output::Withdraw(v, round) => {
                    self.voters.get_mut(&v).unwrap().0.withdraw(from, round);
                    let due = self.due(v);
                    queue.extend(due);
                    continue;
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

    /// A voter signs at most one vote in an epoch.
    fn check_signed(&mut self, v: WorkerId, reply: &HoldReply) {
        if let HoldReply::Granted { token, holder, .. } = *reply {
            let first = *self.signed.entry((v, token)).or_insert(holder);
            assert_eq!(first, holder, "voter {v} signed {token:?} twice");
        }
    }

    /// The answers that voter `v` owes waiting candidates now, as they
    /// take them, each with the candidate that takes it.
    fn due(&mut self, v: WorkerId) -> Vec<(WorkerId, Output)> {
        let mut out = Vec::new();
        while let Some((to, reply)) = self.voters.get_mut(&v).unwrap().0.due() {
            self.check_signed(v, &reply);
            let set = &self.voters[&v].1;
            if let Some(c) = self.cands.get_mut(&to)
                && *set == c.config().voters()
            {
                let next = c.handle(v, sign(v, to, reply));
                out.extend(next.into_iter().map(|o| (to, o)));
            }
        }
        out
    }

    /// Membership's heartbeat at `id`, after which it asks if it wants the
    /// hold.
    pub(super) fn tick(&mut self, id: WorkerId) {
        let c = self.cands.get_mut(&id).unwrap();
        let mut out = c.heartbeat();
        out.extend(c.resume());
        self.run(id, out);
    }

    /// `n` heartbeats of every candidate.
    pub(super) fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            let ids: Vec<_> = self.cands.keys().copied().collect();
            for id in ids {
                self.tick(id);
            }
        }
    }

    /// Delivers one move request to its voter and gives the answer.
    pub(super) fn ask(&mut self, to: WorkerId, req: &MoveRequest) -> MoveReply {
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
    pub(super) fn deliver(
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

    pub(super) fn mover(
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
        )
    }
}

fn tenure(epoch: u64, worker: WorkerId) -> Tenure {
    Tenure {
        token: token(epoch),
        holder: lifetime(worker),
    }
}

pub(super) fn ballot(round: u64, mover: WorkerId) -> Ballot {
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
    assert_eq!(chain[0].may_be_held(Faults::Crash), [tenure(t.epoch, 1)]);
    for v in [1, 2, 3] {
        assert_eq!(w.voters[&v].1, [1, 2, 3], "voter {v}");
        assert_eq!(w.voters[&v].0.durable().highest, t, "voter {v}");
        assert!(!w.voters[&v].0.moving().frozen(), "voter {v}");
    }

    // The holder follows the move and confirms its epoch there at once,
    // and its certificate carries the move.
    w.events.clear();
    let ids: Vec<WorkerId> = w.cands.keys().copied().collect();
    for id in ids {
        let out = w.cands.get_mut(&id).unwrap().moved(chain.clone());
        w.run(id, out);
    }
    assert_eq!(w.cands[&1].config().voters(), [1, 2, 3]);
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
    // And refuses the epoch before: it has seen a newer one.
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
    let of = MoveOf {
        instance: &instance,
        ballot: ballot(1, 1),
        from: &[1, 2, 3],
        to: &[1, 2, 3, 4],
    };
    let seal = MoveSeal::sign(of, 0, SealedState::default(), &Key(1));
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

/// Voters 1, 2 and 3 move to five while worker 1 holds epoch 1 by the votes
/// of 1 and 2. Worker 2 had asked for the same epoch, and voter 3 alone
/// granted it. The voters of `seals` seal the move. Every candidate takes
/// the move; what the holder sends on it, its confirm on the new set, is
/// returned, not sent.
fn moved_after_a_race(seals: [WorkerId; 2]) -> (Moves, Vec<MoveCertificate>, Vec<Output>) {
    let mut w = Moves::new(&[1, 2, 3, 4, 5], &[1, 2, 3], &[1, 2]);
    w.signed.insert((3, token(1)), lifetime(2));
    let voter = &mut w.voters.get_mut(&3).unwrap().0;
    assert!(matches!(
        voter.handle(2, &grant(1, 1)),
        HoldReply::Granted { .. }
    ));
    w.rounds(3);
    assert_eq!(w.cands[&1].holding(), Some(token(1)));
    let (mut m, out) = w.mover(ballot(1, 1), &[1, 2, 3], &[1, 2, 3, 4, 5]);
    w.deliver(&mut m, out, |v, r| {
        let sealing = matches!(r, MoveRequest::Seal { .. } | MoveRequest::Freeze { .. });
        !sealing || seals.contains(&v)
    });
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    let mut confirm = Vec::new();
    for (&id, c) in &mut w.cands {
        let out = c.moved(chain.clone());
        if id == 1 {
            confirm = out;
        }
    }
    (w, chain, confirm)
}

/// Whichever voters seal, the new set grants nothing while the epoch may be
/// held; its holder confirms it with its certificate, and gets one that the
/// new set signs.
#[test]
fn a_holder_keeps_its_epoch_across_a_move_after_a_race() {
    for seals in [[1, 2], [1, 3], [2, 3]] {
        let (mut w, chain, confirm) = moved_after_a_race(seals);
        let held = chain[0].may_be_held(Faults::Crash);
        assert!(held.contains(&tenure(1, 1)), "{seals:?}: {held:?}");
        assert!(held.len() <= seals.len());
        for v in 1..=5 {
            let reply = w.voters.get_mut(&v).unwrap().0.handle(3, &grant(9, 2));
            let refusal = refusal(&reply);
            assert!(
                matches!(refusal, Some(Refusal::Held { .. })),
                "{seals:?}: voter {v} gave {refusal:?}"
            );
        }
        let before = w.cands[&1].certificate().unwrap().clone();
        w.events.clear();
        w.run(1, confirm);
        assert_eq!(
            w.events,
            [(1, HoldEvent::Confirmed { token: token(1) })],
            "{seals:?}"
        );
        let after = w.cands[&1].certificate().unwrap().clone();
        assert_eq!(after.moves, chain);
        let new = [1, 2, 3, 4, 5];
        let signed = |c: &Certificate| {
            c.verify_by_worker(&w.instance, &new, Faults::Crash, scheme())
                .is_ok()
        };
        assert!(!signed(&before));
        assert!(signed(&after), "{seals:?}: {after:?}");
    }
}

/// A voter that voted for another lifetime in the epoch confirms it, once it
/// saw the certificate, and signs no second vote.
#[test]
fn a_voter_that_voted_for_a_rival_confirms_without_a_vote() {
    let (mut w, ..) = moved_after_a_race([1, 2]);
    let (voter, set) = w.voters.get_mut(&3).unwrap();
    let mut confirm = HoldRequest::Confirm {
        round: r(7),
        token: token(1),
        version: 0,
        certificate: None,
    };
    assert_eq!(refusal(&voter.handle(1, &confirm)), Some(Refusal::Unproven));
    let HoldRequest::Confirm { certificate, .. } = &mut confirm else {
        unreachable!()
    };
    *certificate = w.cands[&1].certificate().cloned();
    let moves = voter.moving().moves.clone();
    let proves = |from| confirm.proves(from, &w.instance, set, &moves, Faults::Crash, scheme());
    assert!(proves(1));
    assert!(!proves(2), "another worker's certificate proves nothing");
    // One that proves nothing is not asked for again.
    assert_eq!(
        refusal(&voter.handle(1, &confirm)),
        Some(Refusal::Superseded)
    );
    let reply = voter.handle_proven(1, &confirm, true);
    assert_eq!(
        reply,
        HoldReply::Confirmed {
            round: r(7),
            token: token(1),
            holder: lifetime(1)
        }
    );
    // Its own vote, for the rival, stands for nothing from now on.
    assert_eq!(voter.holding(), None);
    assert_eq!(voter.durable().open_tenures(), [tenure(1, 1)]);
}

/// Every lifetime that may hold is alive and none holds: the voters name
/// them in turn, the contender tells each, each lets go, and the contender
/// gets the hold.
#[test]
fn a_contender_gets_past_every_open_tenure_that_nobody_holds() {
    let mut w = Moves::new(&[1, 2, 3, 4, 5], &[1, 2, 3], &[1, 2, 3, 4]);
    // Three rivals got one vote each, and nobody a quorum.
    for v in 1..=3 {
        let voter = &mut w.voters.get_mut(&v).unwrap().0;
        voter.handle(v, &grant(1, v));
        w.signed.insert((v, token(v)), lifetime(v));
    }
    let (mut m, out) = w.mover(ballot(1, 1), &[1, 2, 3], &[1, 2, 3, 4, 5]);
    w.deliver(&mut m, out, |_, _| true);
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    let held = chain[0].may_be_held(Faults::Crash);
    assert_eq!(held.len(), 2, "two sealed, and each names its vote");
    for (id, c) in &mut w.cands {
        c.moved(chain.clone());
        c.set_wish(match *id == 4 {
            true => Wish::Hold,
            false => Wish::Nothing,
        });
    }
    for _ in 0..200 {
        w.tick(4);
    }
    assert!(w.cands[&4].holding().is_some(), "{:?}", w.events);
}

/// A fence that took a move still takes the old set's certificate of an
/// epoch up to the floor: its holder may have no other yet. It refuses one
/// above the floor: no quorum of the old set granted that after the seals.
#[test]
fn a_fence_takes_the_old_set_up_to_the_floor_only() {
    let (w, chain, _) = moved_after_a_race([1, 2]);
    let old = VoterSet::new(Instance::default(), [1, 2, 3].map(|v| Key(v).bytes()));
    let vote = |t: Stamp| {
        let votes = [1, 2].map(|v| {
            let reply = HoldReply::Granted {
                round: r(1),
                token: t,
                holder: lifetime(1),
            };
            sign(v, 1, reply).vote().unwrap()
        });
        Certificate::from_votes(t, lifetime(1), votes.to_vec())
    };
    let mut fence: Fence<u32> = Fence::with_scheme(old, scheme());
    fence.moved(&chain).unwrap();
    // Late: the one the holder had before the move.
    fence.accept(token(1), &vote(token(1)), 1).unwrap();
    // Forged by a quorum of the old set that broke its seal.
    assert!(matches!(
        fence.accept(token(2), &vote(token(2)), 2),
        Err(FenceRefusal::Uncertified(_))
    ));
    let held = w.cands[&1].certificate().unwrap().clone();
    fence.accept(token(1), &held, 3).unwrap();
}

/// A voter that took the new set without its moves, as a first set, knows
/// no floor of it: an install gives it the moves.
#[test]
fn an_install_reaches_a_voter_that_knows_the_set_alone() {
    let mut w = Moves::new(&[1, 2, 3], &[1], &[1]);
    w.rounds(3);
    let t = w.cands[&1].holding().expect("1 holds");
    let (mut m, out) = w.mover(ballot(1, 1), &[1], &[1, 2, 3]);
    w.deliver(&mut m, out, |v, _| v != 3);
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    w.voters.get_mut(&3).unwrap().1 = vec![1, 2, 3];
    let install = MoveRequest::Install { chain };
    assert_eq!(w.ask(3, &install), MoveReply::Installed);
    let voter = &w.voters[&3].0;
    assert_eq!(voter.moving().moves.len(), 1);
    assert_eq!(voter.durable().highest, t);
    assert_eq!(voter.durable().open_tenures(), [tenure(t.epoch, 1)]);
    // Again: nothing changes.
    let before = voter.clone();
    assert_eq!(w.ask(3, &install), MoveReply::Installed);
    assert_eq!(w.voters[&3].0, before);
}

/// A mover's freeze reaches the old set's voter, which promises, and the
/// promise is lost. The mover sends the freeze again, and the voter
/// promises again: the move is made. Planted, the voter refuses the very
/// ballot it promised, and the mover gives the move up, the voter frozen.
#[test]
fn a_freeze_sent_again_is_promised_again() {
    for plant in [false, true] {
        crate::hold::moving::REFUSES_ITS_OWN_FREEZE.with(|p| p.set(plant));
        let mut w = Moves::new(&[1, 2, 3], &[1], &[]);
        let (mut m, mut queue) = w.mover(ballot(1, 9), &[1], &[1, 2, 3]);
        let mut lost = false;
        for _ in 0..40 {
            while !queue.is_empty() {
                let (to, req) = queue.remove(0);
                let reply = w.ask(to, &req);
                if !lost && matches!(reply, MoveReply::Promised { .. }) {
                    lost = true;
                    continue;
                }
                queue.extend(m.handle(to, reply));
            }
            if m.outcome().is_some() {
                break;
            }
            queue = m.tick();
        }
        crate::hold::moving::REFUSES_ITS_OWN_FREEZE.with(|p| p.set(false));
        assert!(lost, "planted {plant}");
        let moved = matches!(m.outcome(), Some(MoveOutcome::Moved { .. }));
        assert_eq!(moved, !plant, "planted {plant}: {:?}", m.outcome());
    }
}

/// A voter that read one voter of four, while three said nothing: that one
/// granted epoch 3 to 11, which never had a quorum, and keeps epoch 2 for
/// 10 as an open tenure. Both may be held, and both are kept: a newer epoch
/// alone ends no tenure. Of one worker, only its newest start counts, and
/// of one start, only its newest epoch.
#[test]
fn a_newer_epoch_alone_ends_no_tenure() {
    use super::super::tenures::{Word, may_be_held};
    let open = [tenure(2, 10)];
    let word = Word {
        vote: Some(tenure(3, 11)),
        released: false,
        open: &open,
    };
    assert_eq!(may_be_held(&[word], 3, 3), [tenure(3, 11), tenure(2, 10)]);
    let later = Tenure {
        token: token(1),
        holder: Holder {
            worker: 11,
            incarnation: 2,
        },
    };
    let open = [tenure(2, 10), tenure(1, 10), later];
    let word = Word {
        vote: Some(tenure(3, 11)),
        released: false,
        open: &open,
    };
    assert_eq!(may_be_held(&[word], 3, 3), [tenure(2, 10), later]);
}

/// The round of the first request of `kind` in `out`.
fn round_of(out: &[Output], kind: fn(&HoldRequest) -> bool) -> Option<RoundId> {
    out.iter().find_map(|o| match o {
        Output::Request(_, req) if kind(req) => Some(req.round()),
        _ => None,
    })
}

fn is_pre_vote(req: &HoldRequest) -> bool {
    matches!(req, HoldRequest::PreVote { .. })
}

fn is_grant(req: &HoldRequest) -> bool {
    matches!(req, HoldRequest::Grant { .. })
}

/// Voters 1, 2 and 3, and 4 to come, with candidate 2 on the first three:
/// 1, better ranked, wants nothing. 2's pre-vote is answered yes by each,
/// and its grant goes out; returns the grant round's outputs.
fn grant_of_2(keeps_ways: bool) -> (Moves, Vec<Output>) {
    let mut w = Moves::new(&[1, 2, 3, 4], &[1, 2, 3], &[1, 2]);
    w.cands.get_mut(&1).unwrap().set_wish(Wish::Nothing);
    let c = w.cands.get_mut(&2).unwrap();
    c.keeps_ways_on_move = keeps_ways;
    let out = c.resume();
    let round = round_of(&out, is_pre_vote).expect("a pre-vote");
    let mut grants = Vec::new();
    for v in [1, 2, 3] {
        let yes = HoldReply::PreVote {
            round,
            refusal: None,
            highest: token(0),
        };
        grants.extend(c.handle(v, sign(v, 2, yes)));
    }
    assert!(round_of(&grants, is_grant).is_some(), "its grant goes out");
    (w, grants)
}

/// Voter `v`'s refusal of 2's grant `round`, naming 1.
fn named(v: WorkerId, round: RoundId) -> SignedReply {
    let reply = HoldReply::Refused {
        round,
        refusal: Refusal::Named { holder: 1 },
        highest: token(0),
    };
    sign(v, 2, reply)
}

/// The set moves from 1, 2 and 3 to all four voters.
fn move_to_four(w: &mut Moves) -> Vec<MoveCertificate> {
    let (mut m, out) = w.mover(ballot(1, 9), &[1, 2, 3], &[1, 2, 3, 4]);
    w.deliver(&mut m, out, |_, _| true);
    let out = m.tick();
    let out = if out.is_empty() { m.tick() } else { out };
    w.deliver(&mut m, out, |_, _| true);
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    chain
}

/// Candidate 2 makes way at every voter that names 1, and is idle; then
/// the set moves. Its pre-votes waited on the old set's word, which
/// counts no more: it asks again on the new set, and holds. Planted, it
/// keeps making way across the move, and waits for good.
fn makes_way_then_moves(keeps_ways: bool) -> Option<Stamp> {
    let (mut w, grants) = grant_of_2(keeps_ways);
    let round = round_of(&grants, is_grant).unwrap();
    let c = w.cands.get_mut(&2).unwrap();
    for v in [1, 2, 3] {
        c.handle(v, named(v, round));
    }
    assert!(c.is_idle(), "the grant failed");
    assert!(!c.made_way_at().is_empty(), "it made way");
    assert!(c.resume().is_empty(), "it waits for a voter's word");
    let chain = move_to_four(&mut w);
    let out = w.cands.get_mut(&2).unwrap().moved(chain);
    w.run(2, out);
    w.rounds(3);
    w.cands[&2].holding()
}

#[test]
fn a_move_ends_the_wait_of_an_idle_member_that_made_way() {
    assert!(makes_way_then_moves(false).is_some(), "2 holds");
    assert_eq!(makes_way_then_moves(true), None, "planted, 2 waits");
}

/// Candidate 2's grant is refused by voter 1, which names 1; voter 1 then
/// answers 2's pre-vote again, which says more already. The set moves
/// during the grant round, which starts again on the new set and fails
/// there, each voter having seen a newer epoch. 2 makes way nowhere, asks again
/// and holds. Planted, the move keeps where it made way, the answer is
/// lost with the old round, and 2 waits for a word from voter 1 that came
/// already. Returns what 2 holds.
fn answered_then_moves(keeps_ways: bool) -> Option<Stamp> {
    let (mut w, grants) = grant_of_2(keeps_ways);
    let round = round_of(&grants, is_grant).unwrap();
    let pre_vote = RoundId {
        seq: round.seq - 1,
        ..round
    };
    let c = w.cands.get_mut(&2).unwrap();
    c.handle(1, named(1, round));
    assert_eq!(c.made_way_at(), &BTreeSet::from([1]));
    let again = HoldReply::PreVote {
        round: pre_vote,
        refusal: None,
        highest: token(0),
    };
    c.handle(1, sign(1, 2, again));
    let chain = move_to_four(&mut w);
    let c = w.cands.get_mut(&2).unwrap();
    let out = c.moved(chain);
    let round = round_of(&out, is_grant).expect("the grant goes on, anew");
    let mut after = Vec::new();
    for v in [1, 2, 3, 4] {
        let stale = HoldReply::Refused {
            round,
            refusal: Refusal::Stale,
            highest: token(5),
        };
        after.extend(c.handle(v, sign(v, 2, stale)));
    }
    assert!(!c.is_attempting(), "the grant failed");
    w.run(2, after);
    w.rounds(3);
    w.cands[&2].holding()
}

#[test]
fn a_move_during_a_grant_round_ends_the_wait_where_a_voter_answered() {
    assert!(
        answered_then_moves(false).is_some(),
        "2 asks again, and holds"
    );
    assert_eq!(answered_then_moves(true), None, "planted, 2 waits");
}

/// Holder 1 releases while voter 3 has promised a move: 1 and 2 take the
/// release, and 3 refuses it, keeping the epoch for 1. Once the move is
/// installed and 1 takes it, the release goes to 3 again. Planted, it does
/// not, and 3 keeps an epoch its holder let go. Returns whether 3 keeps it.
fn release_refused_for_a_move(leaves: bool) -> bool {
    let mut w = Moves::new(&[1, 2, 3, 4], &[1, 2, 3], &[1, 2]);
    w.cands.get_mut(&2).unwrap().set_wish(Wish::Nothing);
    w.rounds(3);
    let t = w.cands[&1].holding().expect("1 holds");
    let (mut m, out) = w.mover(ballot(1, 9), &[1, 2, 3], &[1, 2, 3, 4]);
    w.deliver(&mut m, out, |v, r| match r {
        MoveRequest::Look { .. } => true,
        MoveRequest::Freeze { .. } => v == 3,
        _ => false,
    });
    assert!(w.voters[&3].0.moving().frozen(), "3 promised the move");
    let c = w.cands.get_mut(&1).unwrap();
    c.leaves_frozen_releases = leaves;
    c.set_wish(Wish::Nothing);
    let out = c.release();
    w.events.clear();
    w.run(1, out);
    assert!(w.cands[&1].is_idle(), "a quorum took the release");
    for v in [1, 2] {
        assert!(w.voters[&v].0.durable().released, "voter {v}");
    }
    assert!(!w.voters[&3].0.durable().released, "3 refused it");
    let out = m.tick();
    let out = if out.is_empty() { m.tick() } else { out };
    w.deliver(&mut m, out, |_, _| true);
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    assert_eq!(w.voters[&3].1, [1, 2, 3, 4]);
    let out = w.cands.get_mut(&1).unwrap().moved(chain);
    w.run(1, out);
    let d = w.voters[&3].0.durable();
    assert_eq!(d.highest, t);
    !d.released
}

#[test]
fn a_release_refused_for_a_move_goes_again_once_the_move_is_taken() {
    assert!(!release_refused_for_a_move(false), "3 takes the release");
    assert!(release_refused_for_a_move(true), "planted, 3 keeps it");
}

/// Holder 1 releases as the set moves from 1 to 3 to 1 to 4, and takes the
/// move before any voter took the release: the release goes on the new set
/// under a new round. Voter 4 is out of reach, and the others take it.
/// The release is the last one under its new round too, so it goes to 4
/// once 4 is back, and 4 keeps no epoch that its holder let go. Before, it
/// stayed the last release under the old round, and 4 never heard of it:
/// a waiter there, behind the epoch kept for 1, waited for ever.
#[test]
fn a_release_moved_to_a_new_set_goes_again_to_a_voter_out_of_reach() {
    let mut w = Moves::new(&[1, 2, 3, 4], &[1, 2, 3], &[1, 2]);
    w.cands.get_mut(&2).unwrap().set_wish(Wish::Nothing);
    w.rounds(3);
    let t = w.cands[&1].holding().expect("1 holds");
    let (mut m, out) = w.mover(ballot(1, 9), &[1, 2, 3], &[1, 2, 3, 4]);
    w.deliver(&mut m, out, |_, _| true);
    let out = m.tick();
    let out = if out.is_empty() { m.tick() } else { out };
    w.deliver(&mut m, out, |_, _| true);
    let Some(MoveOutcome::Moved { chain }) = m.outcome() else {
        panic!("the move ended {:?}", m.outcome());
    };
    let c = w.cands.get_mut(&1).unwrap();
    c.set_wish(Wish::Nothing);
    let _on_the_old_set = c.release();
    let out = c.moved(chain);
    let to_four = |o: &Output| matches!(o, Output::Request(4, _));
    let round = match out.iter().find(|o| to_four(o)) {
        Some(Output::Request(_, request)) => request.round(),
        _ => panic!("the release goes to 4: {out:?}"),
    };
    let mut gone = c.unreachable(4, round);
    gone.extend(out.into_iter().filter(|o| !to_four(o)));
    w.run(1, gone);
    assert!(w.cands[&1].is_idle(), "a quorum took the release");
    // A voter that took the epoch in by the move, and no grant of it,
    // keeps it as an open tenure until it hears of its release.
    let kept = |w: &Moves| (w.voters[&4].0.durable().open.iter()).any(|o| o.tenure.token == t);
    assert!(kept(&w), "4 did not hear of it");
    let out = w.cands.get_mut(&1).unwrap().voter_back(4);
    assert!(
        out.iter().any(to_four),
        "the release goes to 4 again: {out:?}"
    );
    w.run(1, out);
    let d = w.voters[&4].0.durable();
    assert_eq!(d.highest, t);
    assert!(d.released, "4 took the release");
    assert!(!kept(&w), "4 keeps no epoch that its holder let go");
}
