//! The workloads that `noxerve-bench` measures, and the comparison of a
//! run with the committed baseline.
//!
//! Each workload is split into a setup, which is not measured, and one
//! operation, which is. The benchmarks in `benches/instructions.rs` count
//! the instructions each operation executes, under Valgrind's Callgrind;
//! [`compare`] holds those counts to `baseline.json`.
//!
//! | Workload | Operation |
//! |---|---|
//! | [`placement`] | `place` of 3 replicas, the full ranking, `place_on` with weights and needs, bounded loads over a ranking, one broadcast tree |
//! | [`datatype`] | NoxDataType encode and decode of a typical value |
//! | [`map`] | `map` merge of a delta, and the delta between two replicas |
//! | [`reconcile`] | a write into a content with digests, the digest of a range, and a cut into 32 parts, at two sizes |
//! | [`register`] | a `register` write and a read, run to completion against three replicas in memory |
//! | [`frame`] | encode and decode of the frames of a call and its reply |

pub mod compare;
pub mod counts;
pub mod crashes;
pub mod docs;
pub mod drift;
pub mod graph;
pub mod growth;
pub mod instructions;
pub mod replaced;

/// Placement: rankings, weights and needs, bounded loads, broadcast trees.
pub mod placement {
    use std::time::Duration;

    use noxerve_placement::balance::{LoadBound, LoadConfig, Loads, bounded, call_pair};
    use noxerve_placement::draw::DrawKey;
    use noxerve_placement::fanout::{FanoutPlan, FanoutTree};
    use noxerve_placement::{GroupSalt, Needs, Profile, View, WorkerId, place, place_on};

    /// A salt and a view of `n` members.
    pub fn view(n: u64) -> (GroupSalt, View) {
        (GroupSalt::derive(b"noxerve-bench"), View::new(1, 0..n))
    }

    /// `place` of 3 replicas for one key.
    pub fn place_3(input: &(GroupSalt, View)) -> Vec<WorkerId> {
        place(&input.0, &input.1, b"bench", b"some key", 3)
    }

    /// The full ranking of one key, as bounded loads and retries walk it.
    pub fn rank_all(input: &(GroupSalt, View)) -> Vec<WorkerId> {
        let n = input.1.members().len();
        place(&input.0, &input.1, b"bench", b"some key", n)
    }

    /// `n` nodes, every tenth with weight 4, a GPU and more memory.
    pub fn profiles(n: u64) -> (GroupSalt, Vec<(WorkerId, Profile)>, Needs) {
        let nodes = (0..n)
            .map(|w| {
                let big = w % 10 == 0;
                let profile = Profile {
                    weight: if big { 4 } else { 1 },
                    cluster: Some(if big { "a" } else { "b" }.into()),
                    features: if big {
                        ["gpu".to_string()].into()
                    } else {
                        Default::default()
                    },
                    amounts: [("ram-mb".to_string(), if big { 64_000 } else { 4_000 })].into(),
                };
                (w, profile)
            })
            .collect();
        let needs = Needs {
            features: Default::default(),
            at_least: [("ram-mb".to_string(), 2_000)].into(),
        };
        (GroupSalt::derive(b"noxerve-bench"), nodes, needs)
    }

    /// `place_on` of 3 replicas, weighted, every node eligible.
    pub fn place_on_3(input: &(GroupSalt, Vec<(WorkerId, Profile)>, Needs)) -> Vec<WorkerId> {
        let (salt, nodes, needs) = input;
        place_on(
            salt,
            nodes.iter().map(|(w, p)| (*w, p)),
            needs,
            b"bench",
            b"some key",
            3,
        )
    }

    /// A key's full ranking over `n` members, and loads that make the
    /// first quarter of it full.
    pub fn loaded_ranking(n: u64) -> (Vec<WorkerId>, Vec<u64>) {
        let ranked = rank_all(&view(n));
        let mut loads = vec![4u64; n as usize];
        for &w in ranked.iter().take(n as usize / 4) {
            loads[w as usize] = 12;
        }
        (ranked, loads)
    }

    /// Bounded loads: where the next call with this key goes.
    pub fn bounded_choice(input: &(Vec<WorkerId>, Vec<u64>)) -> Option<WorkerId> {
        let (ranked, loads) = input;
        bounded(ranked, |w| loads[w as usize], LoadBound::DEFAULT)
    }

