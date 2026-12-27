//! A worker that lost its state catches up from every worker the group
//! listed, also from one that is away and declared dead meanwhile: that one
//! may come back holding a write that no other worker kept. And while a
//! worker catches up, its hold voter cannot vote yet: it keeps what it is
//! asked, and decides it once it can, or refuses it once it cannot come to
//! with the workers in reach.

use std::sync::atomic::Ordering;

use super::*;
use crate::machines::pins;
use crate::wire::{Frame, HoldMessage, HoldRefusal, HoldReply, HoldRequest, PinsMessage};

impl Group {
    async fn holder_comes_back(self) {
        let world = &self.world;
        let mark = Value::Int(7);
        for machine in 1..=3 {
            self.start(machine).await;
        }
        self.whole().await;
        let marks = |w: &Worker| w.register("marks").unwrap();
        let (one, two) = (self.worker(1).unwrap(), self.worker(2).unwrap());

        // Workers 2 and 3 take the write; worker 1 never hears of the key.
        world.cut(1, 2);
        world.cut(1, 3);
        marks(&two).put(b"k", &mark, vec![]).await.unwrap();
        world.heal(1, 2);
        world.heal(1, 3);

        // Worker 3 loses its directory, and starts again while worker 2 is
        // cut off and still listed.
        self.crash(3);
        world.set_files(3, BTreeMap::new());
        world.cut(1, 2);
        world.cut(2, 3);
        self.start(3).await;
        let three = self.worker(3).unwrap();
        let listed = (three.admitted()).map_or(Vec::new(), |a| a.members.clone());
        assert!(listed.contains(&two.id()), "seed {}: {listed:?}", self.seed);
        let away = |w: &Worker| !w.peers().contains(&two.id());
        self.until("workers 1 and 3 declare worker 2 dead", || {
            away(&one) && away(&three)
        })
        .await;

        // Worker 3 waits for worker 2, however long it is away: it is the
        // only one that can list the key. Counted in its rounds of
        // membership: twice those of a dead verdict, and ten more.
        let round = || (three.mesh()).with_membership(|m| m.round()).unwrap_or(0);
        let wait = 2 * noxerve_membership::Config::default().suspicion_rounds(3) + 10;
        let from = round();
        self.until("worker 3 has had its rounds", || round() >= from + wait)
            .await;
        assert!(three.is_catching_up(), "seed {}", self.seed);

        // Worker 2 comes back with the write, and every read finds it.
        world.heal(1, 2);
        world.heal(2, 3);
        self.whole().await;
        self.until("worker 3 has caught up", || !three.is_catching_up())
            .await;
        for w in [&one, &three] {
            let got = marks(w).get(b"k").await.unwrap().map(|r| r.value);
            assert_eq!(got, Some(mark.clone()), "seed {}", self.seed);
        }
    }
}

/// A write that workers 2 and 3 took, and that worker 1 never heard of.
/// Worker 3 loses its directory and catches up while worker 2 is cut off
/// and declared dead: it waits for worker 2, and once that one is back, the
/// write is read.
#[test]
fn a_catch_up_waits_for_a_worker_declared_dead_that_comes_back_with_a_write() {
    let (seeds, _) = seeds();
    for seed in seeds {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.holder_comes_back());
    }
}

/// Whether the frame is a pre-vote of the hold.
fn pre_vote(f: &Frame) -> bool {
    let Frame::Hold(h) = f else { return false };
    let HoldMessage::Request { request, .. } = &h.message else {
        return false;
    };
    matches!(request, HoldRequest::PreVote { .. })
}

