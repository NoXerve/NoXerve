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
    (0u64..4, 1u64..4, 0u64..3).prop_map(|(number, maker, incarnation)| Epoch {
        number,
        maker,
        incarnation,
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
            (id.clone(), epoch()).prop_map(|(id, ballot)| EpochRequest::Prepare { id, ballot }),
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
        (round.clone(), 0u64..3)
            .prop_map(|(round, version)| HoldRequest::PreVote { round, version }),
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
            }
        }),
        (round, token, proptest::option::of(holder), 0u64..3).prop_map(
            |(round, token, successor, version)| HoldRequest::Release {
                round,
                token,
                successor,
                version
            }
        ),
    ];
    let verdict = prop_oneof![
        Just(Verdict::Alive),
        Just(Verdict::Suspect),
        Just(Verdict::Dead)
    ];
    prop_oneof![
        4 => (1u64..4, request).prop_map(|(from, request)| VoterInput::Request { from, request }),
        1 => (1u64..4, verdict).prop_map(|(m, v)| VoterInput::Verdict(m, v)),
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
                voter.step(VoterInput::Stored(durable), &mut Vec::new());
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
