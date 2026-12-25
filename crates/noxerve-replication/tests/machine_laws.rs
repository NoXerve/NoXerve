//! The laws of every state machine (`noxerve-machine`) for the quorum
//! replicas and the hold voter: random requests, fed to replicas built
//! alike, give the same replies and the same states to store; and a copy
//! of a replica taken at any point answers as the replica does.

use noxerve_machine::{Machine, law};
use noxerve_replication::Stamp;
use noxerve_replication::epoch::{Epoch, EpochReplica, EpochRequest};
use noxerve_replication::hold::{HoldRequest, HoldVoter, Holder, RoundId, Verdict};
use noxerve_replication::machine::{ReplicaInput, VoterInput};
use noxerve_replication::register::{RegisterReplica, Request, RequestId, Tag};
use proptest::prelude::*;

fn epoch() -> impl Strategy<Value = Epoch> {
    (0u64..4, 1u64..4, 0u64..3, 0u64..3).prop_map(|(number, maker, incarnation, op)| Epoch {
        number,
        maker,
        incarnation,
        op,
    })
}

fn epoch_request() -> impl Strategy<Value = ReplicaInput<EpochRequest>> {
    let id = (0u64..3, 0u64..4, 0u32..2).prop_map(|(incarnation, op, attempt)| RequestId {
        incarnation,
        op,
        attempt,
    });
    (
        1u64..4,
        prop_oneof![
            id.clone().prop_map(|id| EpochRequest::Query { id }),
            id.clone().prop_map(|id| EpochRequest::Recover { id }),
            (id.clone(), epoch(), 0u64..4, 1u64..4).prop_map(|(id, ballot, since, bids)| {
                EpochRequest::Prepare {
                    id,
                    ballot,
                    since,
                    bids,
                }
            }),
            (id, epoch(), epoch()).prop_map(|(id, epoch, ballot)| EpochRequest::Store {
                id,
                epoch,
                ballot
            }),
        ],
    )
        .prop_map(|(from, request)| ReplicaInput {
            from,
            set: Vec::new(),
            request,
        })
}

fn tag() -> impl Strategy<Value = Tag> {
    (0u64..3, 0u64..3, 1u64..4, 0u64..3).prop_map(|(epoch, sequence, writer, op)| Tag {
        stamp: Stamp { epoch, sequence },
        writer,
        incarnation: 1,
        op,
    })
}

fn register_request() -> impl Strategy<Value = ReplicaInput<Request<u8>>> {
    let id = (0u64..3, 0u64..4, 0u32..2).prop_map(|(incarnation, op, attempt)| RequestId {
        incarnation,
        op,
        attempt,
    });
    (
        1u64..4,
        prop_oneof![
            (id.clone(), 0u64..3).prop_map(|(id, epoch)| Request::Query { id, epoch }),
            id.clone().prop_map(|id| Request::Recover { id }),
            (id.clone(), 0u64..3, tag()).prop_map(|(id, epoch, ballot)| Request::Prepare {
                id,
                epoch,
                ballot
            }),
            (id.clone(), tag()).prop_map(|(id, ballot)| Request::Finished { id, ballot }),
            (id, 0u64..3, tag(), proptest::option::of(any::<u8>()), tag()).prop_map(
                |(id, epoch, tag, value, origin)| Request::Store {
                    id,
                    epoch,
                    tag,
                    value,
                    lineage: vec![origin],
                }
            ),
        ],
        proptest::sample::subsequence(vec![1u64, 2, 3], 0..=3),
    )
        .prop_map(|(from, request, set)| ReplicaInput { from, set, request })
}