/// Workers 2 and 3 join worker 1, and their catch-ups wait for 1's answer:
/// 1 is slow to read its pins. Worker 1 tries for the hold on the
/// three. Its own voter votes; the other two cannot vote yet, answer
/// nothing, and keep 1's pre-vote. The attempt waits for them, without a
/// deadline of its own: a caller that gives up drops it. Once their
/// catch-ups end, each decides the pre-vote it kept, and the attempt gets
/// the hold with one pre-vote to each, asked no more.
#[test]
fn an_attempt_that_voters_catching_up_keep_gets_the_hold_once_they_vote() {
    for seed in 1..=4 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.start(1).await;
            let slow = group.worker(1).unwrap().mesh().state.slow_answers.clone();
            slow.send_replace(true);
            let pre_votes = Arc::new(Mutex::new(BTreeMap::<u64, usize>::new()));
            let counts = pre_votes.clone();
            group.world.hold(move |from, to, f| {
                if from == 1 && pre_vote(f) {
                    *counts.lock().unwrap().entry(to).or_default() += 1;
                }
                false
            });
            group.start(2).await;
            group.start(3).await;
            let one = group.worker(1).unwrap();
            group
                .until("worker 1 sees the three", || one.peers().len() == 3)
                .await;
            let hold = one.hold("lead").unwrap();
            let done = Arc::new(Mutex::new(None));
            let (ends, asks) = (done.clone(), hold.clone());
            group.world.spawn(async move {
                let got = asks.try_acquire().await;
                *ends.lock().unwrap() = Some(got);
            });
            let lead = |m: u64| group.worker(m).unwrap().mesh().holds["lead"].clone();
            let kept = || {
                [2, 3]
                    .iter()
                    .all(|&m| lead(m).kept_requests() == [one.id()])
            };
            group.until("workers 2 and 3 keep 1's pre-vote", kept).await;
            assert!(done.lock().unwrap().is_none(), "seed {seed}: ended early");
            slow.send_replace(false);
            for _ in 0..600 {
                if done.lock().unwrap().is_some() {
                    break;
                }
                group.world.sleep(millis(100)).await;
            }
            let got = done.lock().unwrap().take();
            assert!(matches!(got, Some(Ok(_))), "seed {seed}: {got:?}");
            let asked = pre_votes.lock().unwrap().clone();
            assert_eq!(asked, BTreeMap::from([(2, 1), (3, 1)]), "seed {seed}");
        });
    }
}

/// Voter 3 of `{1, 2, 3}` loses its directory while 3 is down, and 1 goes
/// down for good before 3 is back: 3 cannot vote yet, and cannot come to,
/// as its worker's catch-up and its recovery wait for 1. It refuses 2's
/// attempt with `recovering`, where one that may still come to vote says
/// nothing: the attempt ends, without a deadline of its own, and the
/// voter keeps nothing to decide later.
#[test]
fn a_voter_that_cannot_come_to_vote_with_the_workers_in_reach_refuses() {
    for seed in 1..=4 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            group.caught_up().await;
            let lead = |m: u64| group.worker(m).unwrap().hold("lead").unwrap();
            lead(1).acquire().await.unwrap();
            lead(1).release().await.unwrap();
            assert_eq!(lead(1).voters().map(|v| v.len()), Some(3), "seed {seed}");
            // Worker 3 is declared dead before it comes back. A worker left
            // alone accuses nobody, so 1's death is declared once 3 is back.
            let (one, two) = (group.worker(1).unwrap(), group.worker(2).unwrap());
            group.crash(3);
            group.world.set_files(3, BTreeMap::new());
            let pair = |w: &Worker, a: &Worker, b: &Worker| {
                let mut ids = vec![a.id(), b.id()];
                ids.sort_unstable();
                w.peers() == ids
            };
            let apart = || pair(&one, &one, &two) && pair(&two, &one, &two);
            group
                .until("workers 1 and 2 declare worker 3 dead", apart)
                .await;
            group.crash(1);
            group.start(3).await;
            let three = group.worker(3).unwrap();
            let both = || pair(&two, &two, &three) && pair(&three, &two, &three);
            group
                .until("workers 2 and 3 see each other alone", both)
                .await;
            let done = Arc::new(Mutex::new(None));
            let (ends, hold) = (done.clone(), lead(2));
            group.world.spawn(async move {
                *ends.lock().unwrap() = Some(hold.try_acquire().await);
            });
            let ended = || done.lock().unwrap().is_some();
            group.until("worker 2's attempt ends", ended).await;
            let got = done.lock().unwrap().take();
            assert!(matches!(got, Some(Err(_))), "seed {seed}: {got:?}");
            let kept = three.mesh().holds["lead"].kept_requests();
            assert!(kept.is_empty(), "seed {seed}: {kept:?}");
        });
    }
}

