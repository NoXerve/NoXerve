//! Log compaction driven by a real hold: the holder of the log's hold
//! chooses cuts under its epoch. When the hold moves to another
//! member, the new holder's cuts go on from the old ones, and cuts made
//! under the old token are refused by replicas that have seen the new one.

use std::collections::BTreeMap;

use noxerve_placement::WorkerId;
use noxerve_replication::Stamp;
use noxerve_replication::hold::{
    HoldCandidate, HoldConfig, HoldVoter, Instance, Output, Scheme, Signature, SignatureScheme,
    SignedReply, Signer, Verdict, VoterKey,
};
use noxerve_replication::log::{Compactor, Entry, LogMessage, LogReplica};

/// Signatures for the test: a key names its worker, and a signature is a
/// keyed hash of the message.
struct TestScheme;

impl SignatureScheme for TestScheme {
    fn name(&self) -> &'static str {
        "test"
    }

    fn verify(&self, key: &VoterKey, message: &[u8], signature: &Signature) -> bool {
        *signature == Key(self.owner(key)).sign(message)
    }

    fn owner(&self, key: &VoterKey) -> WorkerId {
        u64::from_be_bytes(key[..8].try_into().unwrap())
    }
}

static TEST: TestScheme = TestScheme;

struct Key(WorkerId);

impl Signer for Key {
    fn key(&self) -> VoterKey {
        let mut k = [0u8; 32];
        k[..8].copy_from_slice(&self.0.to_be_bytes());
        k
    }

    fn sign(&self, message: &[u8]) -> Signature {
        let mut h = blake3::Hasher::new_keyed(&self.key());
        h.update(message);
        let mut out = [0u8; 64];
        h.finalize_xof().fill(&mut out);
        out
    }
}

fn fold(state: &mut Vec<u8>, e: &Entry) {
    state.extend(e.writer.to_le_bytes());
    state.extend(e.seq.to_le_bytes());
    state.extend(&e.payload);
}

/// Three workers, each a hold voter, a hold candidate and a log replica.
/// Hold messages are delivered at once, except to and from workers that
/// are down.
struct World {
    voters: BTreeMap<WorkerId, HoldVoter>,
    cands: BTreeMap<WorkerId, HoldCandidate>,
    logs: BTreeMap<WorkerId, LogReplica>,
    down: Vec<WorkerId>,
}

impl World {
    fn new() -> Self {
        let config = HoldConfig::new([1, 2, 3])
            .unwrap()
            .with_scheme(Scheme::new(&TEST));
        Self {
            voters: (1..=3).map(|v| (v, HoldVoter::new())).collect(),
            cands: (1..=3)
                .map(|c| (c, HoldCandidate::new(c, 1, config.clone(), c as u32 - 1)))
                .collect(),
            logs: (1..=3).map(|r| (r, LogReplica::new(r, fold))).collect(),
            down: Vec::new(),
        }
    }

    fn run(&mut self, from: WorkerId, out: Vec<Output>) {
        let mut queue: Vec<(WorkerId, Output)> = out.into_iter().map(|o| (from, o)).collect();
        while let Some((from, o)) = queue.pop() {
            let (by, next) = match o {
                Output::Request(v, req) if !self.down.contains(&v) => {
                    let reply = self.voters.get_mut(&v).unwrap().handle(from, &req);
                    queue.extend(self.due(v));
                    let signed =
                        SignedReply::sign(reply, from, &Instance::default(), 0, 0, &Key(v));
                    (from, self.cands.get_mut(&from).unwrap().handle(v, signed))
                }
                Output::Withdraw(v, round) if !self.down.contains(&v) => {
                    self.voters.get_mut(&v).unwrap().withdraw(from, round);
                    queue.extend(self.due(v));
                    continue;
                }
                Output::Peer(to, msg) if !self.down.contains(&to) => {
                    (to, self.cands.get_mut(&to).unwrap().handle_peer(from, msg))
                }
                Output::Request(..)
                | Output::Peer(..)
                | Output::Withdraw(..)
                | Output::Event(_) => {
                    continue;
                }
            };
            queue.extend(next.into_iter().map(|o| (by, o)));
        }
    }

    /// What voter `v` answers waiting candidates now, as they take it.
    fn due(&mut self, v: WorkerId) -> Vec<(WorkerId, Output)> {
        let mut out = Vec::new();
        while let Some((to, reply)) = self.voters.get_mut(&v).unwrap().due() {
            if self.down.contains(&to) {
                continue;
            }
            let signed = SignedReply::sign(reply, to, &Instance::default(), 0, 0, &Key(v));
            let next = self.cands.get_mut(&to).unwrap().handle(v, signed);
            out.extend(next.into_iter().map(|o| (to, o)));
        }
        out
    }

    /// `n` rounds of every worker that is up.
    fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            for id in 1..=3 {
                if !self.down.contains(&id) {
                    let c = self.cands.get_mut(&id).unwrap();
                    let mut out = c.heartbeat();
                    out.extend(c.resume());
                    self.run(id, out);
                }
            }
        }
    }

    /// The members that believe they have the hold, and their tokens.
    fn holders(&self) -> Vec<(WorkerId, Stamp)> {
        self.cands
            .iter()
            .filter_map(|(&id, c)| Some((id, c.holding()?)))
            .collect()
    }

    /// Every voter that is up learns membership's verdict on `member`.
    fn verdict(&mut self, member: WorkerId, verdict: Verdict) {
        for id in 1..=3 {
            if !self.down.contains(&id) {
                self.voters.get_mut(&id).unwrap().verdict(member, verdict);
                for (by, o) in self.due(id) {
                    self.run(by, vec![o]);
                }
            }
        }
    }

    fn append(&mut self, writer: WorkerId, payload: &[u8]) {
        let d = self
            .logs
            .get_mut(&writer)
            .unwrap()
            .append(payload.to_vec())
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
fn the_hold_holder_compacts_and_its_successor_goes_on() {
    let mut w = World::new();
    w.rounds(4);
    let [(first, token)] = w.holders()[..] else {
        panic!("one holder")
    };
    assert_eq!(first, 1, "the rank-0 candidate has the hold");
    for (i, writer) in [1, 2, 3, 1, 2].into_iter().enumerate() {
        w.append(writer, &[i as u8]);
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

    // The holder goes down; once membership declares it dead, worker 2
    // takes over under a newer epoch.
    w.down.push(1);
    w.rounds(50);
    assert!(
        w.holders().iter().all(|&(id, _)| id == 1),
        "no grant over a holder not declared dead"
    );
    w.verdict(1, Verdict::Dead);
    w.rounds(20);
    let holders: Vec<_> = w.holders().into_iter().filter(|&(id, _)| id != 1).collect();
    let [(second, newer)] = holders[..] else {
        panic!("one new holder: {holders:?}")
    };
    assert_eq!(second, 2);
    assert!(newer > token);
    w.append(2, b"x");
    w.append(3, b"y");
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
