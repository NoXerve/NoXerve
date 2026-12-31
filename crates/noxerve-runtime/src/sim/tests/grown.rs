//! A hold whose voter set grew from one worker to three, while workers
//! crash around the move, start again, or lose their state.
//!
//! Workers name a hold's set to each other by its members. One that learns
//! so the set that a move made knows neither the epochs granted before the
//! move nor the certificates that lead a sink to it: it has to get the moves
//! first.

use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use super::*;
use crate::hold::{Certificate, Fence, HoldError, HoldEvent, HoldRt, Token};
use crate::wire::{
    Frame, HoldFrame, HoldMessage, HoldMoveRequest, HoldPeer, HoldRefusal, HoldReply, HoldRequest,
    HoldToken, PinsMessage,
};

/// Whether the frame installs a move.
fn installs(f: &Frame) -> bool {
    let Frame::Hold(h) = f else { return false };
    let HoldMessage::Move(HoldMoveRequest::Install { chain }) = &h.message else {
        return false;
    };
    !chain.is_empty()
}

/// Whether the frame asks a voter to seal a move.
fn seals(f: &Frame) -> bool {
    let Frame::Hold(h) = f else { return false };
    matches!(h.message, HoldMessage::Move(HoldMoveRequest::Seal { .. }))
}

impl Group {
    /// The hold `lead` on worker `m`.
    fn lead(&self, m: u64) -> Arc<HoldRt> {
        self.worker(m).unwrap().mesh().holds["lead"].clone()
    }

    /// The number of voters that worker `m`'s voter is pinned among.
    fn voters(&self, m: u64) -> usize {
        self.lead(m).pinned_set().map_or(0, |p| p.len())
    }

    /// Worker `m` asks for the hold up to `n` times.
    async fn asks(&self, m: u64, n: usize) -> Result<(Token, Certificate), Vec<HoldError>> {
        let hold = self.worker(m).unwrap().hold("lead").unwrap();
        let mut told = Vec::new();
        for _ in 0..n {
            match hold.try_acquire().await {
                Ok(t) => return Ok((t, hold.certificate().unwrap())),
                Err(e) => told.push(e),
            }
            self.world.sleep(millis(500)).await;
        }
        Err(told)
    }
}

/// Worker 1 alone holds. As 2 and 3 join, it moves the hold to all three,
/// and crashes once it installed the move on itself, with the installs to
/// the others lost. Back again, it is the only one that asks for the hold:
/// it knows the moves from its voter, completes the move and gets the hold.
#[test]
fn a_mover_that_crashed_gets_its_hold_again() {
    for seed in 1..=4 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.start(1).await;
            let hold = group.worker(1).unwrap().hold("lead").unwrap();
            hold.acquire().await.unwrap();
            group.world.hold(|from, _, f| from == 1 && installs(f));
            group.start(2).await;
            group.start(3).await;
            for _ in 0..2000 {
                if group.voters(1) == 3 {
                    break;
                }
                group.world.sleep(millis(10)).await;
            }
            assert_eq!(group.voters(1), 3, "seed {seed}: the move was installed");
            group.crash(1);
            group.world.hold(|_, _, _| false);
            for m in [2, 3] {
                group.world.pass(1, m);
            }
            group.start(1).await;
            let got = group.asks(1, 60).await;
            assert!(got.is_ok(), "seed {seed}: {got:?}");
        });
    }
}

/// The move completes, and every worker starts again, one after another. A
/// sink that pinned the first voter takes the certificate of a new epoch:
/// it carries the moves.
#[test]
fn a_certificate_carries_the_moves_after_every_worker_started_again() {
    let world = World::new(3);
    let group = Group::new(3, &world);
    world.run(async move {
        group.start(1).await;
        let hold = group.worker(1).unwrap().hold("lead").unwrap();
        let t = hold.acquire().await.unwrap();
        while hold.voter_set().is_none() {
            group.world.sleep(millis(50)).await;
        }
        let mut fence: Fence<u32> = Fence::new(hold.voter_set().unwrap());
        fence.accept(t, &hold.certificate().unwrap(), 1).unwrap();
        group.start(2).await;
        group.start(3).await;
        group.world.sleep(Duration::from_secs(30)).await;
        assert_eq!((hold.held(), group.voters(1)), (Some(t), 3));
        for m in 1..=3 {
            group.crash(m);
            group.world.sleep(Duration::from_secs(5)).await;
            group.start(m).await;
            group.world.sleep(Duration::from_secs(30)).await;
        }
        let (t, c) = group.asks(1, 100).await.unwrap();
        assert_eq!(fence.accept(t, &c, 2), Ok(()));
    });
}