    /// A view of `n` members, and the loads of a caller with one call in
    /// flight to every tenth.
    pub fn loaded(n: u64) -> (GroupSalt, View, Loads) {
        let (salt, view) = view(n);
        let mut loads = Loads::new(LoadConfig::default());
        for w in 0..n {
            loads.begin(w);
            if w % 10 != 0 {
                loads.end(w, Duration::ZERO, Duration::from_millis(1), true);
            }
        }
        (salt, view, loads)
    }

    /// Where a call with a key goes, and its retries: from the beginning of
    /// the key's ranking, or from all of it if that does not decide.
    pub fn keyed_call((salt, view, loads): &(GroupSalt, View, Loads)) -> Vec<WorkerId> {
        [8, view.members().len()]
            .into_iter()
            .find_map(|k| {
                let top = place(salt, view, b"bench", b"some key", k);
                loads.first_few(view, None, &top, 3, |_| 0)
            })
            .expect("the whole ranking decides")
    }

    /// Where a call without a key goes: the cheapest of two members drawn
    /// and this worker.
    pub fn any_call((_, view, loads): &(GroupSalt, View, Loads)) -> Option<WorkerId> {
        let pair = call_pair(&DrawKey::derive(b"bench"), b"some request id.", 0);
        loads.choose_in(view, &[], Some(0), Duration::ZERO, pair)
    }

    /// A broadcast plan over `n` members.
    pub fn plan(n: u64) -> FanoutPlan {
        let (salt, view) = view(n);
        FanoutPlan::new(&salt, &view)
    }

    /// The broadcast tree, fan-out 8, of one message.
    pub fn tree(plan: &FanoutPlan) -> FanoutTree {
        plan.tree(0, &7u64.to_be_bytes(), 8)
    }
}

/// NoxDataType values.
pub mod datatype {
    use noxerve_datatype::{CallableIndex, Payload, Value};
    use std::collections::BTreeMap;

    /// A typical call argument: a record of text, numbers, a list of 64
    /// numbers, 1 KiB of bytes, a nested record and a callable.
    pub fn value() -> Value {
        let mut inner = BTreeMap::new();
        inner.insert("id".to_string(), Value::Int(42));
        inner.insert("ok".to_string(), Value::Bool(true));
        inner.insert("ratio".to_string(), Value::Float(0.75));
        let mut record = BTreeMap::new();
        record.insert(
            "name".to_string(),
            Value::Text("a worker of NoXerve".into()),
        );
        record.insert(
            "samples".to_string(),
            Value::List((0..64).map(Value::Int).collect()),
        );
        record.insert("blob".to_string(), Value::Bytes(vec![7; 1024]));
        record.insert("inner".to_string(), Value::Map(inner));
        record.insert("reply".to_string(), Value::Callable(CallableIndex(0)));
        Value::Map(record)
    }

    /// Encodes `value` with one callable handle.
    pub fn encode(value: &Value) -> Payload<u32> {
        Payload::encode(value, vec![1]).expect("encodes")
    }

    /// [`value`], encoded.
    pub fn payload() -> Payload<u32> {
        encode(&value())
    }

    /// Decodes a payload.
    pub fn decode(payload: &Payload<u32>) -> Value {
        payload.decode().expect("decodes")
    }
}

/// `reconcile`: the ordered tree that sums the digests of a content.
pub mod reconcile {
    use noxerve_replication::reconcile::{Content, Digest, Item, Name, Range};

    /// A value with the counter of its write, hashed as a map's entry is.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Entry {
        counter: u64,
        value: [u8; 32],
    }

    impl Item<Vec<u8>> for Entry {
        fn join(&mut self, other: &Self) -> bool {
            let newer = other.counter > self.counter;
            if newer {
                *self = other.clone();
            }
            newer
        }

        fn hash128(&self, name: &Vec<u8>) -> u128 {
            let mut h = blake3::Hasher::new_derive_key("noxerve 2026 bench entry");
            h.update(&(name.len() as u64).to_be_bytes());
            h.update(name);
            h.update(&self.counter.to_be_bytes());
            h.update(&self.value);
            let hash = h.finalize();
            u128::from_be_bytes(hash.as_bytes()[..16].try_into().expect("16 bytes"))
        }

        fn weight(&self, name: &Vec<u8>) -> u64 {
            name.weight() + 40
        }
    }

    /// A content, the name of one item in its middle and a newer item for
    /// it, and a range that starts and ends within leaves.
    pub type Input = (Content<Vec<u8>, Entry>, Vec<u8>, Entry, Range<Vec<u8>>);

    fn name(k: u32) -> Vec<u8> {
        format!("key-{k:06}").into_bytes()
    }

    /// A content of `entries` entries, in the order in which a program that
    /// draws its keys would write them.
    pub fn content(entries: u32) -> Input {
        let entry = |counter| Entry {
            counter,
            value: [7; 32],
        };
        let mut content = Content::new();
        for k in 0..entries {
            // 7,919 is prime, and divides neither size.
            let k = (u64::from(k) * 7919 % u64::from(entries)) as u32;
            content.join(&name(k), &entry(1));
        }
        let range = Range::new(Some(name(entries / 5)), Some(name(entries / 5 * 4)));
        (content, name(entries / 2), entry(2), range)
    }

    /// Overwrites the item.
    pub fn write(input: &mut Input) -> bool {
        input.0.join(&input.1, &input.2)
    }

    /// The digest of the range.
    pub fn digest(input: &Input) -> Digest {
        input.0.digest(&input.3)
    }

    /// The whole content cut into 32 parts, with their digests.
    pub fn cut(input: &Input) -> usize {
        input.0.cut(&Range::all(), 32).len()
    }
}

