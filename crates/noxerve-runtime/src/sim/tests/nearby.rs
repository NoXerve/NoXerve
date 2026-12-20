//! A hold of the workers on one node. A voter places its set among the
//! workers it has seen on the node, which only grow: a set that it once
//! did not place it never places later, also once a worker on the node
//! has left. A worker that joins the node learns them as it catches up.

use noxerve_placement::View;
use noxerve_replication::hold::succession;

use super::*;
use crate::hold::{Hold, HoldOptions, Scope};
use crate::serve::worker_id;
use crate::wire::{Frame, HoldFrame, HoldMessage, HoldRequest};

/// The node every worker runs on.
const NODE: &str = "rack-1";

/// The hold of the node's workers.
const LOCAL: &str = "local";

impl Group {
    /// Starts the worker of `machine` on the node, which joins through the
    /// others that are up.
    async fn start_on_node(&self, machine: u64) -> Worker {
        let key = World::key(machine);
        let home = self.world.home(machine, &key);
        let local = HoldOptions::default().scope(Scope::Machine);
        let mut builder = Worker::builder(SERVICE)
            .key(key)
            .admit_any()
            .listen(format!("quic://127.0.0.1:{machine}"))
            .data_dir("data")
            .node(NODE)
            .hold_with(LOCAL, local)
            .driver(home.driver());
        let up: Vec<u64> = self.up.lock().unwrap().keys().copied().collect();
        for other in up {
            builder = builder.join(format!("quic://127.0.0.1:{other}"));
        }
        let worker = builder.start().await.expect("a start");
        let up = (home, worker.clone());
        self.up.lock().unwrap().insert(machine, up);
        worker
    }

    /// The node's hold on the worker of `machine`.
    fn local(&self, machine: u64) -> Hold {
        self.worker(machine).unwrap().hold(LOCAL).unwrap()
    }

    /// Waits until no worker that is up sees worker `gone`.
    async fn forgotten(&self, gone: WorkerId) {
        let up: Vec<Worker> = {
            let up = self.up.lock().unwrap();
            up.values().map(|(_, w)| w.clone()).collect()
        };
        let forgot = || up.iter().all(|w| !w.peers().contains(&gone));
        self.until("no worker sees the one that left", forgot).await;
    }

    /// Workers 1 to 4 are on the node, and the voter set `S` placement
    /// gives is not pinned yet. Voter `a` of `S` pins it for its own
    /// worker, whose grants to the other two voters wait on their way.
    /// Worker 5 joins the node; those two get the grants then, place a set
    /// of five, and answer with an empty set: `a` drops `S` and refuses it
    /// for good. Worker 5 crashes, and leaves every view; `b` and `c` start
    /// again, with their state. Then `b` asks for the hold. No voter is
    /// pinned to `S` as `a` refuses it: the others still place the set of
    /// five.
    async fn a_worker_on_the_node_leaves(self) {
        for machine in 1..=4 {
            self.start_on_node(machine).await;
        }
        self.whole().await;
        self.caught_up().await;
        let one = self.worker(1).unwrap();
        let order = succession(one.mesh().salt(), &one.view(), LOCAL.as_bytes());
        let mut first = order[..3].to_vec();
        first.sort_unstable();
        let [a, b, c] = [first[0], first[1], first[2]].map(|v| self.machine_of(v));

        // The grants to b and c, and what follows them, wait.
        self.world.hold(move |from, to, frame| {
            let grant = matches!(
                frame,
                Frame::Hold(HoldFrame {
                    message: HoldMessage::Request {
                        request: HoldRequest::Grant { .. },
                        ..
                    },
                    ..
                })
            );
            from == a && (to == b || to == c) && grant
        });
        let asks = self.local(a);
        self.world.spawn(async move {
            let _ = asks.try_acquire().await;
        });
        let pinned = || self.local(a).voter_pin().as_ref() == Some(&first);
        self.until("voter a pins the first set", pinned).await;
        // It no longer wants the hold: once it drops the set, it asks for
        // no other.
        let _ = self.local(a).release().await;

        let five = self.start_on_node(5).await.id();
        let seen = |m: u64| self.worker(m).unwrap().peers().contains(&five);
        self.until("voters b and c see worker 5", || seen(b) && seen(c))
            .await;
        self.world.hold(|_, _, _| false);
        self.world.pass(a, b);
        self.world.pass(a, c);
        let dropped = || {
            let local = self.local(a);
            local.voter_pin().is_none() && local.voter_refuses(&first)
        };
        self.until("voter a drops the first set", dropped).await;

        self.crash(5);
        self.forgotten(five).await;
        // The workers seen on the node are stored.
        for machine in [b, c] {
            self.crash(machine);
            self.start_on_node(machine).await;
        }
        self.whole().await;
        let asks = self.local(b);
        self.world.spawn(async move {
            let _ = asks.acquire().await;
        });
        let holds = || self.local(b).held().is_some();
        self.until("worker b holds", holds).await;
        let on_first: Vec<u64> = (1..=4)
            .filter(|&m| self.local(m).voter_pin().as_ref() == Some(&first))
            .collect();
        let seed = self.seed;
        assert!(self.local(a).voter_refuses(&first), "seed {seed}");
        assert_eq!(
            on_first, [0; 0],
            "seed {seed}: voter {a} refuses {first:?} for good, and those pinned it"
        );
        let voters = self.local(b).voters().unwrap();
        assert!(voters.contains(&five), "seed {seed}: {voters:?}");
    }

    /// Workers 1 to 5 are on the node, and one that placement ranks among
    /// the first five of the six crashes and leaves every view. Worker 6
    /// joins the node, learns of the one that left as it catches up, and
    /// places the set the others place: it gets the hold.
    async fn a_worker_joins_the_node_after_one_left(self) {
        for machine in 1..=5 {
            self.start_on_node(machine).await;
        }
        self.whole().await;
        self.caught_up().await;
        let one = self.worker(1).unwrap();
        let six = worker_id(&World::key(6).peer_id());
        let view = one.view();
        let all = View::new(0, view.members().iter().copied().chain([six]));
        let order = succession(one.mesh().salt(), &all, LOCAL.as_bytes());
        let gone = order.iter().find(|&&w| w != six).copied().unwrap();
        let knows = |m: u64| {
            let w = self.worker(m).unwrap();
            w.mesh().state.nearby(w.mesh()).contains(&gone)
        };
        self.until("every worker saw the one to go", || (1..=5).all(knows))
            .await;

        self.crash(self.machine_of(gone));
        self.forgotten(gone).await;
        self.start_on_node(6).await;
        self.until("worker 6 has caught up", || {
            !self.worker(6).unwrap().is_catching_up()
        })
        .await;
        let asks = self.local(6);
        self.world.spawn(async move {
            let _ = asks.acquire().await;
        });
        let holds = || self.local(6).held().is_some();
        self.until("worker 6 holds", holds).await;
        let voters = self.local(6).voters().unwrap();
        assert!(voters.contains(&gone), "seed {}: {voters:?}", self.seed);
    }
}

/// A voter's empty `voters` answer is final for a hold of the node: rule 7
/// of the voter set (docs/protocol.md, section 9.5).
#[test]
fn a_set_refused_for_good_stays_refused_once_a_worker_on_the_node_left() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.a_worker_on_the_node_leaves());
    }
}

#[test]
fn a_worker_that_joins_the_node_places_over_those_that_left() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(group.a_worker_joins_the_node_after_one_left());
    }
}