/// Worker 2 holds on `{1, 2, 3}`. Voter 3 loses its directory while 3 is
/// down, and 1 goes down before 3 is back, as in the test before: 3 cannot
/// come to vote. Worker 2 releases, and 3 refuses the release with
/// `recovering`, but keeps it: 2 counts it as one that has not answered,
/// and nothing else would tell 2 once it can vote, as no link to it closes.
/// Worker 1 starts again, 3 recovers, and answers the release it kept.
/// Planted, it keeps nothing, and answers the release never.
#[test]
fn a_voter_that_refused_a_release_as_recovering_answers_it_once_it_can() {
    for plant in [false, true] {
        let world = World::new(1);
        let group = Group::new(1, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            group.caught_up().await;
            let lead = |m: u64| group.worker(m).unwrap().hold("lead").unwrap();
            lead(2).acquire().await.unwrap();
            assert_eq!(lead(2).voters().map(|v| v.len()), Some(3));
            // The release rounds 2 sends 3, and what 3 answers them:
            // whether each answer is `recovering`.
            let rounds = Arc::new(Mutex::new(Vec::new()));
            let answers = Arc::new(Mutex::new(Vec::new()));
            let (asked, told) = (rounds.clone(), answers.clone());
            group.world.hold(move |from, to, f| {
                let Frame::Hold(h) = f else { return false };
                match (&h.message, (from, to)) {
                    (
                        HoldMessage::Request {
                            request: HoldRequest::Release { round, .. },
                            ..
                        },
                        (2, 3),
                    ) => asked.lock().unwrap().push(*round),
                    (HoldMessage::Reply { reply, .. }, (3, 2)) => {
                        let (round, recovering) = match reply {
                            HoldReply::Released { round } => (round, false),
                            HoldReply::Refused { round, refusal, .. } => {
                                (round, *refusal == HoldRefusal::Recovering)
                            }
                            _ => return false,
                        };
                        if asked.lock().unwrap().contains(round) {
                            told.lock().unwrap().push(recovering);
                        }
                    }
                    _ => {}
                }
                false
            });
            let (one, two) = (group.worker(1).unwrap(), group.worker(2).unwrap());
            group.crash(3);
            group.world.set_files(3, BTreeMap::new());
            let pair = |w: &Worker, a: &Worker, b: &Worker| {
                let mut ids = vec![a.id(), b.id()];
                ids.sort_unstable();
                w.peers() == ids
            };
            let apart = || pair(&one, &one, &two) && pair(&two, &one, &two);
            group
                .until("workers 1 and 2 declare worker 3 dead", apart)
                .await;
            group.crash(1);
            group.start(3).await;
            let three = group.worker(3).unwrap();
            let rt = three.mesh().holds["lead"].clone();
            rt.forgets_refused.store(plant, Ordering::SeqCst);
            let both = || pair(&two, &two, &three) && pair(&three, &two, &three);
            group
                .until("workers 2 and 3 see each other alone", both)
                .await;
            let released = Arc::new(Mutex::new(false));
            let (done, hold) = (released.clone(), lead(2));
            group.world.spawn(async move {
                let _ = hold.release().await;
                *done.lock().unwrap() = true;
            });
            let refused = || answers.lock().unwrap().contains(&true);
            group
                .until("voter 3 refuses the release as recovering", refused)
                .await;
            assert_eq!(rt.kept_requests().contains(&two.id()), !plant);
            group.start(1).await;
            let recovered = || !rt.is_lost();
            group.until("voter 3 recovers", recovered).await;
            let answered = || answers.lock().unwrap().contains(&false);
            if plant {
                group
                    .until("worker 2's release ends", || *released.lock().unwrap())
                    .await;
                assert!(!answered(), "planted");
            } else {
                group
                    .until("voter 3 answers the release it kept", answered)
                    .await;
            }
        });
    }
}

