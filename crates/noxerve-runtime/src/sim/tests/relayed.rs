//! Relayed streams end on events, never after a deadline: a member that
//! could not be dialled is worth a dial again from the next round of
//! membership, and a relay that stands still is given up once membership
//! suspects it.

use super::*;
use crate::Failure;
use crate::machines::view::ROUND;

impl Group {
    /// Starts five workers, which all see each other.
    async fn five(&self) {
        for machine in 1..=5 {
            self.start(machine).await;
        }
        self.whole().await;
    }

    /// The rounds of membership of machine 1 so far.
    fn rounds_of_one(&self) -> u64 {
        let one = self.worker(1).unwrap();
        one.mesh().with_membership(|m| m.round()).unwrap_or(0)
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

    /// Cuts machines 1 and 5 off from each other, and waits until the link
    /// between them is gone.
    async fn cut_one_from_five(&self) {
        let (one, five) = (self.worker(1).unwrap(), self.worker(5).unwrap().id());
        self.world.cut(1, 5);
        self.until("the link from 1 to 5 is gone", || {
            one.mesh().pooled_link(five).is_none()
        })
        .await;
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
            assert!(one.mesh().unlinked().contains(&five), "seed {seed}");

            group.world.heal(1, 5);
            let from = group.rounds_of_one();
            group
                .until("two rounds pass", || group.rounds_of_one() >= from + 2)
                .await;
            assert!(!one.mesh().unlinked().contains(&five), "seed {seed}");
            one.mesh().abort_pooled(five);
            group
                .until("the relayed link is gone", || relayed.is_closed())
                .await;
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
            // No wait for a doubt outlives its open.
            assert_eq!(one.mesh().relays.doubts.waiting(), 0, "seed {seed}");
            group
                .until("the relay is no longer suspected", || {
                    one.mesh().doubted().is_empty()
                })
                .await;
            let from = group.rounds_of_one();
            group
                .until("two rounds pass", || group.rounds_of_one() >= from + 2)
                .await;
            let streams = group.worker(relay).unwrap().mesh().relay_streams();
            assert_eq!(streams, 0, "seed {seed}: the relay kept a stream given up");
        });
    }
}