fn voter_input() -> impl Strategy<Value = VoterInput> {
    let round = (0u64..3, 0u64..4).prop_map(|(incarnation, seq)| RoundId { incarnation, seq });
    let token = (0u64..3, 0u64..3).prop_map(|(epoch, sequence)| Stamp { epoch, sequence });
    let holder = (1u64..4, 0u64..3).prop_map(|(worker, incarnation)| Holder {
        worker,
        incarnation,
    });
    let request = prop_oneof![
        (round.clone(), 0u64..3, any::<bool>()).prop_map(|(round, version, probe)| {
            HoldRequest::PreVote {
                round,
                version,
                probe,
            }
        }),
        (round.clone(), token.clone(), 0u64..3).prop_map(|(round, token, version)| {
            HoldRequest::Grant {
                round,
                token,
                version,
            }
        }),
        (round.clone(), token.clone(), 0u64..3).prop_map(|(round, token, version)| {
            HoldRequest::Confirm {
                round,
                token,
                version,
                certificate: None,
            }
        }),
        (
            round,
            token,
            proptest::option::of(holder),
            0u64..3,
            any::<bool>()
        )
            .prop_map(
                |(round, token, successor, version, waits)| HoldRequest::Release {
                    round,
                    token,
                    successor,
                    version,
                    waits,
                }
            ),
    ];
    let verdict = prop_oneof![
        Just(Verdict::Alive),
        Just(Verdict::Suspect),
        Just(Verdict::Dead)
    ];
    prop_oneof![
        4 => (1u64..4, request).prop_map(|(from, request)| VoterInput::Request { from, link: 0, request, proven: false }),
        1 => (1u64..4, 0u64..3, verdict).prop_map(|(m, i, v)| VoterInput::Verdict(m, i, v)),
        1 => (1u64..4, 0u64..3).prop_map(|(m, i)| VoterInput::Lifetime(m, i)),
    ]
}

/// A voter's driver stores what each vote asks to store before the next
/// input, as the runtime's desk does: the inputs with the stores fed back.
fn with_stores(inputs: Vec<VoterInput>) -> Vec<VoterInput> {
    let mut voter = HoldVoter::new();
    let mut fed = Vec::new();
    for input in inputs {
        let mut out = Vec::new();
        voter.step(input.clone(), &mut out);
        fed.push(input);
        for o in out {
            if let Some(durable) = o.store {
                voter.step(VoterInput::Stored(durable.clone()), &mut Vec::new());
                fed.push(VoterInput::Stored(durable));
            }
        }
    }
    fed
}

proptest! {
    #[test]
    fn epoch_replica_is_deterministic(inputs in proptest::collection::vec(epoch_request(), 0..40)) {
        law::determinism(|| EpochReplica::new(1), &inputs).map_err(|d| TestCaseError::fail(d.to_string()))?;
        law::whole_state(EpochReplica::new(1), &inputs[..inputs.len().min(12)])
            .map_err(|d| TestCaseError::fail(d.to_string()))?;
    }

    #[test]
    fn register_replica_is_deterministic(inputs in proptest::collection::vec(register_request(), 0..40)) {
        law::determinism(|| RegisterReplica::<u8>::new(1), &inputs)
            .map_err(|d| TestCaseError::fail(d.to_string()))?;
        law::whole_state(RegisterReplica::<u8>::new(1), &inputs[..inputs.len().min(12)])
            .map_err(|d| TestCaseError::fail(d.to_string()))?;
    }

    #[test]
    fn hold_voter_is_deterministic(inputs in proptest::collection::vec(voter_input(), 0..40)) {
        let inputs = with_stores(inputs);
        law::determinism(HoldVoter::new, &inputs).map_err(|d| TestCaseError::fail(d.to_string()))?;
        law::whole_state(HoldVoter::new(), &inputs[..inputs.len().min(12)])
            .map_err(|d| TestCaseError::fail(d.to_string()))?;
    }
}

mod blobs {
    //! Three blob stores, as one composite state machine whose inputs are
    //! a schedule: puts and pins at one store, ticks, and the delivery or
    //! loss of each message on its way.

    use noxerve_machine::{Machine, law};
    use noxerve_placement::WorkerId;
    use noxerve_replication::blob::{
        BlobConfig, BlobId, BlobMessage, BlobOutput, BlobStore, Manifest, MemoryStorage,
    };
    use noxerve_replication::machine::{BlobInput, BlobStoreOutput};
    use proptest::prelude::*;

    #[derive(Clone, Debug)]
    enum Step {
        Put(usize, u8),
        Pin(usize, u8),
        Unpin(usize, u8),
        Tick(usize),
        Collect(usize),
        Deliver(usize),
        Lose(usize),
    }

    #[derive(Clone)]
    struct Net {
        stores: Vec<BlobStore<MemoryStorage>>,
        wire: Vec<(WorkerId, WorkerId, BlobMessage)>,
    }

    const IDS: [WorkerId; 3] = [1, 2, 3];