/// Worker 1 alone granted six epochs, and moves the hold to the three as 2
/// and 3 join. It crashes just after it installed the move on itself, with
/// the installs to the others lost if `lost`, starts again, and crashes for
/// good once the others learned of the set. Worker 2 gets the hold only
/// under a new epoch: its voter and worker 3's know the set by name before
/// they know the epochs granted on the one before. Returns whether it got
/// it.
fn an_epoch_is_granted_once(seed: u64, lost: bool) -> bool {
    let world = World::new(seed);
    let group = Group::new(seed, &world);
    world.run(async move {
        group.start(1).await;
        let hold = group.worker(1).unwrap().hold("lead").unwrap();
        let mut held = Vec::new();
        for _ in 0..5 {
            held.push(hold.acquire().await.unwrap());
            hold.release().await.unwrap();
        }
        held.push(hold.acquire().await.unwrap());
        if lost {
            group.world.hold(|from, _, f| from == 1 && installs(f));
        }
        for m in [2, 3] {
            let joins = group.clone();
            group.world.spawn(async move { joins.start(m).await });
        }
        for _ in 0..4000 {
            if group.voters(1) == 3 {
                break;
            }
            group.world.sleep(millis(5)).await;
        }
        group.crash(1);
        group.world.hold(|_, _, _| false);
        for m in [2, 3] {
            group.world.pass(1, m);
        }
        group.world.sleep(millis(group.world.draw(400))).await;
        group.start(1).await;
        for _ in 0..200 {
            group.world.sleep(millis(100)).await;
            let up = |m| group.worker(m).is_some_and(|w| !w.is_catching_up());
            if up(2) && up(3) {
                break;
            }
        }
        group.crash(1);
        let got = group.asks(2, 60).await.ok().map(|(t, _)| t);
        for t in got.iter() {
            assert!(!held.contains(t), "seed {seed}: {t:?} was granted before");
        }
        got.is_some()
    })
}

#[test]
fn a_grown_set_grants_no_epoch_of_the_set_before() {
    // With the old set's only voter gone, nobody may know the moves, and
    // then nobody gets the hold: an epoch could be granted twice.
    let got = (1..=20).filter(|&seed| an_epoch_is_granted_once(seed, true));
    let lost = got.count();
    let got = (1..=20).filter(|&seed| an_epoch_is_granted_once(seed, false));
    let sent = got.count();
    assert!(
        sent > 0,
        "nobody ever got the hold: {lost} and {sent} of 20"
    );
}

/// Worker 1 holds and stays up, while 2 loses its state and recovers, and
/// then 3 does. Neither recovered voter granted the epoch, and it keeps the
/// hold all the same: they confirm it by its certificate.
#[test]
fn a_holder_keeps_its_hold_while_voters_recover_one_by_one() {
    for seed in 1..=4 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for m in 1..=3 {
                group.start(m).await;
            }
            group.whole().await;
            let hold = group.worker(1).unwrap().hold("lead").unwrap();
            let t = hold.acquire().await.unwrap();
            group.world.sleep(Duration::from_secs(5)).await;
            let mut news = hold.watch();
            for m in [2, 3] {
                group.crash(m);
                group.world.set_files(m, BTreeMap::new());
                group.start(m).await;
                for _ in 0..600 {
                    if group.worker(m).unwrap().is_restored() {
                        break;
                    }
                    group.world.sleep(millis(100)).await;
                }
                assert!(group.worker(m).unwrap().is_restored(), "seed {seed}: {m}");
                group.world.sleep(Duration::from_secs(5)).await;
            }
            while let Ok(e) = news.try_recv() {
                let ended = matches!(e, HoldEvent::Lost(..) | HoldEvent::Held(_));
                assert!(!ended, "seed {seed}: {e:?}");
            }
            assert_eq!(hold.held(), Some(t), "seed {seed}");
        });
    }
}

