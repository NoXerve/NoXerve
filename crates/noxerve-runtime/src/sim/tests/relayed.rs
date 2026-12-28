//! Relayed streams end on events, never after a deadline: a member that
//! could not be dialled is worth a dial again from the next round of
//! membership, a relay that stands still is given up once membership
//! suspects it, a stale suspicion of the worker that opened a stream ends
//! nothing, an open that ended asks no candidate any more, callers to one
//! member share one open, an open whose process has ended ends too, an
//! end whose view lags the opener's holds the open until it hears of it,
//! and a question that every relay refused as busy goes again once a
//! stream through one of them ends.

use noxerve_membership::{Message, Status, Update};

use super::*;
use crate::Failure;
use crate::machines::view::{self, ROUND};

impl Group {
    /// Starts five workers, which all see each other.
    async fn five(&self) {
        for machine in 1..=5 {
            self.start(machine).await;
        }
        self.whole().await;
    }

    /// Waits until `n` more rounds of membership of `machine` are over.
    async fn rounds_of(&self, machine: u64, n: usize) {
        let mut rounds = self.worker(machine).unwrap().mesh().rounds();
        rounds.borrow_and_update();
        for _ in 0..n {
            rounds.changed().await.unwrap();
        }
    }

    /// The process of `machine` stands still for `how_long`.
    fn stands_still(&self, machine: u64, how_long: Duration) {
        self.befell(&format!("machine {machine} stalls for {how_long:?}"));
        self.world
            .stall(&self.up.lock().unwrap()[&machine].0, how_long);
    }

    /// The machine that worker `id` runs on.
    fn machine_with(&self, id: WorkerId) -> u64 {
        let up = self.up.lock().unwrap();
        let found = up.iter().find(|(_, (_, w))| w.id() == id);
        *found.expect("a worker that is up").0
    }

    /// Calls the worker of `machine` from machine 1: who answered, and the
    /// rounds of membership it took.
    async fn one_calls(&self, machine: u64) -> (Result<WorkerId, Failure>, f64) {
        let began = self.world.now();
        let (one, to) = (self.worker(1).unwrap(), self.worker(machine).unwrap());
        let got = one.call(to.id(), "w.where", vec![], vec![]).await;
        let rounds = (self.world.now() - began).as_secs_f64() / ROUND.as_secs_f64();
        let who = got.map(|r| match r.value {
            Value::Text(id) => id.parse().unwrap(),
            v => panic!("{v:?}"),
        });
        (who, rounds)
    }

    /// Membership on `machine` suspects worker `id` from now on, as it
    /// suspects a worker that some members cannot probe directly: worker
    /// `by` gossips that it missed a probe.
    fn suspects(&self, machine: u64, id: WorkerId, by: WorkerId) {
        let worker = self.worker(machine).unwrap();
        let mesh = worker.mesh();
        let (update, heartbeat) = mesh
            .with_membership(|m| {
                let r = m.member(id).unwrap();
                let update = Update {
                    id,
                    incarnation: r.incarnation,
                    status: Status::Suspect,
                    addr: r.addr.to_string(),
                    meta: r.meta.clone(),
                    accuser: Some(by),
                };
                (update, m.heartbeat_of(by).unwrap_or(0))
            })
            .unwrap();
        mesh.step_view(view::Input::Receive {
            from: by,
            link: 0,
            message: Message::Gossip {
                heartbeat,
                gossip: vec![update],
            },
        });
        let status = mesh.with_membership(|m| m.status(id)).flatten();
        assert_eq!(status, Some(Status::Suspect), "machine {machine} of {id}");
    }

    /// Cuts machines 1 and 5 off from each other, and waits until the link
    /// between them is gone.
    async fn cut_one_from_five(&self) {
        let (one, five) = (self.worker(1).unwrap(), self.worker(5).unwrap().id());
        let link = one.mesh().pooled_link(five);
        self.world.cut(1, 5);
        if let Some(link) = link {
            link.gone().await;
        }
    }
}

