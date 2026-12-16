//! Log compaction driven by a real lease: the holder of the log's lease
//! chooses cuts under its fencing token. When the lease moves to another
//! member, the new holder's cuts go on from the old ones, and cuts made
//! under the old token are refused by replicas that have seen the new one.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::lease::{Instant, LeaseCandidate, LeaseConfig, LeaseVoter, Output};
use noxerve_replication::log::{Compactor, Entry, LogMessage, LogReplica};

const LEASE: u64 = 1_000;
const MARGIN: u64 = 100;

fn fold(state: &mut Vec<u8>, e: &Entry) {
    state.extend(e.writer.to_le_bytes());
    state.extend(e.seq.to_le_bytes());
    state.extend(&e.payload);
}

fn at(t: u64) -> Instant {
    Instant::new(0, t)
}

/// Three workers, each a lease voter, a lease candidate and a log replica.
/// Lease messages are delivered at once, except to and from workers that
/// are down.
struct World {
    voters: BTreeMap<WorkerId, LeaseVoter>,
    cands: BTreeMap<WorkerId, LeaseCandidate>,
    logs: BTreeMap<WorkerId, LogReplica>,
    down: Vec<WorkerId>,
}

impl World {
    fn new() -> Self {
        let config = LeaseConfig::new([1, 2, 3], LEASE, MARGIN).unwrap();
        Self {
            voters: (1..=3)
                .map(|v| (v, LeaseVoter::new(LEASE, at(0))))
                .collect(),
            cands: (1..=3)
                .map(|c| {
                    (
                        c,
                        LeaseCandidate::new(c, config.clone(), c as u32 - 1, 1, at(0)),
                    )
                })
                .collect(),
            logs: (1..=3).map(|r| (r, LogReplica::new(r, fold))).collect(),
            down: Vec::new(),
        }
    }

    fn run(&mut self, from: WorkerId, out: Vec<Output>, now: u64) {
        let mut queue: Vec<(WorkerId, Output)> = out.into_iter().map(|o| (from, o)).collect();
        while let Some((from, o)) = queue.pop() {
            let (by, next) = match o {
                Output::Request(v, req) if !self.down.contains(&v) => {
                    let reply = self.voters.get_mut(&v).unwrap().handle(from, req, at(now));
                    (
                        from,
                        self.cands.get_mut(&from).unwrap().handle(v, reply, at(now)),
                    )
                }
                Output::Peer(to, msg) if !self.down.contains(&to) => (
                    to,
                    self.cands
                        .get_mut(&to)
                        .unwrap()
                        .handle_peer(from, msg, at(now)),
                ),
                Output::Request(..) | Output::Peer(..) | Output::Event(_) => continue,
            };
            queue.extend(next.into_iter().map(|o| (by, o)));
        }
    }

    fn advance(&mut self, from: u64, to: u64) {
        for now in (from..to).step_by(10) {
            for id in 1..=3 {
                if !self.down.contains(&id) {
                    let out = self.cands.get_mut(&id).unwrap().tick(at(now));
                    self.run(id, out, now);
                }
            }
        }
    }

    fn holder(&self, now: u64) -> Option<(WorkerId, Stamp)> {
        self.cands
            .iter()
            .find_map(|(&id, c)| Some((id, c.holding(at(now))?)))
    }

    fn append(&mut self, writer: WorkerId, payload: &[u8], now: u64) {
        let d = self
            .logs
            .get_mut(&writer)
            .unwrap()
            .append(payload.to_vec(), now)
            .unwrap();
        for (&id, r) in &mut self.logs {
            if id != writer && !self.down.contains(&id) {
                assert_eq!(r.handle(d.clone()), None);
            }
        }
    }

    /// Anti-entropy from `from` to `to`, every message delivered.
    fn sync(&mut self, from: WorkerId, to: WorkerId) {
        let mut flight = vec![(to, from, self.logs[&from].sync())];
        while let Some((to, from, msg)) = flight.pop() {
            if let Some(reply) = self.logs.get_mut(&to).unwrap().handle(msg) {
                flight.push((from, to, reply));
            }
        }
    }

    /// One compaction round by `holder` under `token`, with the replicas
    /// that are up. Returns the cut message, if one was made.
    fn compact(&mut self, holder: WorkerId, token: Stamp) -> Option<LogMessage> {
        let mut c = Compactor::new([1, 2, 3], token).unwrap();
        for (&id, r) in &mut self.logs {
            if !self.down.contains(&id)
                && let Some(LogMessage::Ack(a)) = r.handle(c.query())
            {
                c.handle(id, a);
            }
        }
        if !c.missing().is_empty() {
            return None;
        }
        self.logs.get_mut(&holder).unwrap().compact(&c).unwrap()
    }
}

#[test]
fn the_lease_holder_compacts_and_its_successor_goes_on() {
    let mut w = World::new();
    w.advance(0, 200);
    let (first, token) = w.holder(200).expect("the rank-0 candidate holds the lease");
    assert_eq!(first, 1);
    for (i, writer) in [1, 2, 3, 1, 2].into_iter().enumerate() {
        w.append(writer, &[i as u8], 200 + i as u64);
    }
    let full = w.logs[&3].state();
    let cut = w.compact(first, token).expect("a cut");
    for (&id, r) in &mut w.logs {
        if id != first {
            assert_eq!(r.handle(cut.clone()), None);
        }
        assert_eq!(r.state(), full);
        assert!(r.log().is_empty());
    }
    let LogMessage::Cut(c1) = cut else { panic!() };
    assert_eq!(c1.token, token);

    // The holder goes down; after its lease runs out, worker 2 takes over
    // under a newer token.
    w.down.push(1);
    w.advance(200, 3_000);
    let (second, newer) = w.holder(3_000).expect("a new holder");
    assert_eq!(second, 2);
    assert!(newer > token);
    w.append(2, b"x", 3_000);
    w.append(3, b"y", 3_001);
    // With worker 1 down, nobody can compact: a cut needs every replica.
    assert_eq!(w.compact(second, newer), None);
    // Worker 1 is back, still believing in its old token. It catches up by
    // anti-entropy, and worker 2's round reaches every replica.
    w.down.clear();
    w.sync(2, 1);
    assert_eq!(w.logs[&1].log().digest(), w.logs[&2].log().digest());
    let LogMessage::Cut(c2) = w.compact(second, newer).expect("a newer cut") else {
        panic!()
    };
    assert!(c2.key > c1.key && c2.token == newer);
    for id in [1, 3] {
        assert_eq!(
            w.logs
                .get_mut(&id)
                .unwrap()
                .handle(LogMessage::Cut(c2.clone())),
            None
        );
    }
    let full = w.logs[&2].state();
    for r in w.logs.values() {
        assert_eq!(r.log().cut(), Some(&c2));
        assert_eq!(r.state(), full);
    }
    // A late round under the old token is refused everywhere.
    let mut old = Compactor::new([1, 2, 3], token).unwrap();
    for (&id, r) in &mut w.logs {
        assert_eq!(
            r.handle(old.query()),
            None,
            "replica {id} fences the old token"
        );
        old.handle(id, r.ack(token));
    }
    assert!(w.logs.get_mut(&1).unwrap().compact(&old).is_err());
}