/// As in the test before, voter 3 cannot come to vote, and refuses worker
/// 2's release as `recovering`, but keeps it. Each event that may leave
/// it unable to vote, as an answer to its recovery that does not end it,
/// answers its kept requests only if one is not refused yet: the release
/// it refused already waits on, and is not decided again. Before, each
/// such event answered all that wait for the voter once more, and the
/// answers could bring the event back, so that one worker ran on with the
/// clock standing still.
#[test]
fn a_release_refused_as_recovering_is_not_answered_again_while_the_voter_cannot_vote() {
    let world = World::new(1);
    let group = Group::new(1, &world);
    world.run(async move {
        for machine in 1..=3 {
            group.start(machine).await;
        }
        group.whole().await;
        group.caught_up().await;
        let lead = |m: u64| group.worker(m).unwrap().hold("lead").unwrap();
        lead(2).acquire().await.unwrap();
        let (one, two) = (group.worker(1).unwrap(), group.worker(2).unwrap());
        group.crash(3);
        group.world.set_files(3, BTreeMap::new());
        let pair = |w: &Worker, a: &Worker, b: &Worker| {
            let mut ids = vec![a.id(), b.id()];
            ids.sort_unstable();
            w.peers() == ids
        };
        let apart = || pair(&one, &one, &two) && pair(&two, &one, &two);
        group
            .until("workers 1 and 2 declare worker 3 dead", apart)
            .await;
        group.crash(1);
        group.start(3).await;
        let three = group.worker(3).unwrap();
        let (rt, mesh) = (three.mesh().holds["lead"].clone(), three.mesh().clone());
        let both = || pair(&two, &two, &three) && pair(&three, &two, &three);
        group
            .until("workers 2 and 3 see each other alone", both)
            .await;
        let hold = lead(2);
        group.world.spawn(async move {
            let _ = hold.release().await;
        });
        let refused = || rt.refused_kept() == [two.id()];
        group
            .until(
                "voter 3 refuses the release as recovering and keeps it",
                refused,
            )
            .await;
        // The events that may leave it unable to vote, one after another,
        // as answers to its recovery that do not end it come.
        let woken = rt.woken();
        for _ in 0..8 {
            rt.refuse_kept_if_unable(&mesh);
        }
        assert_eq!(rt.woken(), woken, "the refused release answered again");
        assert_eq!(rt.refused_kept(), [two.id()]);
    });
}

/// Worker 2's catch-up asks worker 1, whose answer is slow. A link to 1
/// opens while 2's question still looks for a way, and only then does the
/// send fail: the link came before the question was marked not sent. The
/// question goes again over that link, with no other event; before, it
/// waited for a link that had already come, and the catch-up never ended.
#[test]
fn a_question_whose_send_fails_after_a_link_opened_goes_over_that_link() {
    for seed in 1..=4 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.start(1).await;
            let slow = group.worker(1).unwrap().mesh().state.slow_answers.clone();
            slow.send_replace(true);
            let queries = Arc::new(Mutex::new(0));
            let counts = queries.clone();
            group.world.hold(move |from, to, f| {
                if (from, to) == (2, 1) && matches!(f, Frame::Pins(PinsMessage::Query { .. })) {
                    *counts.lock().unwrap() += 1;
                }
                false
            });
            group.start(2).await;
            let (one, two) = (group.worker(1).unwrap().id(), group.worker(2).unwrap());
            let mesh = two.mesh().clone();
            let waits = || mesh.pins(|p| p.awaited()) == [one] && two.peers().contains(&one);
            group.until("worker 2's catch-up waits for 1", waits).await;
            let asked = *queries.lock().unwrap();
            // The link's event comes first: no question of 2 is unsent yet.
            mesh.step_pins(pins::Input::Linked(one));
            group.world.sleep(millis(1_000)).await;
            assert_eq!(*queries.lock().unwrap(), asked, "seed {seed}");
            // Then the send fails, as one that looked for a relay does.
            crate::replicas::unsent(&mesh, one)();
            let again = || *queries.lock().unwrap() > asked;
            group
                .until("worker 2 asks 1 again over the open link", again)
                .await;
            slow.send_replace(false);
            group.caught_up().await;
        });
    }
}