/// Machine 1 cannot dial machine 5, and calls it through a relay. Once it
/// can again, a direct link is worth a try from the next round on: the call
/// after the relayed link ends opens one.
#[test]
fn a_member_that_could_not_be_dialled_is_dialled_again_from_the_next_round() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.five().await;
            let (one, five) = (group.worker(1).unwrap(), group.worker(5).unwrap().id());
            group.cut_one_from_five().await;
            let (who, _) = group.one_calls(5).await;
            assert_eq!(who.unwrap(), five, "seed {seed}");
            let relayed = one.mesh().pooled_link(five).unwrap();
            assert!(relayed.via.is_some(), "seed {seed}");
            // The direct dial failed: the event, not the mark, which the
            // next round may have cleared already. A relayed link may carry
            // the call before the dial ends, which then runs to its end.
            let mesh = one.mesh().clone();
            group
                .until("the dial fails", || mesh.was_unlinked(five))
                .await;

            group.world.heal(1, 5);
            group.rounds_of(1, 1).await;
            assert!(!one.mesh().unlinked().contains(&five), "seed {seed}");
            one.mesh().abort_pooled(five);
            relayed.gone().await;
            let (who, _) = group.one_calls(5).await;
            assert_eq!(who.unwrap(), five, "seed {seed}");
            let link = one.mesh().pooled_link(five).unwrap();
            assert_eq!(link.via, None, "seed {seed}: still relayed");
        });
    }
}

/// Machine 1 cannot reach machine 5, and the relay it would try first
/// towards 5 stands still from just before a stream to 5 is opened through
/// it. The stream gives that relay up once membership suspects it, and
/// opens through the next one: no deadline decides it. Once the relay goes
/// on, it hears that the stream was given up, and passes nothing on.
#[test]
fn a_stream_moves_on_from_a_relay_that_stands_still_once_it_is_suspected() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.five().await;
            let (one, five) = (group.worker(1).unwrap(), group.worker(5).unwrap().id());
            group.cut_one_from_five().await;
            let order = one.mesh().relay_order(five);
            let first = order[0];
            group.befell(&format!("relays to 5 from 1: {order:?}"));
            let relay = group.machine_with(first);
            group.stands_still(relay, millis(6_500));
            let began = group.world.now();
            let link = one.mesh().relay_to(five).await;
            let rounds = (group.world.now() - began).as_secs_f64() / ROUND.as_secs_f64();
            let via = link.as_ref().map(|l| l.via);
            group.befell(&format!("{via:?} after {rounds} rounds"));
            assert!(
                via.is_ok_and(|via| via.is_some_and(|via| via != first)),
                "seed {seed}: {via:?}"
            );
            assert_eq!(link.unwrap().worker, five, "seed {seed}");
            // The relay goes on, and has read what came meanwhile once two
            // of its own rounds are over.
            group.rounds_of(relay, 2).await;
            // No wait for a doubt outlives its open. Other opens to and
            // through 1 may still wait until then.
            assert_eq!(one.mesh().relays.doubts.waiting(), 0, "seed {seed}");
            let streams = group.worker(relay).unwrap().mesh().relay_streams();
            assert_eq!(streams, 0, "seed {seed}: the relay kept a stream given up");
        });
    }
}

/// Machine 1 cannot reach machine 5, and when 1 opens a stream to 5, its
/// relays and 5 suspect 1 already, and 5 suspects the relays: membership
/// suspects a worker that some members cannot probe directly from time to
/// time, until it refutes that. The stream shows that 1 and the relay that
/// passes it on are alive, so that suspicion is stale, and the stream
/// opens.
#[test]
fn a_stale_suspicion_of_the_opener_ends_nothing() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.five().await;
            let (one, five) = (group.worker(1).unwrap(), group.worker(5).unwrap().id());
            let id = |machine| group.worker(machine).unwrap().id();
            group.cut_one_from_five().await;
            for relay in 2..=4 {
                let by = id(if relay == 2 { 3 } else { 2 });
                group.suspects(relay, id(1), by);
                group.suspects(5, id(relay), by);
            }
            group.suspects(5, id(1), id(2));
            let link = one.mesh().relay_to(five).await;
            let via = link.as_ref().map(|l| l.via);
            group.befell(&format!("through {via:?}"));
            assert!(via.is_ok_and(|via| via.is_some()), "seed {seed}: {via:?}");
            assert_eq!(link.unwrap().worker, five, "seed {seed}");
        });
    }
}