/// The `map` CRDT.
pub mod map {
    use noxerve_placement::WorkerId;
    use noxerve_replication::map::{Delta, Map, MapReplica};

    /// A replica on worker `id`. (Constructors and writes are kept here, in
    /// one place, so a change of their signatures touches one function.)
    fn replica(id: WorkerId) -> MapReplica {
        MapReplica::new(id, 1)
    }

    fn put(replica: &mut MapReplica, key: u32, value: u32) {
        let _ = replica.put(
            format!("key-{key:06}").into_bytes(),
            value.to_be_bytes().to_vec(),
        );
    }

    /// A map of `entries` entries written by worker 1, and a delta from
    /// worker 2 that overwrites a tenth of them and adds as many new ones.
    pub fn with_delta(entries: u32) -> (Map, Delta) {
        let mut a = replica(1);
        for k in 0..entries {
            put(&mut a, k, k);
        }
        let mut b = replica(2);
        b.merge(&a.map().to_delta());
        let base = b.map().clone();
        let tenth = entries / 10;
        for k in 0..tenth {
            put(&mut b, k * 10, k);
            put(&mut b, entries + k, k);
        }
        (a.map().clone(), b.map().delta(&base))
    }

    /// Merges the delta into the map; returns what changed it.
    pub fn merge(input: &mut (Map, Delta)) -> Delta {
        input.0.merge(&input.1)
    }

    /// Two replicas of `entries` entries that differ in a hundredth of
    /// them.
    pub fn diverged(entries: u32) -> (Map, Map) {
        let (map, delta) = with_delta(entries);
        let mut newer = map.clone();
        let mut sparse = Delta::default();
        for (i, (k, c, e)) in delta.with_premises().enumerate() {
            if i % 20 == 0 {
                sparse.insert_with(k.to_vec(), c, e.clone());
            }
        }
        newer.merge(&sparse);
        (newer, map)
    }

    /// The optimal delta between two replicas.
    pub fn delta(input: &(Map, Map)) -> Delta {
        input.0.delta(&input.1)
    }

    /// Anti-entropy: the delta for a replica that sent its digest.
    pub fn delta_since(input: &(Map, Map)) -> Delta {
        input.0.delta_since(&input.1.digest())
    }
}

/// The leaderless quorum `register`, in memory.
pub mod register {
    use noxerve_placement::WorkerId;
    use noxerve_replication::register::{
        Config, Operation, Outcome, Outgoing, RegisterClient, RegisterReplica,
    };
    use std::collections::BTreeMap;

    /// A client and three replicas that hold a value.
    pub struct Cluster {
        client: RegisterClient,
        replicas: BTreeMap<WorkerId, RegisterReplica<Vec<u8>>>,
    }

    /// The client on worker 9. (Kept in one function, so a change of the
    /// constructor's signature touches one place.)
    fn client(config: Config) -> RegisterClient {
        RegisterClient::new(9, 0x5eed, config, 1)
    }

    /// Three replicas, a client, and one value written.
    pub fn cluster() -> Cluster {
        let config = Config::majority([1, 2, 3]).expect("a valid quorum");
        let mut cluster = Cluster {
            client: client(config),
            replicas: [1, 2, 3]
                .into_iter()
                .map(|r| (r, RegisterReplica::new(1)))
                .collect(),
        };
        write(&mut cluster);
        cluster
    }