/// Worker 4 joins a group of three, and worker 3's answer to its catch-up
/// stays on its way. Worker 1 names to it a set that a move made, whose
/// voters nobody reaches: worker 4 awaits the moves, and its candidate
/// asks for nothing. Worker 3 goes down. The program is told at once that
/// worker 4 cannot make an attempt, and for whom it waits.
#[test]
fn a_worker_that_awaits_moves_as_its_catch_up_waits_is_told() {
    for seed in 1..=2 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for m in 1..=3 {
                group.start(m).await;
            }
            group.whole().await;
            group.caught_up().await;
            let answers = |f: &Frame| matches!(f, Frame::Pins(PinsMessage::Answer { .. }));
            group
                .world
                .hold(move |from, to, f| from == 3 && to == 4 && answers(f));
            group.start(4).await;
            let (four, three) = (group.worker(4).unwrap(), group.worker(3).unwrap().id());
            let mesh = four.mesh().clone();
            let waits = || mesh.pins(|p| p.awaited()) == [three] && four.peers().contains(&three);
            group.until("worker 4's catch-up waits for 3", waits).await;
            // A set grown from one, of workers that never were.
            let set = vec![91, 92, 93];
            let back = HoldPeer::Back {
                rank: 0,
                version: 0,
                incarnation: 1,
                token: HoldToken {
                    epoch: 1,
                    sequence: 0,
                },
                claims: false,
            };
            let message = HoldMessage::Peer {
                voters: set.clone(),
                from: vec![91],
                message: back,
            };
            let frame = HoldFrame {
                name: "lead".into(),
                key: None,
                message,
            };
            group
                .worker(1)
                .unwrap()
                .mesh()
                .send_hold(four.id(), frame, None);
            let lead = group.lead(4);
            let awaits = || lead.awaited_set().as_ref() == Some(&set);
            group.until("worker 4 awaits the moves", awaits).await;
            group.crash(3);
            let blocked = || mesh.state.catch_up_blocked(&mesh) == [three];
            group
                .until("worker 4's catch-up waits for 3, down", blocked)
                .await;
            let hold = four.hold("lead").unwrap();
            let mut attempt = std::pin::pin!(hold.try_acquire());
            let now = attempt
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            let told = matches!(now, Poll::Ready(Err(HoldError::CatchingUp)));
            assert!(told, "seed {seed}: {now:?}");
            assert_eq!(hold.waits_for(), [three], "seed {seed}");
        });
    }
}

/// What worker 1 sent worker 3 while 3 was behind the move: requests of the
/// hold, how often each round asked, and installs; and whether 3 kept a
/// request to decide later. A confirm that shows the certificate to 3,
/// once 3 asked to see it in that round, answers 3 and asks nothing again:
/// it counts among the requests but not in its round's asks, and a show
/// that 3 did not ask for is listed in `unasked`.
#[derive(Default)]
struct Sent {
    watching: bool,
    requests: usize,
    rounds: std::collections::BTreeMap<(u64, u64), usize>,
    installs: usize,
    kept: bool,
    asked_to_show: std::collections::BTreeSet<(u64, u64)>,
    shown: usize,
    unasked: Vec<(u64, u64)>,
}

/// The round of a confirm that carries the certificate, if the frame is
/// one.
fn shows(f: &Frame) -> Option<(u64, u64)> {
    let Frame::Hold(h) = f else { return None };
    match &h.message {
        HoldMessage::Request {
            request:
                HoldRequest::Confirm {
                    round,
                    certificate: Some(_),
                    ..
                },
            ..
        } => Some((round.incarnation, round.seq)),
        _ => None,
    }
}

/// The round in which a voter asks to see the certificate, if the frame is
/// such a refusal.
fn asks_to_see(f: &Frame) -> Option<(u64, u64)> {
    let Frame::Hold(h) = f else { return None };
    match &h.message {
        HoldMessage::Reply {
            reply:
                HoldReply::Refused {
                    round,
                    refusal: HoldRefusal::Unproven,
                    ..
                },
            ..
        } => Some((round.incarnation, round.seq)),
        _ => None,
    }
}

/// The round of a request to take a release or confirm a hold, if the
/// frame is one.
fn asks_to_release_or_confirm(f: &Frame) -> Option<(u64, u64)> {
    let Frame::Hold(h) = f else { return None };
    match &h.message {
        HoldMessage::Request {
            request: HoldRequest::Release { round, .. } | HoldRequest::Confirm { round, .. },
            ..
        } => Some((round.incarnation, round.seq)),
        _ => None,
    }
}