/// Machine 1 cannot reach machine 5, and both 5 and the relay 1 tries first
/// stand still. 1's open waits on that relay until membership suspects the
/// relay or 5; once a worker suspects 5, its open has ended, and it sends
/// no `relay-open` for 5 any more, neither 1 to its other relays nor a
/// relay to its own candidates. Each worker tells when it posted each
/// `relay-open`, and when membership came to doubt 5.
#[test]
fn an_open_that_ended_asks_no_candidate_any_more() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.five().await;
            let (one, five) = (group.worker(1).unwrap(), group.worker(5).unwrap().id());
            group.cut_one_from_five().await;
            let first = one.mesh().relay_order(five)[0];
            let peer = group.worker(5).unwrap().mesh().peer_id();
            let began = crate::sim::order();
            group.stands_still(group.machine_with(first), millis(20_000));
            group.stands_still(5, millis(20_000));
            let link = one.mesh().relay_to(five).await;
            assert!(link.is_err(), "seed {seed}: {:?}", link.map(|l| l.via));
            let mut ended = 0;
            for machine in 1..=4 {
                let mesh = group.worker(machine).unwrap().mesh().clone();
                let Some(end) = mesh.doubted_since(five, began) else {
                    continue;
                };
                ended += 1;
                // As posted: a link may write a frame posted before the
                // end only after it.
                let late: Vec<_> = (mesh.posted_to(peer).into_iter())
                    .filter(|&at| at > end)
                    .map(|at| at - end)
                    .collect();
                group.befell(&format!("machine {machine}: {} late", late.len()));
                assert!(
                    late.is_empty(),
                    "seed {seed}: machine {machine} asked {late:?} after the end"
                );
            }
            assert!(ended > 0, "seed {seed}: nobody doubted 5");
        });
    }
}

/// Machine 1 cannot dial machine 5, and its relays refuse every stream it
/// opens, at once: its hop limit is 0. Two callers want a link to 5 at the
/// same time. They share one open: both get its outcome as it ends, and 1
/// opens no more streams than one open does. Neither waits for the other's
/// turn, however long the open takes.
#[test]
fn callers_to_one_member_share_one_open() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.five().await;
            let (one, five) = (group.worker(1).unwrap(), group.worker(5).unwrap().id());
            group.cut_one_from_five().await;
            one.mesh().set_hops(0);
            let open = || async {
                let (number, got) = one.mesh().relay_to_counted(five).await;
                (number, got.map(|l| l.via), group.world.now())
            };
            let ((n_a, a, at_a), (n_b, b, at_b)) = tokio::join!(open(), open());
            assert_eq!(n_a, n_b, "seed {seed}: two opens");
            assert!(a.is_err() && a == b, "seed {seed}: {a:?}, {b:?}");
            assert_eq!(at_a, at_b, "seed {seed}: one caller waited for the other");
            // Only the shared open's streams: an open that begins after it,
            // for something else that wants 5, counts apart.
            let opens = one.mesh().opens_of(n_a);
            let one_open = noxerve_placement::relays::RELAY_TRIES as u64;
            assert!(
                opens <= one_open,
                "seed {seed}: {opens} streams for one open"
            );
        });
    }
}

/// The process of machine 1 crashes, and its program, which still has the
/// handle, then opens a relayed link to machine 5. Its executor has ended
/// and drops the open's task as it is given it, as tokio's does as it shuts
/// down: the open ends without an outcome, rather than hold its thread up,
/// and leaves no entry that a later open would wait on.
#[test]
fn an_open_whose_process_ended_ends() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            group.five().await;
            let (one, five) = (group.worker(1).unwrap(), group.worker(5).unwrap().id());
            group.crash(1);
            let (first, got) = one.mesh().relay_to_counted(five).await;
            assert!(got.is_err(), "seed {seed}: {:?}", got.map(|l| l.via));
            let (second, got) = one.mesh().relay_to_counted(five).await;
            assert!(got.is_err(), "seed {seed}: {:?}", got.map(|l| l.via));
            assert_ne!(first, second, "seed {seed}: the ended open stayed");
        });
    }
}