    /// Runs `op` to completion, every request answered at once.
    fn complete(
        replicas: &mut BTreeMap<WorkerId, RegisterReplica<Vec<u8>>>,
        mut op: Operation<Vec<u8>>,
        mut out: Outgoing<Vec<u8>>,
    ) -> Outcome<Vec<u8>> {
        while let Some((to, request)) = out.pop() {
            let replica = replicas.get_mut(&to).expect("a replica");
            if let Some(reply) = replica.handle(0, &[1, 2, 3], request) {
                out.extend(op.handle(to, reply));
            }
        }
        op.outcome().cloned().expect("the operation completed")
    }

    /// A write of 64 bytes, from start to completion.
    pub fn write(cluster: &mut Cluster) -> Outcome<Vec<u8>> {
        let (op, out) = cluster.client.write(vec![3u8; 64]);
        complete(&mut cluster.replicas, op, out)
    }

    /// A read, from start to completion.
    pub fn read(cluster: &mut Cluster) -> Outcome<Vec<u8>> {
        let (op, out) = cluster.client.read();
        complete(&mut cluster.replicas, op, out)
    }

    /// A compare-and-set that succeeds, from start to completion.
    pub fn compare_and_set(cluster: &mut Cluster) -> Outcome<Vec<u8>> {
        let (op, out) = cluster
            .client
            .compare_and_set(Some(vec![3u8; 64]), vec![4u8; 64]);
        complete(&mut cluster.replicas, op, out)
    }
}

/// The frames workers exchange on a link.
pub mod frame {
    use noxerve_runtime::wire::{self, Call, Frame, Reply, Returned};

    /// A call with a key and one argument (the value of
    /// [`crate::datatype::value`], without its callable).
    pub fn call() -> Frame {
        let mut arg = crate::datatype::value();
        if let noxerve_datatype::Value::Map(m) = &mut arg {
            m.remove("reply");
        }
        Frame::Call(Call {
            id: 17,
            function: "org.example.store.put".into(),
            args: vec![arg],
            callables: vec![],
            key: Some(b"user/1234".to_vec()),
            deadline_ms: 5_000,
            idempotent: true,
            any: false,
            credential: None,
            credential_ref: None,
            caller_peer: None,
            request: None,
            root: None,
            mark: None,
        })
    }

    /// The reply to [`call`], with a small record.
    pub fn reply() -> Frame {
        let value = noxerve_datatype::Value::Map(
            [
                ("stored".to_string(), noxerve_datatype::Value::Bool(true)),
                ("version".to_string(), noxerve_datatype::Value::Int(8)),
            ]
            .into(),
        );
        Frame::Reply(Reply {
            id: 17,
            result: Ok(Returned {
                value,
                callables: vec![],
            }),
        })
    }

    /// A frame's bytes.
    pub fn encode(frame: &Frame) -> Vec<u8> {
        wire::encode(frame).expect("encodes").to_vec()
    }

    /// A frame from its bytes.
    pub fn decode(bytes: &[u8]) -> Frame {
        wire::decode(bytes).expect("decodes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workloads_run() {
        let v = placement::view(100);
        assert_eq!(placement::place_3(&v).len(), 3);
        assert_eq!(placement::rank_all(&v).len(), 100);
        assert_eq!(placement::place_on_3(&placement::profiles(100)).len(), 3);
        let loaded = placement::loaded_ranking(100);
        assert_ne!(placement::bounded_choice(&loaded), Some(loaded.0[0]));
        assert_eq!(placement::tree(&placement::plan(100)).len(), 100);

        let value = datatype::value();
        assert_eq!(datatype::decode(&datatype::encode(&value)), value);

        let mut merging = map::with_delta(1000);
        assert_eq!(map::merge(&mut merging).len(), 200);
        let diverged = map::diverged(1000);
        assert_eq!(map::delta(&diverged).len(), 10);
        assert!(map::delta_since(&diverged).len() >= 10);

        let mut cluster = register::cluster();
        assert!(matches!(
            register::write(&mut cluster),
            noxerve_replication::register::Outcome::Written { .. }
        ));
        assert!(matches!(
            register::read(&mut cluster),
            noxerve_replication::register::Outcome::Read { value: Some(_), .. }
        ));
        assert!(matches!(
            register::compare_and_set(&mut cluster),
            noxerve_replication::register::Outcome::Swapped { .. }
        ));

        for f in [frame::call(), frame::reply()] {
            assert_eq!(frame::decode(&frame::encode(&f)), f);
        }
    }
}