/// Worker 1 alone holds, and moves the hold to the three as 2 and 3 join;
/// the installs to 3 are lost, so 3 knows the new set by name alone and
/// awaits the moves. Then 1 releases, or confirms, while what it sends 2
/// waits: only 3 can make the majority. 3 cannot vote yet: it answers
/// nothing and keeps the request. Once it has the moves, it decides it,
/// and the release or the confirm ends without 2, with one request to 3:
/// no round asks 3 twice. A confirm that 3 decides by asking to see the
/// certificate gets it once, in the same round, which answers 3 and asks
/// nothing again; no round shows it unasked. (A confirm of the acquire
/// that the lost frames took is asked again once the link to 3 is back, in
/// its own round.)
#[test]
fn a_voter_that_awaits_the_moves_decides_what_it_kept_once_it_has_them() {
    for confirms in [false, true] {
        let mut kept = 0;
        for seed in 1..=6 {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            let sent = world.run(group.behind_then_installed(seed, confirms, false));
            let twice: Vec<_> = sent.rounds.iter().filter(|(_, n)| **n > 1).collect();
            assert!(
                twice.is_empty(),
                "seed {seed}, confirms {confirms}: {twice:?}"
            );
            assert!(
                sent.unasked.is_empty(),
                "seed {seed}, confirms {confirms}: shown unasked in {:?}",
                sent.unasked
            );
            kept += usize::from(sent.kept);
        }
        assert!(kept > 0, "confirms {confirms}: 3 never kept a request");
    }
}

/// Worker 1 alone holds, and moves the hold to the three as 2 and 3 join;
/// the installs to 3 are lost, so 3 awaits the moves and 1 does not know
/// a voter's key yet. Just after the move, in the round before the one in
/// which 1 asks for the keys it does not know, 1 releases, or confirms,
/// while what it sends 2 and 3, and what that voter sends it, wait on
/// their way. A pre-vote that 1 sent then would reach a voter before a
/// request of the round that goes again, as over a new link, and leave the
/// request unkept. 1 asks for no key while the round is under way, and the
/// release or the confirm ends once the ways pass.
#[test]
fn a_candidate_asks_for_no_key_while_a_round_is_under_way() {
    for confirms in [false, true] {
        let world = World::new(1);
        let group = Group::new(1, &world);
        let probed = world.run(group.round_over_a_probe(confirms));
        assert!(
            probed.is_empty(),
            "confirms {confirms}: asked for keys in {probed:?}"
        );
    }
}

/// Workers 1 to 3 pin the hold, and it moves to five as 4 and 5 join; the
/// installs to 3 are lost, so 3 stays pinned to the three, behind the move.
/// Then 1 releases, or confirms, while what it sends 2 and 4 waits: 1, 3
/// and 5 make the majority. 3 puts the request aside, and 1 installs the
/// moves on it. Installed, 3 counts as back: it is asked again, and the
/// release or the confirm ends. A voter that says again that it is behind
/// is installed again, and is not asked without end.
#[test]
fn a_voter_pinned_behind_the_move_is_asked_again_once_installed() {
    for confirms in [false, true] {
        let mut installed = 0;
        for seed in 1..=6 {
            let world = World::new(seed);
            let group = Group::new(seed, &world);
            let sent = world.run(group.behind_then_installed(seed, confirms, true));
            assert!(
                sent.requests <= 4 && sent.installs <= 4,
                "seed {seed}, confirms {confirms}: {} requests, {} installs to 3",
                sent.requests,
                sent.installs
            );
            installed += usize::from(sent.installs > 0);
        }
        assert!(installed > 0, "confirms {confirms}: 3 was never behind");
    }
}

