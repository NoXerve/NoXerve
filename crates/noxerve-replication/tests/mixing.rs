//! Mixing rungs (M3): a `map` write whose value comes from a `register`
//! read names the read's tag as its premise, so the map orders the key's
//! writes as the register ordered the values they were made from.
//!
//! The scenario is a configuration that every worker follows: a change
//! reads the current version from a register, stores the next one with a
//! compare-and-set, and writes the news of it under one key of a map that
//! every worker watches. A worker that was cut off while the others changed
//! the configuration makes the next change: it read the newest version from
//! the register, but merged none of the news before it, so its Lamport
//! counter is far below theirs.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;
use noxerve_replication::map::{MapMessage, MapReplica, Outcome, Premise};
use noxerve_replication::register::{
    self, Config, Operation, Outgoing, RegisterClient, RegisterReplica,
};

const NEWS: &[u8] = b"version";

/// Four workers, 1 to 4, each with a replica of the map; workers 1 to 3
/// keep the register.
struct Cluster {
    registers: BTreeMap<WorkerId, RegisterReplica<u64>>,
    clients: Vec<RegisterClient>,
    maps: Vec<MapReplica>,
}

impl Cluster {
    fn new() -> Self {
        let config = Config::majority([1, 2, 3]).unwrap();
        Self {
            registers: (1..=3).map(|w| (w, RegisterReplica::new(1))).collect(),
            clients: (1..=4)
                .map(|w| RegisterClient::new(w, 1, config.clone(), 1))
                .collect(),
            maps: (1..=4).map(|w| MapReplica::new(w, 1)).collect(),
        }
    }

    /// Runs a register operation of worker `at` to its end, every message
    /// delivered.
    fn run(
        &mut self,
        at: usize,
        (mut op, out): (Operation<u64>, Outgoing<u64>),
    ) -> register::Outcome<u64> {
        let from = self.maps[at].id();
        let mut queue = out;
        while let Some((to, request)) = queue.pop() {
            let reply = self
                .registers
                .get_mut(&to)
                .unwrap()
                .handle(from, &[], request);
            queue.extend(op.handle(to, reply));
        }
        op.outcome()
            .cloned()
            .expect("every message delivered: the operation ends")
    }

    /// Worker `at` changes the configuration: it reads the version, stores
    /// the next one with a compare-and-set, and returns the new version
    /// with the tag it was stored with.
    fn next_version(&mut self, at: usize) -> (u64, Premise) {
        let read = self.clients[at].read();
        let register::Outcome::Read { value, .. } = self.run(at, read) else {
            panic!("a read reads")
        };
        let next = value.unwrap_or(0) + 1;
        let cas = self.clients[at].compare_and_set(value, next);
        match self.run(at, cas) {
            register::Outcome::Swapped { tag } => (next, tag),
            other => panic!("no other change runs: {other:?}"),
        }
    }

    /// Worker `at` changes the configuration and writes the news of it,
    /// delivering the delta to the workers in `reach`.
    fn change(&mut self, at: usize, reach: &[usize]) -> u64 {
        let (version, tag) = self.next_version(at);
        let news = self.maps[at].put_after(NEWS.to_vec(), version.to_be_bytes().to_vec(), tag);
        let Outcome::Written(delta) = news else {
            panic!("the newest version's news is never superseded: {news:?}")
        };
        self.deliver(&delta, reach);
        version
    }

    fn deliver(&mut self, msg: &MapMessage, reach: &[usize]) {
        for &to in reach {
            self.maps[to].handle(msg.clone());
        }
    }

    /// Full anti-entropy, every pair of workers in both directions.
    fn sync(&mut self) {
        for a in 0..self.maps.len() {
            for b in 0..self.maps.len() {
                if a == b {
                    continue;
                }
                let digest = self.maps[a].sync();
                if let Some(repair) = self.maps[b].handle(digest)
                    && let Some(back) = self.maps[a].handle(repair)
                {
                    self.maps[b].handle(back);
                }
            }
        }
    }

    fn news(&self, at: usize) -> Option<u64> {
        let v = self.maps[at].get(NEWS)?;
        Some(u64::from_be_bytes(v.try_into().unwrap()))
    }
}

