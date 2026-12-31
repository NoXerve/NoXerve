//! The tests of queueing frames on a link, and of frames that are too
//! large.

use super::*;

/// A link that takes frames or refuses them as it closes, and is gone.
struct Fake {
    takes: bool,
    took: Arc<AtomicUsize>,
}

impl Way for Fake {
    fn post(&self, _: &Frame) -> Result<(), Failure> {
        if !self.takes {
            return Err(Failure::new(FailureKind::Unavailable, "the link closed"));
        }
        self.took.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn gone(&self) {}
}

/// Two links that broke at once both refuse a frame as they close: it
/// goes over a third. When no link opens, the request ends with that
/// failure.
#[tokio::test]
async fn a_frame_follows_the_links_that_close_until_one_takes_it() {
    let frame = Frame::Release(crate::wire::Release {
        export: 1,
        count: 1,
    });
    let closing = || Failure::new(FailureKind::Unavailable, "the link closed");
    let took = Arc::new(AtomicUsize::new(0));
    let fake = |takes| Fake {
        takes,
        took: took.clone(),
    };
    let mut links = VecDeque::from([fake(false), fake(true)]);
    let next = || std::future::ready(links.pop_front().ok_or_else(closing));
    let sent = follow(&frame, closing(), fake(false), next).await;
    assert_eq!(sent.map(|_| ()).map_err(|f| f.message), Ok(()));
    assert_eq!(took.load(Ordering::Relaxed), 1);

    let none = || Failure::new(FailureKind::Timeout, "no link opened");
    let mut links = VecDeque::from([fake(false)]);
    let next = || std::future::ready(links.pop_front().ok_or_else(none));
    let sent = follow(&frame, closing(), fake(false), next).await;
    assert_eq!(
        sent.map(|_| ()).map_err(|f| f.message),
        Err("no link opened".to_string())
    );
    assert_eq!(took.load(Ordering::Relaxed), 1);
}
use crate::wire::{
    MapEntry, Recovered, RegisterAnswer, RegisterId, RegisterRecord, RegisterReply,
    RegisterRequest, RegisterSeal, RegisterTag,
};

const TAG: RegisterTag = RegisterTag {
    epoch: u64::MAX,
    sequence: u64::MAX,
    writer: u64::MAX,
    incarnation: u64::MAX,
    op: u64::MAX,
};

/// The largest frames about the largest entry that is taken, with the
/// longest lineage, for a key with `replicas` replicas that all lost
/// their state once, as its set grows to that number.
fn largest(replicas: usize) -> Vec<Frame> {
    let name = "a-name-of-some-length".to_string();
    let key = vec![0xff; 1_000];
    let value = |most| {
        assert!(entry_fits(&name, most - name.len(), most).is_ok());
        assert!(entry_fits(&name, most - name.len() + 1, most).is_err());
        Some(vec![0xff; most - name.len() - key.len()])
    };
    let of_map = value(MAP_MOST);
    let value = value(REGISTER_MOST);
    let lineage = vec![TAG; noxerve_replication::register::LINEAGE];
    let id = RegisterId {
        incarnation: u64::MAX,
        op: u64::MAX,
        attempt: u32::MAX,
    };
    let (set, smaller) = (vec![u64::MAX; replicas], vec![u64::MAX; replicas - 1]);
    let request = |set: &[WorkerId], request| StateMessage::RegisterRequest {
        key: key.clone(),
        set: set.to_vec(),
        request,
    };
    let reply = |answer| StateMessage::RegisterReply {
        key: key.clone(),
        reply: RegisterReply {
            id,
            incarnation: u64::MAX,
            recovered: vec![
                Recovered {
                    worker: u64::MAX,
                    incarnation: u64::MAX,
                };
                replicas
            ],
            from: smaller.clone(),
            answer,
        },
    };
    let entry = MapEntry {
        key: key.clone(),
        counter: u64::MAX,
        writer: u64::MAX,
        incarnation: u64::MAX,
        value: of_map,
    };
    let messages = [
        request(
            &set,
            RegisterRequest::Store {
                id,
                epoch: u64::MAX,
                tag: TAG,
                value: value.clone(),
                lineage: lineage.clone(),
            },
        ),
        request(
            &smaller,
            RegisterRequest::Seal {
                id,
                epoch: u64::MAX,
                ballot: TAG,
                to: set.clone(),
                tag: TAG,
                value: value.clone(),
                lineage: lineage.clone(),
            },
        ),
        request(
            &set,
            RegisterRequest::Install {
                id,
                epoch: u64::MAX,
                tag: TAG,
                value: value.clone(),
                lineage: lineage.clone(),
                adopted: true,
                from: smaller.clone(),
            },
        ),
        reply(RegisterAnswer::Sealed {
            ballot: TAG,
            promised: TAG,
            to: set.clone(),
            tag: TAG,
            value: value.clone(),
            lineage: lineage.clone(),
            adopted: true,
        }),
        reply(RegisterAnswer::Record {
            unresolved: true,
            record: Box::new(RegisterRecord {
                epoch: u64::MAX,
                promised: TAG,
                set: smaller.clone(),
                from: smaller.clone(),
                awaiting: true,
                moving: set.clone(),
                sealed: Some(RegisterSeal {
                    ballot: TAG,
                    to: set.clone(),
                    tag: TAG,
                    value: value.clone(),
                    lineage: lineage.clone(),
                    adopted: true,
                }),
                ..RegisterRecord::default()
            }),
        }),
        reply(RegisterAnswer::Query {
            tag: TAG,
            value: value.clone(),
            lineage: lineage.clone(),
            adopted: true,
            promised: TAG,
            finished: TAG,
        }),
        reply(RegisterAnswer::Promise {
            tag: TAG,
            value,
            lineage,
            adopted: true,
        }),
        StateMessage::MapRepair {
            delta: vec![entry.clone()],
            digest: vec![0xff; 16 * noxerve_replication::map::BUCKETS],
        },
        StateMessage::WatchBatch {
            id: u64::MAX,
            entries: vec![entry],
            synced: true,
        },
    ];
    let frame = |message| {
        Frame::State(StateFrame {
            name: name.clone(),
            message,
        })
    };
    messages.into_iter().map(frame).collect()
}

/// An entry that is taken can go to every replica, and come back from
/// it, however many a service declares, now or later.
#[test]
fn a_frame_carries_every_entry_that_is_taken() {
    for replicas in 1..=noxerve_pkg::MAX_REPLICAS as usize {
        for frame in largest(replicas) {
            let bytes = wire::encode(&frame).unwrap().len();
            assert!(
                bytes <= MAX_FRAME,
                "{replicas} replicas: {}, {bytes} bytes",
                about(&frame).what
            );
        }
    }
}

/// A certificate carries every move since the first voter set, and each
/// seal at most one open tenure for each voter of its set. A hold whose
/// set grew through every odd size up to 15 still fits one frame.
#[test]
fn a_frame_carries_the_moves_of_a_hold() {
    use noxerve_replication::hold::{Ballot, Holder, MoveCertificate, SealedState, Tenure};
    let ids = |n: u64| (0..n).map(|i| u64::MAX - i).collect::<Vec<WorkerId>>();
    let tenure = Tenure {
        token: noxerve_replication::Stamp {
            epoch: u64::MAX,
            sequence: u64::MAX,
        },
        holder: Holder {
            worker: u64::MAX,
            incarnation: u64::MAX,
        },
    };
    let grown = |from: u64| MoveCertificate {
        ballot: Ballot {
            round: u64::MAX,
            mover: u64::MAX,
        },
        from: ids(from),
        to: ids(from + 2),
        seals: (0..from / 2 + 1)
            .map(|_| noxerve_replication::hold::MoveSeal {
                key: [0xff; 32],
                trust: u64::MAX,
                state: SealedState {
                    highest: tenure.token,
                    holder: Some(tenure.holder),
                    released: true,
                    open: vec![tenure; from as usize],
                },
                signature: [0xff; 64],
            })
            .collect(),
    };
    let moves: Vec<MoveCertificate> = (1..15).step_by(2).map(grown).collect();
    let frame = Frame::Hold(HoldFrame {
        name: "a".repeat(64),
        key: None,
        message: HoldMessage::Moved(crate::hold::chain_to_wire(&moves)),
    });
    let bytes = wire::encode(&frame).unwrap().len();
    assert!(bytes <= MAX_FRAME / 8, "{bytes} bytes");
}
