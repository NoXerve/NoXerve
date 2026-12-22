//! A worker that lost its state catches up from every worker the group
//! listed, also from one that is away and declared dead meanwhile: that one
//! may come back holding a write that no other worker kept.

use super::*;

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