/// A worker that missed the news of the last changes changes the
/// configuration: every worker ends with the news of the version it wrote,
/// though it wrote it with a smaller Lamport counter than the news it
/// replaces. Written without its premise, the same news would be dropped
/// by every other worker, with no error and no watch event.
#[test]
fn a_change_by_a_worker_that_missed_the_news_is_news() {
    let mut c = Cluster::new();
    let all = [0, 1, 2, 3];
    c.change(1, &all);
    // Worker 1 is cut off from the map while worker 0 changes the
    // configuration five times.
    for _ in 0..5 {
        c.change(0, &[0, 2, 3]);
    }
    // Back, worker 1 makes the next change: version 7.
    let (version, tag) = c.next_version(1);
    assert_eq!(version, 7);
    assert!(c.maps[1].counter() < c.maps[0].counter());
    let value = version.to_be_bytes().to_vec();

    // Without the premise, the news loses to the news of version 6 at
    // every worker that holds it.
    let mut plain = c.maps[1].clone();
    let lost = plain.put(NEWS.to_vec(), value.clone());
    let mut other = c.maps[0].clone();
    other.handle(lost);
    assert_eq!(other.get(NEWS), Some(&6u64.to_be_bytes()[..]));

    // With it, the news wins everywhere, before and after anti-entropy.
    let Outcome::Written(news) = c.maps[1].put_after(NEWS.to_vec(), value, tag) else {
        panic!("worker 1 holds only the news of version 1")
    };
    c.deliver(&news, &all);
    for at in all {
        assert_eq!(c.news(at), Some(7), "worker {at}");
    }
    c.sync();
    for at in all {
        assert_eq!(c.news(at), Some(7), "worker {at}");
        assert_eq!(c.maps[at].map(), c.maps[0].map());
        assert_eq!(c.maps[at].map().premise(NEWS), Some(tag));
    }
}

/// A worker whose read is older than the news it holds learns that its
/// write was superseded, and changes nothing.
#[test]
fn news_of_an_older_version_is_superseded_and_says_so() {
    let mut c = Cluster::new();
    let all = [0, 1, 2, 3];
    let (old, old_tag) = c.next_version(3);
    // Another worker changes the configuration again before worker 3
    // writes the news of its change, and worker 3 merges that news.
    c.change(0, &all);
    let before = c.maps[3].map().clone();
    let outcome = c.maps[3].put_after(NEWS.to_vec(), old.to_be_bytes().to_vec(), old_tag);
    let Outcome::Superseded { premise } = outcome else {
        panic!("the news of version {old} is older than the news held: {outcome:?}")
    };
    assert!(premise > old_tag);
    assert_eq!(Some(premise), c.maps[3].map().premise(NEWS));
    assert_eq!(c.maps[3].map(), &before);
    assert_eq!(c.news(3), Some(old + 1));
}

/// Two workers change the configuration one after the other, each before
/// it merged the other's news: every worker ends with the news of the later
/// version, though its writer's counter is the smaller, whatever the order
/// of delivery.
#[test]
fn changes_that_missed_each_others_news_converge_on_the_later_one() {
    for first in [0usize, 1] {
        let mut c = Cluster::new();
        // Worker 0 writes many entries of other keys: its counter is large.
        for i in 0..20u8 {
            let m = c.maps[0].put(vec![i], vec![i]);
            c.deliver(&m, &[2, 3]);
        }
        let (v0, t0) = c.next_version(0);
        let (v1, t1) = c.next_version(1);
        assert!(v0 < v1 && t0 < t1);
        let news = |c: &mut Cluster, at: usize, v: u64, t: Premise| match c.maps[at].put_after(
            NEWS.to_vec(),
            v.to_be_bytes().to_vec(),
            t,
        ) {
            Outcome::Written(m) => m,
            o => panic!("{o:?}"),
        };
        let n0 = news(&mut c, 0, v0, t0);
        let n1 = news(&mut c, 1, v1, t1);
        assert!(c.maps[1].counter() < c.maps[0].counter());
        let order = if first == 0 { [&n0, &n1] } else { [&n1, &n0] };
        for m in order {
            c.deliver(m, &[0, 1, 2, 3]);
        }
        c.sync();
        for at in 0..4 {
            assert_eq!(c.news(at), Some(v1), "worker {at}, {first} first");
        }
    }
}
