//! Handovers, and the epochs that contenders keep for the handovers they
//! ask for: a holder hands the hold to a successor, or releases it.

use super::*;

#[test]
fn a_planned_handover_has_no_gap() {
    let mut w = World::new(&[(10, 0), (20, 1), (30, 2)]);
    w.rounds(3);
    let (_, old) = w.holders()[0];
    w.take_events();
    // To the best-ranked of the others: one that ranks before the
    // successor and wants the hold would have it next.
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(20));
    assert!(w.cands[&10].holding().is_none(), "the holder stops first");
    let mut v = w.voters[&1].clone();
    w.run(10, out);
    let events = w.take_events();
    assert!(events.contains(&(
        10,
        HoldEvent::Stopped {
            token: old,
            reason: StopReason::HandingOver {
                successor: lifetime(20)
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
    assert_eq!((handed.0, handed.1), (old, lifetime(20)));
    // The successor holds the next epoch at once, under the certificate
    // the former holder gathered, with no attempt of its own.
    assert_eq!(w.holders(), vec![(20, next)]);
    let acquired = events
        .iter()
        .find_map(|(id, e)| match e {
            HoldEvent::Acquired { token, certificate } if *id == 20 => {
                Some((*token, certificate.clone()))
            }
            _ => None,
        })
        .expect("the successor acquired");
    assert_eq!(acquired, (next, handed.2.clone()));
    assert_eq!(w.cands[&20].certificate(), Some(&handed.2));
    assert!(
        handed
            .2
            .verify_by_worker(&Instance::default(), &[1, 2, 3], Faults::Crash, scheme())
            .is_ok()
    );
    assert!(
        !events
            .iter()
            .any(|(id, e)| *id == 20 && matches!(e, HoldEvent::Stopped { .. }))
    );
    // A voter that takes the handover grants the next epoch to the
    // successor, and refuses others while the successor lives.
    let handover = HoldRequest::Release {
        round: r(50),
        token: old,
        successor: Some(lifetime(20)),
        version: 0,
        waits: false,
    };
    assert_eq!(
        v.handle(10, &handover),
        HoldReply::Granted {
            round: r(50),
            token: next,
            holder: lifetime(20)
        }
    );
    // A copy of the request gets the same vote again.
    assert!(matches!(
        v.vote(10, &handover, false),
        Vote {
            reply: HoldReply::Granted { token, holder, .. },
            store: None,
        } if token == next && holder == lifetime(20)
    ));
    assert_eq!(
        refusal(&v.handle(30, &pre_vote(1))),
        Some(Refusal::Held { holder: 20 })
    );
    v.verdict(20, Verdict::Dead);
    assert_eq!(refusal(&v.handle(30, &pre_vote(1))), None);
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
        waits: false,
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
    w.owed(2);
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
    let out = w.cands.get_mut(&30).unwrap().resume();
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
    for _ in 0..6 {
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
    let out = w.cands.get_mut(&30).unwrap().resume();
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
    assert!(w.cands[&30].is_attempting(), "it asks again, and waits");
    // No longer wanting the hold, it releases the epoch it asked for.
    w.cands.get_mut(&30).unwrap().set_wish(Wish::Nothing);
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

/// 10 asks while voter 1 is out of its reach. 20, which ranks after it,
/// tells it that voter 2 named it, with the epoch that voter kept then, the
/// dead holder's: 10 does not hold it, and may have to release it. 10's
/// grant then fails at voter 2, which 30 holds now, and 10 claims 30's
/// hold: it keeps the epoch it asked for, for 30's handover, as if no
/// `back` had come, and does not release it.

#[test]
fn a_contender_keeps_its_epoch_for_a_handover_after_a_back_of_an_older_one() {
    let mut c = HoldCandidate::new(10, 1, config(), 1);
    let pre_vote = |round, refusal, e| HoldReply::PreVote {
        round,
        refusal,
        highest: token(e),
    };
    c.voters_out_of_reach([1].into());
    c.resume();
    c.unreachable(1, r(1));
    c.handle(
        3,
        sign(3, 10, pre_vote(r(1), Some(Refusal::Held { holder: 9 }), 1)),
    );
    c.handle(2, sign(2, 10, pre_vote(r(1), None, 1)));
    let back = PeerMessage::Back {
        rank: 2,
        version: 0,
        incarnation: 1,
        token: token(1),
        claims: true,
    };
    c.handle_peer(20, back);
    // Voter 3 knows of epoch 2 by now, which 30 took at voter 2 since.
    let out = c.handle(3, sign(3, 10, pre_vote(r(1), None, 2)));
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::Grant { token: t, .. }) if *t == token(3))),
        "{out:?}"
    );
    c.unreachable(1, r(2));
    let granted = HoldReply::Granted {
        round: r(2),
        token: token(3),
        holder: lifetime(10),
    };
    c.handle(3, sign(3, 10, granted));
    let refused = HoldReply::Refused {
        round: r(2),
        refusal: Refusal::Held { holder: 30 },
        highest: token(2),
    };
    let out = c.handle(2, sign(2, 10, refused));
    assert!(
        out.iter()
            .any(|o| matches!(o, Output::Peer(30, PeerMessage::Back { claims: true, .. }))),
        "{out:?}"
    );
    assert!(
        !out.iter()
            .any(|o| matches!(o, Output::Request(_, HoldRequest::Release { .. }))),
        "10 keeps epoch 3 for 30's handover: {out:?}"
    );
}

/// 20 holds nothing, and 10, which ranks first, tells it that a voter
/// keeps epoch 3 for it. 20 releases it; the release finds no way to voter
/// 3, and 20 tells 10 so.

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
            claims: true,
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
            back: false,
            failed: false,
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
    // Then voter 3 is slow instead. 30 asks: voter 1 says yes, voter 2
    // names 10, and the attempt waits for voter 3.
    w.down.clear();
    w.slow.insert(3);
    w.cands.remove(&10);
    let mut c = HoldCandidate::new(30, 1, config(), 0);
    let asked = c.resume();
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
            back: false,
            failed: false,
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
    let asked = c.resume();
    assert!(c.is_attempting());
    let out = c.handle_peer(
        10,
        PeerMessage::TakeOver {
            token: next,
            certificate: Some(certificate),
            version: 0,
            back: false,
            failed: false,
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
    c.set_wish(Wish::Nothing);
    c.handle_peer(
        20,
        PeerMessage::Back {
            rank: 2,
            version: 0,
            incarnation: 1,
            token: old,
            claims: true,
        },
    );
    assert!(c.is_releasing());
    c.set_wish(Wish::Hold);
    c.handle_peer(
        10,
        PeerMessage::TakeOver {
            token: next,
            certificate: Some(certificate),
            version: 0,
            back: false,
            failed: false,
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
    let mut c30 = HoldCandidate::new(30, 1, config(), 1_000);
    c30.set_wish(Wish::Nothing);
    w.cands.insert(30, c30);
    w.take_events();
    // 20 waits, held up by 10. The voters tell it that 30 holds now, and
    // it tells 30 so with the newest epoch it knows; 30, idle, releases
    // it, and 20 holds a newer epoch.
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.lose_take_overs = true;
    w.run(10, out);
    w.cands.remove(&10);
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
            0,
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
            back: false,
            failed: false,
        },
    );
    assert_eq!(c30.holding(), None);
}

#[test]
fn a_holder_gives_way_only_to_a_claim() {
    let back = |claims| PeerMessage::Back {
        rank: 0,
        version: 0,
        incarnation: 1,
        token: token(1),
        claims,
    };
    let mut w = World::new(&[(20, 1)]);
    w.rounds(5);
    let (_, held) = w.holders()[0];
    let holder = w.cands.get_mut(&20).unwrap();
    assert_eq!(holder.handle_peer(10, back(false)), vec![]);
    assert_eq!(holder.holding(), Some(held));
    holder.handle_peer(10, back(true));
    assert!(holder.is_handing_over());
}

#[test]
fn a_holder_gives_way_to_no_claim_from_behind_its_state_version() {
    for (version, gives_way) in [(4, false), (5, true)] {
        let mut w = World::new(&[(20, 1)]);
        w.cands.get_mut(&20).unwrap().set_version(5);
        w.rounds(5);
        let holder = w.cands.get_mut(&20).unwrap();
        assert!(holder.holding().is_some());
        let back = PeerMessage::Back {
            rank: 0,
            version,
            incarnation: 1,
            token: token(1),
            claims: true,
        };
        holder.handle_peer(10, back);
        assert_eq!(holder.is_handing_over(), gives_way, "version {version}");
    }
}

/// Voter 3 missed the handover from 10 to 30 and still names 10. A
/// contender that 10 blocks this way tells it the epoch which voter 3 keeps
/// for it, and not the newest it knows: that one is 30's.

#[test]
fn a_contender_names_the_epoch_that_is_kept_for_the_member_it_tells() {
    let mut w = World::new(&[(10, 0), (30, 2)]);
    w.rounds(3);
    let (_, old) = w.holders()[0];
    w.down.insert(3);
    let out = w.cands.get_mut(&10).unwrap().hand_over(lifetime(30));
    w.run(10, out);
    assert_eq!(w.holders(), vec![(30, next_token(old))]);
    let mut c = HoldCandidate::new(20, 1, config(), 1);
    c.set_wish(Wish::Hold);
    // Voters 1 and 2 answer first: the contender knows the newer epoch
    // when voter 3, which missed the handover, names 10.
    let mut told = BTreeMap::new();
    let mut out: std::collections::VecDeque<Output> = c.ask_now().into();
    while let Some(o) = out.pop_front() {
        match o {
            Output::Request(v, request) => {
                let reply = w.voters.get_mut(&v).unwrap().handle(20, &request);
                out.extend(c.handle(v, sign(v, 20, reply)));
            }
            Output::Peer(to, PeerMessage::Back { token, .. }) => {
                told.insert(to, token);
            }
            _ => {}
        }
    }
    assert_eq!(told, BTreeMap::from([(10, old), (30, next_token(old))]));
}

#[test]
fn a_refused_attempt_claims_only_what_its_program_waits_for() {
    for wish in [Wish::Nothing, Wish::Attempt, Wish::Hold] {
        let mut w = World::new(&[(20, 1)]);
        w.rounds(5);
        // 10 ranks first, and asks while 20 holds.
        let mut c = HoldCandidate::new(10, 1, config(), 0);
        let asked = c.ask_now();
        c.set_wish(wish);
        w.cands.insert(10, c);
        w.run(10, asked);
        let expected = match wish {
            Wish::Hold => 10,
            _ => 20,
        };
        assert_eq!(w.holders()[0].0, expected, "{wish:?}");
    }
}

#[test]
fn a_take_over_needs_a_valid_certificate_for_this_lifetime() {
    let votes = |token: Stamp, holder: Holder, voters: &[WorkerId]| {
        Certificate::from_votes(
            token,
            holder,
            voters
                .iter()
                .map(|&v| SignedVote::sign(&Instance::default(), 0, token, holder, 0, &Key(v))),
        )
    };
    let take = |c: &mut HoldCandidate, certificate: Certificate| {
        c.handle_peer(
            10,
            PeerMessage::TakeOver {
                token: certificate.token,
                certificate: Some(certificate),
                version: 0,
                back: false,
                failed: false,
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

/// Member 10, in its second lifetime and first in rank, asks on a `back`
/// of member 11. Voters 1 and 2 keep epoch 2 for 11, and voter 3 voted
/// epoch 3 to 10 in a handover from 11 whose take-over has not come. The
/// attempt waits, and its round is returned.
fn waiting_on_member_11() -> (HoldCandidate, RoundId) {
    let mut c = HoldCandidate::new(10, 2, config(), 0);
    let told = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: 1,
        token: token(1),
        claims: true,
    };
    let out = c.handle_peer(11, told);
    let round = match requests(out).get(&1) {
        Some(HoldRequest::PreVote { round, .. }) => *round,
        other => panic!("the member asks, not {other:?}"),
    };
    let held = |holder, epoch| HoldReply::PreVote {
        round,
        refusal: Some(Refusal::Held { holder }),
        highest: token(epoch),
    };
    for v in [1, 2, 3] {
        c.handle(v, sign(v, 10, held(11, 2)));
    }
    c.handle(3, sign(3, 10, held(10, 3)));
    assert!(c.is_attempting());
    assert_eq!(c.waits_at().map(|(r, _)| r), Some(round));
    (c, round)
}

/// The `back`s that `out` sends to member 11.
fn backs_to_11(out: &[Output]) -> usize {
    (out.iter())
        .filter(|o| matches!(o, Output::Peer(11, PeerMessage::Back { .. })))
        .count()
}

/// A member whose attempt waits at voters that keep an epoch for another
/// member hears from that member that no handover comes, of the very
/// epoch the voters keep. Its pre-vote waits there for that member's
/// release, the event the refusals named, and it asks nobody anew. Asked
/// anew, the voters would name the other member again, this one would
/// tell it again, and it would answer the same, without end, as a round
/// of the hold model once did for as long as the release was late. Nor
/// does the waiting member tell the other of that epoch again in the
/// round, which would only bring the same word back.
#[test]
fn a_word_that_no_handover_comes_starts_nothing() {
    let (mut c, round) = waiting_on_member_11();
    assert_eq!(
        backs_to_11(&c.holder_heard(11)),
        1,
        "told again before the word"
    );
    let no_handover = PeerMessage::TakeOver {
        token: token(2),
        certificate: None,
        version: 0,
        back: true,
        failed: false,
    };
    let out = c.handle_peer(11, no_handover);
    assert!(
        out.iter()
            .all(|o| !matches!(o, Output::Request(..) | Output::Withdraw(..))),
        "the attempt waits, and sends nothing of {out:?}"
    );
    assert_eq!(c.waits_at().map(|(r, _)| r), Some(round));
    assert_eq!(
        backs_to_11(&c.holder_heard(11)),
        0,
        "not told again after the word"
    );
}

/// The same member hears instead that 11's handover to it failed, by a
/// take-over without a certificate of the epoch after 11's, with `failed`.
/// Voter 3 voted for that handover and answered the pre-vote that waited
/// there, so the member asks anew in a round of its own.
#[test]
fn a_handover_that_failed_starts_a_new_round() {
    let (mut c, round) = waiting_on_member_11();
    let failed = PeerMessage::TakeOver {
        token: token(3),
        certificate: None,
        version: 0,
        back: true,
        failed: true,
    };
    let out = c.handle_peer(11, failed);
    assert!(
        (out.iter()).any(|o| matches!(o, Output::Withdraw(..))),
        "the old round is withdrawn in {out:?}"
    );
    match requests(out).get(&1) {
        Some(HoldRequest::PreVote { round: asked, .. }) => assert_ne!(*asked, round),
        other => panic!("the member asks anew, not {other:?}"),
    }
}

/// A holder that hands the hold to a member, and hears that member claim
/// it while the handover round is under way, tells it nothing. The
/// handover's own take-over, with or without a certificate, follows, and
/// a word that no handover comes would say otherwise.
#[test]
fn a_successor_hears_nothing_while_the_handover_to_it_is_under_way() {
    let mut w = World::new(&[(10, 0), (20, 1)]);
    w.rounds(3);
    let (_, held) = w.holders()[0];
    let c10 = w.cands.get_mut(&10).unwrap();
    c10.hand_over(lifetime(20));
    let claim = PeerMessage::Back {
        rank: 1,
        version: 0,
        incarnation: lifetime(20).incarnation,
        token: held,
        claims: true,
    };
    let out = c10.handle_peer(20, claim);
    assert!(
        !(out.iter()).any(|o| matches!(o, Output::Peer(20, PeerMessage::TakeOver { .. }))),
        "no word to the successor in {out:?}"
    );
}