    fn blob(n: u8) -> (Manifest, Vec<Vec<u8>>) {
        Manifest::split(&vec![n; 3 + usize::from(n) * 5], 4).unwrap()
    }

    impl Net {
        fn new() -> Self {
            Net {
                stores: IDS
                    .iter()
                    .map(|&id| BlobStore::new(id, BlobConfig::default(), MemoryStorage::new()))
                    .collect(),
                wire: Vec::new(),
            }
        }

        fn input(&mut self, i: usize, input: BlobInput, out: &mut Vec<BlobStoreOutput>) {
            let mut o = Vec::new();
            self.stores[i].step(input, &mut o);
            for o in o {
                match o {
                    BlobStoreOutput::Out(BlobOutput::Send(to, m)) => {
                        self.wire.push((IDS[i], to, m));
                    }
                    o => out.push(o),
                }
            }
        }
    }

    impl Machine for Net {
        type Input = Step;
        type Output = BlobStoreOutput;

        fn step(&mut self, step: Step, out: &mut Vec<BlobStoreOutput>) {
            let others = |i: usize| -> Vec<WorkerId> {
                IDS.iter().copied().filter(|&w| w != IDS[i]).collect()
            };
            match step {
                Step::Put(i, n) => {
                    let (manifest, chunks) = blob(n % 3);
                    let sources = others(i % 3);
                    self.input(
                        i % 3,
                        BlobInput::Put {
                            manifest,
                            chunks,
                            holder: vec![1],
                            sources,
                        },
                        out,
                    );
                }
                Step::Pin(i, n) => {
                    let id: BlobId = blob(n % 3).0.id();
                    let sources = others(i % 3);
                    self.input(
                        i % 3,
                        BlobInput::Pin {
                            blob: id,
                            manifest: None,
                            holder: vec![2],
                            sources,
                        },
                        out,
                    );
                }
                Step::Unpin(i, n) => {
                    let id = blob(n % 3).0.id();
                    self.input(i % 3, BlobInput::Unpin(id, vec![1 + n % 2]), out);
                }
                Step::Tick(i) => self.input(i % 3, BlobInput::Tick, out),
                Step::Collect(i) => self.input(i % 3, BlobInput::Collect, out),
                Step::Lose(k) if !self.wire.is_empty() => {
                    let n = self.wire.len();
                    self.wire.remove(k % n);
                }
                Step::Deliver(k) if !self.wire.is_empty() => {
                    let n = self.wire.len();
                    let (from, to, m) = self.wire.remove(k % n);
                    let i = IDS.iter().position(|&w| w == to).unwrap();
                    self.input(i, BlobInput::Receive(from, m), out);
                }
                Step::Lose(_) | Step::Deliver(_) => {}
            }
        }
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            1 => (0usize..3, any::<u8>()).prop_map(|(i, n)| Step::Put(i, n)),
            1 => (0usize..3, any::<u8>()).prop_map(|(i, n)| Step::Pin(i, n)),
            1 => (0usize..3, any::<u8>()).prop_map(|(i, n)| Step::Unpin(i, n)),
            4 => (0usize..3).prop_map(Step::Tick),
            1 => (0usize..3).prop_map(Step::Collect),
            10 => (0usize..64).prop_map(Step::Deliver),
            1 => (0usize..64).prop_map(Step::Lose),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Whatever the schedule, the network of blob stores is
        /// deterministic, and a copy of it at any point behaves as it does.
        #[test]
        fn the_blob_network_obeys_the_laws_of_state_machines(
            steps in prop::collection::vec(step(), 1..300)
        ) {
            prop_assert!(law::determinism(Net::new, &steps).is_ok());
            prop_assert!(law::whole_state(Net::new(), &steps).is_ok());
        }
    }

    /// The schedules reach a copy: a blob put at one store, with every
    /// message delivered, is complete at a store that pins it.
    #[test]
    fn a_pinned_blob_arrives_when_every_message_is_delivered() {
        let mut net = Net::new();
        net.step(Step::Put(0, 1), &mut Vec::new());
        net.step(Step::Pin(1, 1), &mut Vec::new());
        for _ in 0..50 {
            net.step(Step::Tick(1), &mut Vec::new());
            while !net.wire.is_empty() {
                net.step(Step::Deliver(0), &mut Vec::new());
            }
        }
        assert!(net.stores[1].is_complete(blob(1).0.id()));
    }
}
