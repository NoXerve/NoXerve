//! Objects with two sets (docs/runbook.md): a key keeps its two sets until
//! every worker drops it, and so does a hold whose sets each have a
//! majority of their voters pinned; a hold none of whose sets has one is
//! healed by voter-set rule 7.

use std::path::PathBuf;

use noxerve_datatype::Value;

use super::*;
use crate::HoldError;

const N: usize = 4;

/// Four workers, sorted by id, with their peer keys and data directories in
/// one temporary directory.
struct Four {
    dir: tempfile::TempDir,
    ids: Vec<WorkerId>,
}

impl Four {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut keys: Vec<noxerve_net::PeerKey> = (0..N)
            .map(|_| noxerve_net::PeerKey::generate().unwrap())
            .collect();
        keys.sort_by_key(|k| crate::serve::worker_id(&k.peer_id()));
        let ids = keys
            .iter()
            .map(|k| crate::serve::worker_id(&k.peer_id()))
            .collect();
        let four = Self { dir, ids };
        for (i, key) in keys.iter().enumerate() {
            key.save(four.pem(i)).unwrap();
        }
        four
    }

    fn home(&self, i: usize) -> PathBuf {
        self.dir.path().join(i.to_string())
    }

    fn pem(&self, i: usize) -> PathBuf {
        self.dir.path().join(format!("{i}.pem"))
    }

    /// The workers but the one after worker `i`. Pinned so, no set has a
    /// majority.
    fn without_next(&self, i: usize) -> Vec<WorkerId> {
        (0..N)
            .filter(|j| *j != (i + 1) % N)
            .map(|j| self.ids[j])
            .collect()
    }

    /// Stores what each worker keeps after a start that caught up: key
    /// `split` of register `r` pinned to the set without the next worker,
    /// and the voter of hold `h` to `voters(i)`, at epoch 7.
    async fn store(&self, split: &(String, Vec<u8>), voters: impl Fn(usize) -> Vec<WorkerId>) {
        for (i, &me) in self.ids.iter().enumerate() {
            let open = || {
                let kinds = BTreeMap::from([("r".to_string(), StateKind::Register)]);
                let r = Replicas::new(me, 1, kinds);
                r.open_dir(&StoragePath::files(self.home(i)), false)
                    .unwrap();
                r
            };
            // A start after the one that caught up.
            drop(open());
            std::fs::remove_file(self.home(i).join("registers").join(CATCHING_UP)).unwrap();
            let r = open();
            crate::hold::store_voter(&StoragePath::files(self.home(i)), "h", me, &voters(i), 7);
            let query = Request::Query {
                id: RequestId::default(),
                epoch: 1,
            };
            let driver = Driver::os(Arc::new(noxerve_net::PeerKey::generate().unwrap()));
            let set = self.without_next(i);
            r.decide(&driver, split, me, &set, query).await.unwrap();
        }
    }

    /// Starts the four, and waits until each sees the others and caught up.
    async fn start(&self) -> Vec<crate::Worker> {
        let mut workers: Vec<crate::Worker> = Vec::new();
        for i in 0..N {
            let mut b = crate::Worker::builder("org.example.split")
                .admit_any()
                .key(noxerve_net::PeerKey::load(self.pem(i)).unwrap())
                .data_dir(self.home(i))
                .register("r")
                .hold("h");
            if let Some(first) = workers.first() {
                b = b.join(first.addrs()[0].clone());
            }
            workers.push(b.start().await.unwrap());
        }
        for w in &workers {
            while w.peers().len() < N || w.is_catching_up() {
                tokio::task::yield_now().await;
            }
        }
        workers
    }
}