/// Machine 5 joins, and cannot dial machine 4, whose membership hears no
/// news of 5 meanwhile, as when gossip comes late. 5 calls 4 through a
/// relay: 4 holds the open until its view holds 5, and says so, and 5 tries
/// its next relay meanwhile, which 4 holds too. Once 4 hears of 5 the
/// opens it holds go on, and the call is answered. A hop that refused the
/// open would have left 5 nothing that asks again, and one that held it
/// without a word would have held up 5's other relays.
#[test]
fn an_end_whose_view_lags_the_opener_holds_the_open_until_it_hears_of_it() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=4 {
                group.start(machine).await;
            }
            group.whole().await;
            let four = group.worker(4).unwrap();
            let (t, s) = (four.id(), crate::serve::worker_id(&World::key(5).peer_id()));
            four.mesh().deafen_to(s);
            group.world.refuse_across_cuts();
            group.world.cut(4, 5);
            group.start(5).await;
            let five = group.worker(5).unwrap();
            group.until("5 sees 4", || five.view().contains(t)).await;
            let (answer, call) = tokio::sync::oneshot::channel();
            let caller = five.clone();
            group.world.spawn(async move {
                let _ = answer.send(caller.call(t, "w.where", vec![], vec![]).await);
            });
            let mesh = four.mesh();
            group
                .until("4 holds two opens from 5", || mesh.held_opens() >= 2)
                .await;
            mesh.hears_of_again(s);
            let got = call.await.unwrap();
            let who = got.map(|r| r.value);
            let answered = matches!(&who, Ok(Value::Text(id)) if *id == t.to_string());
            assert!(answered, "seed {seed}: {who:?}");
            let link = five.mesh().pooled_link(t).unwrap();
            assert!(link.via.is_some(), "seed {seed}");
        });
    }
}

/// Worker 4 reaches workers 2 and 3 only through worker 1, which passes on
/// one stream of 4's connection, and none of 2's or 3's, so neither opens
/// a relayed link to 4. 4's catch-up asks both: one question takes the
/// place, and every candidate refuses the other as busy. That one waits.
/// Then 4's stream through 1 ends, and 4 asks it again at once, before any
/// change of its view or a link to that worker could have asked it.
#[test]
fn a_question_every_relay_refused_busy_goes_again_once_a_place_frees() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let relay = group.worker(1).unwrap().mesh().clone();
            let (two, three) = (group.worker(2).unwrap().id(), group.worker(3).unwrap().id());
            relay.set_link_places(1);
            relay.set_places_from(two, 0);
            relay.set_places_from(three, 0);
            group.world.refuse_across_cuts();
            group.world.cut(4, 2);
            group.world.cut(4, 3);
            group.start(4).await;
            let four = group.worker(4).unwrap();
            let mesh = four.mesh().clone();
            let other = |awaited: WorkerId| if awaited == two { three } else { two };
            let waits = || {
                let awaited = mesh.pins(|p| p.awaited());
                awaited.len() == 1
                    && mesh.waits_for_a_place()
                    && mesh.pooled_link(other(awaited[0])).is_some()
            };
            group
                .until("4's other question waits for a place at 1", waits)
                .await;
            let awaited = mesh.pins(|p| p.awaited())[0];
            let cut = crate::sim::order();
            mesh.abort_pooled(other(awaited));
            // The question itself, not any frame to that worker: one for
            // lists, or a stream another layer opens, goes there too.
            let again = || (mesh.pins_asked_of(awaited).into_iter()).find(|&a| a > cut);
            group
                .until("4 asks the waiting question again", || again().is_some())
                .await;
            let again = again().unwrap();
            let views = mesh.views_changed();
            let between: Vec<&u64> = views.iter().filter(|&&v| v > cut && v < again).collect();
            assert!(between.is_empty(), "seed {seed}: asked after a view change");
            // What one open that waits for a place takes, as section 9.8
            // states: its task, the record of its turn and what tells it.
            let bytes = relay.open_task_bytes();
            assert!(bytes + 256 <= 4096, "seed {seed}: {bytes} bytes");
        });
    }
}