impl Group {
    /// The tests above on one seed, with 3 `pinned` behind the move or
    /// awaiting it: what 1 sent 3 once it released or confirmed, which
    /// ended.
    async fn behind_then_installed(self, seed: u64, confirms: bool, pinned: bool) -> Sent {
        let (first, all, away): (&[u64], &[u64], &[u64]) = match pinned {
            true => (&[1, 2, 3], &[1, 2, 3, 4, 5], &[2, 4]),
            false => (&[1], &[1, 2, 3], &[2]),
        };
        for &m in first {
            self.start(m).await;
        }
        let hold = self.worker(1).unwrap().hold("lead").unwrap();
        hold.acquire().await.unwrap();
        let on_first = || first.iter().all(|&m| self.voters(m) == first.len());
        self.until("the first set's voters are pinned", on_first)
            .await;
        let sent = Arc::new(Mutex::new(Sent::default()));
        let seen = sent.clone();
        self.world.hold(move |from, to, f| {
            let mut s = seen.lock().unwrap();
            if !s.watching {
                return to == 3 && installs(f);
            }
            if from == 3
                && to == 1
                && let Some(round) = asks_to_see(f)
            {
                s.asked_to_show.insert(round);
            }
            if from == 1 && to == 3 {
                if let Some(round) = shows(f) {
                    s.requests += 1;
                    match s.asked_to_show.remove(&round) {
                        true => s.shown += 1,
                        false => s.unasked.push(round),
                    }
                } else if let Some(round) = asks_to_release_or_confirm(f) {
                    s.requests += 1;
                    *s.rounds.entry(round).or_default() += 1;
                }
                s.installs += usize::from(installs(f));
            }
            false
        });
        for &m in all.iter().filter(|m| !first.contains(m)) {
            self.start(m).await;
        }
        let n = all.len();
        let moved = || all.iter().all(|&m| m == 3 || self.voters(m) == n);
        self.until("the move is installed on all but 3", moved)
            .await;
        // What waits on its way to 3 is lost.
        for &m in all.iter().filter(|&&m| m != 3) {
            self.world.snap(m, 3);
        }
        sent.lock().unwrap().watching = true;
        for &m in all.iter().filter(|&&m| m != 3) {
            self.world.pass(m, 3);
        }
        for &m in away {
            self.world.stop(1, m);
        }
        let done = Arc::new(AtomicBool::new(false));
        let (ends, asks) = (done.clone(), hold.clone());
        self.world.spawn(async move {
            match confirms {
                true => asks.confirm().await.map(|_| ()),
                false => asks.release().await,
            }
            .unwrap();
            ends.store(true, Ordering::Relaxed);
        });
        let one = self.worker(1).unwrap().id();
        for _ in 0..600 {
            if self.lead(3).kept_requests().contains(&one) {
                sent.lock().unwrap().kept = true;
            }
            if done.load(Ordering::Relaxed) {
                break;
            }
            self.world.sleep(millis(100)).await;
        }
        let sent = std::mem::take(&mut *sent.lock().unwrap());
        assert!(
            done.load(Ordering::Relaxed),
            "seed {seed}, confirms {confirms}, pinned {pinned}: not ended after {} requests \
             and {} installs to 3",
            sent.requests,
            sent.installs
        );
        for &m in away {
            self.world.pass(1, m);
        }
        sent
    }
}

/// Whether the frame asks a voter for its key alone, and in which round.
fn probes(f: &Frame) -> Option<(u64, u64)> {
    let Frame::Hold(h) = f else { return None };
    match &h.message {
        HoldMessage::Request {
            request: HoldRequest::PreVote {
                round, probe: true, ..
            },
            ..
        } => Some((round.incarnation, round.seq)),
        _ => None,
    }
}

/// What a round of worker 1 met, whether it is under way, and the probes 1
/// sent while it was.
#[derive(Default)]
struct OverAProbe {
    watching: bool,
    under_way: bool,
    probed: Vec<(u64, u64)>,
}