/// What docs/runbook.md says of an object with two sets: an operation on
/// such a key fails and says so, and the workers name different voters of
/// such a hold. Once every worker dropped the files of the key and the
/// hold, with the whole group stopped, both start again on one set: the key
/// empty, the hold from epoch 1. Other keys keep their values.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_with_two_sets_starts_again_once_every_worker_dropped_it() {
    let four = Four::new();
    let split = ("r".to_string(), b"split".to_vec());
    let whole = ("r".to_string(), b"whole".to_vec());
    // Voters 0 and 1 of the hold are pinned to the set of 0, 1 and 2,
    // voters 2 and 3 to the set of 1, 2 and 3: each set is pinned by a
    // majority of its voters, so neither is refused for good by most of
    // them (rule 7), and neither is dropped.
    let pinned = |i: usize| -> Vec<WorkerId> {
        let first = if i < 2 { 0 } else { 1 };
        four.ids[first..first + 3].to_vec()
    };
    four.store(&split, pinned).await;
    let workers = four.start().await;
    let one = Value::Int(1);
    for (i, w) in workers.iter().enumerate() {
        assert_eq!(w.hold("h").unwrap().voters(), Some(pinned(i)));
        let r = w.register("r").unwrap();
        let failure = r
            .compare_and_set(&split.1, None, Some(&one), vec![])
            .await
            .unwrap_err();
        assert_eq!(failure.kind, FailureKind::Unavailable, "{failure:?}");
        assert!(failure.message.contains("name different replica sets"));
    }
    let r = workers[0].register("r").unwrap();
    r.compare_and_set(&whole.1, None, Some(&one), vec![])
        .await
        .unwrap();
    for w in workers {
        w.shutdown().await;
    }
    for i in 0..N {
        let root = four.home(i).join("registers");
        std::fs::remove_file(root.join(hex(b"r")).join(hex(&split.1))).unwrap();
        let voter = StoragePath::files(four.home(i))
            .join("holds")
            .join(hex(b"h"));
        crate::hold::voted_marker(&voter).remove().unwrap();
        voter.remove().unwrap();
    }
    let workers = four.start().await;
    let token = workers[0].hold("h").unwrap().acquire().await.unwrap();
    assert_eq!(token.epoch, 1);
    for (i, w) in workers.iter().enumerate() {
        let r = w.register("r").unwrap();
        let swap = r
            .compare_and_set(&split.1, None, Some(&one), vec![])
            .await
            .unwrap();
        assert_eq!(matches!(swap, crate::Swap::Done), i == 0, "{swap:?}");
        let swap = r
            .compare_and_set(&whole.1, None, Some(&one), vec![])
            .await
            .unwrap();
        assert!(matches!(swap, crate::Swap::Found(Some(_))), "{swap:?}");
    }
    for w in workers {
        w.shutdown().await;
    }
}

/// A hold whose voters are each pinned to the set without the next worker:
/// no set has a majority of its voters pinned, so each is refused for good
/// by most of them, and a voter drops its pin on the answers to its own
/// worker's request (rule 7). The hold ends on one set: every worker gets
/// it there in turn, past the epochs the voters granted before. Or, if the
/// set placed is one that most of its voters dropped, the program is told.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_none_of_whose_sets_has_a_majority_ends_on_one_set() {
    let four = Four::new();
    let split = ("r".to_string(), b"split".to_vec());
    four.store(&split, |i| four.without_next(i)).await;
    let workers = four.start().await;
    let hold = |i: usize| workers[i].hold("h").unwrap();
    match hold(0).acquire().await {
        Ok(token) => {
            assert!(token.epoch > 7, "{token:?}");
            let set = hold(0).voters().unwrap();
            hold(0).release().await.unwrap();
            for i in 1..N {
                let token = hold(i).acquire().await.unwrap();
                assert!(token.epoch > 7, "{token:?}");
                assert_eq!(hold(i).voters().as_ref(), Some(&set));
                hold(i).release().await.unwrap();
            }
        }
        Err(HoldError::FirstSets) => {
            // Most of the voters of the set it asks never pin it.
            let (asked, _) = hold(0).first_sets().unwrap();
            let voters = (0..N).filter(|&i| asked.contains(&four.ids[i]));
            let away = voters.filter(|&i| hold(i).voter_pin().as_ref() != Some(&asked));
            assert!(away.count() > asked.len() / 2, "{asked:?}");
        }
        Err(e) => panic!("{e:?}"),
    }
    for w in workers {
        w.shutdown().await;
    }
}