impl Group {
    /// What [`a_candidate_asks_for_no_key_while_a_round_is_under_way`]
    /// runs. The rounds of the probes that worker 1 sent while its round
    /// was under way.
    async fn round_over_a_probe(self, confirms: bool) -> Vec<(u64, u64)> {
        self.start(1).await;
        let hold = self.worker(1).unwrap().hold("lead").unwrap();
        hold.acquire().await.unwrap();
        self.until("worker 1's voter is pinned", || self.voters(1) == 1)
            .await;
        let met = Arc::new(Mutex::new(OverAProbe::default()));
        let seen = met.clone();
        self.world.hold(move |from, to, f| {
            let mut s = seen.lock().unwrap();
            if !s.watching {
                return to == 3 && installs(f);
            }
            // The round is under way from its first request on.
            s.under_way |= from == 1 && asks_to_release_or_confirm(f).is_some();
            if let Some(round) = probes(f).filter(|_| from == 1 && s.under_way) {
                s.probed.push(round);
            }
            false
        });
        for m in [2, 3] {
            self.start(m).await;
        }
        let moved = || [1, 2].iter().all(|&m| self.voters(m) == 3);
        self.until("the move is installed on 1 and 2", moved).await;
        for m in [1, 2] {
            self.world.snap(m, 3);
        }
        met.lock().unwrap().watching = true;
        for m in [1, 2] {
            self.world.pass(m, 3);
        }
        // Just after the move, 1 lacks a voter's key and asks for it in
        // its next round. What that voter sends it waits, so that the key
        // comes no other way first, and so does what 1 sends.
        let lead = self.lead(1);
        let lacks = lead.lacks_keys();
        let due = lead.rounds_to_probe() == 0;
        assert!(
            due && !lacks.is_empty(),
            "1 is not about to ask for a key it lacks"
        );
        let silent: Vec<u64> = [2, 3]
            .into_iter()
            .filter(|&m| lacks.contains(&self.worker(m).unwrap().id()))
            .collect();
        for &m in &silent {
            self.world.stop(m, 1);
        }
        let probes = lead.probes();
        self.world.stop(1, 2);
        self.world.stop(1, 3);
        let (ends, mut done) = tokio::sync::oneshot::channel();
        let (asks, over) = (hold.clone(), met.clone());
        self.world.spawn(async move {
            let end = match confirms {
                true => asks.confirm().await.map(|_| ()),
                false => asks.release().await,
            };
            over.lock().unwrap().under_way = false;
            let _ = ends.send(end);
        });
        // Until the round of the probe, as each frame is seen when it is sent.
        while lead.probes() == probes {
            lead.next_round().await;
        }
        let early = done.try_recv().ok();
        assert!(
            early.is_none(),
            "the round ended before 1's probe: {early:?}"
        );
        self.world.pass(1, 3);
        self.world.pass(1, 2);
        for &m in &silent {
            self.world.pass(m, 1);
        }
        let end = tokio::select! {
            end = done => end.ok(),
            () = self.world.sleep(millis(60_000)) => None,
        };
        assert!(matches!(end, Some(Ok(()))), "confirms {confirms}: {end:?}");
        std::mem::take(&mut met.lock().unwrap().probed)
    }
}

/// Workers 1, 2 and 3 use `lead`, and the one with the largest id holds
/// it. As 4 and 5 join, it moves the hold to all five, and crashes once it
/// asked the others to seal, with those requests lost: the voters of the
/// three that promised its ballot stay frozen. The worker with the
/// smallest id asks for the hold, is refused with `moving`, and moves; the
/// voters refuse its ballot, below the one they promised. It moves again
/// after its rank's wait, under a larger ballot, and the hold moves to the
/// five. Planted, a worker whose move ended unmade moves no more, and the
/// voters stay frozen.
#[test]
fn a_worker_whose_move_ended_unmade_moves_again() {
    for plant in [false, true] {
        crate::hold::MOVES_NOT_AGAIN.with(|p| p.set(plant));
        let world = World::new(1);
        let group = Group::new(1, &world);
        let five = world.run(async move {
            for m in 1..=3 {
                group.start(m).await;
            }
            group.whole().await;
            group.caught_up().await;
            let id = |m: u64| group.worker(m).unwrap().id();
            let holder = (1..=3).max_by_key(|&m| id(m)).unwrap();
            let asker = (1..=3).min_by_key(|&m| id(m)).unwrap();
            let hold = group.worker(holder).unwrap().hold("lead").unwrap();
            hold.acquire().await.unwrap();
            let sealing = Arc::new(AtomicBool::new(false));
            let seen = sealing.clone();
            group.world.hold(move |from, _, f| {
                let held = from == holder && seals(f);
                if held {
                    seen.store(true, Ordering::Relaxed);
                }
                held
            });
            group.start(4).await;
            group.start(5).await;
            let asked = || sealing.load(Ordering::Relaxed);
            group
                .until("the holder asks the others to seal", asked)
                .await;
            group.crash(holder);
            group.world.hold(|_, _, _| false);
            for m in (1..=5).filter(|&m| m != holder) {
                group.world.pass(holder, m);
            }
            let asks = group.worker(asker).unwrap().hold("lead").unwrap();
            group.world.spawn(async move {
                let _ = asks.acquire().await;
            });
            for _ in 0..1_200 {
                if group.voters(asker) == 5 {
                    return true;
                }
                group.world.sleep(millis(100)).await;
            }
            false
        });
        crate::hold::MOVES_NOT_AGAIN.with(|p| p.set(false));
        assert_eq!(five, !plant, "planted {plant}");
    }
}
