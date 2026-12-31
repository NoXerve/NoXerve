//! Maps, registers and epoch counters in the form of the wire, and back.

use super::*;

pub(super) fn entry_to_wire(key: &[u8], e: &Entry) -> MapEntry {
    MapEntry {
        key: key.to_vec(),
        counter: e.tag.counter,
        writer: e.tag.writer,
        incarnation: e.tag.incarnation,
        value: e.value.clone(),
    }
}

/// About how many bytes an entry takes in a frame.
pub(crate) fn wire_size(e: &MapEntry) -> usize {
    e.key.len() + e.value.as_ref().map_or(0, Vec::len) + 64
}

pub(crate) fn to_entries(delta: &Delta) -> Vec<MapEntry> {
    delta.entries().map(|(k, e)| entry_to_wire(k, e)).collect()
}

pub(crate) fn from_entries(entries: &[MapEntry]) -> Delta {
    let mut delta = Delta::default();
    for e in entries {
        delta.insert(
            e.key.clone(),
            Entry {
                tag: Tag {
                    counter: e.counter,
                    writer: e.writer,
                    incarnation: e.incarnation,
                },
                value: e.value.clone(),
            },
        );
    }
    delta
}

pub(crate) fn digest_to_bytes(d: &Digest) -> Vec<u8> {
    d.buckets().iter().flat_map(|b| b.to_be_bytes()).collect()
}

pub(super) fn digest_from_bytes(bytes: &[u8]) -> Digest {
    if bytes.len() != BUCKETS * 16 {
        return Digest::from_buckets(Vec::new());
    }
    Digest::from_buckets(
        bytes
            .as_chunks::<16>()
            .0
            .iter()
            .map(|c| u128::from_be_bytes(*c))
            .collect(),
    )
}

pub(super) fn id_to_wire(id: RequestId) -> RegisterId {
    RegisterId {
        incarnation: id.incarnation,
        op: id.op,
        attempt: id.attempt,
    }
}

pub(super) fn id_from_wire(id: RegisterId) -> RequestId {
    RequestId {
        incarnation: id.incarnation,
        op: id.op,
        attempt: id.attempt,
    }
}

/// Whether a set is as every frame carries one: each worker once, in order.
pub(super) fn ascending(set: &[WorkerId]) -> bool {
    set.is_sorted_by(|a, b| a < b)
}

pub(super) fn tag_to_wire(t: register::Tag) -> RegisterTag {
    RegisterTag {
        epoch: t.stamp.epoch,
        sequence: t.stamp.sequence,
        writer: t.writer,
        incarnation: t.incarnation,
        op: t.op,
    }
}

pub(super) fn tag_from_wire(t: RegisterTag) -> register::Tag {
    register::Tag {
        stamp: Stamp {
            epoch: t.epoch,
            sequence: t.sequence,
        },
        writer: t.writer,
        incarnation: t.incarnation,
        op: t.op,
    }
}

pub(super) fn request_to_wire(r: Request<Vec<u8>>) -> RegisterRequest {
    let lineage = |l: Vec<register::Tag>| l.into_iter().map(tag_to_wire).collect();
    match r {
        Request::Query { id, epoch } => RegisterRequest::Query {
            id: id_to_wire(id),
            epoch,
        },
        Request::Recover { id } => RegisterRequest::Recover { id: id_to_wire(id) },
        Request::Prepare { id, epoch, ballot } => RegisterRequest::Prepare {
            id: id_to_wire(id),
            epoch,
            ballot: tag_to_wire(ballot),
        },
        Request::Store {
            id,
            epoch,
            tag,
            value,
            lineage: l,
        } => RegisterRequest::Store {
            id: id_to_wire(id),
            epoch,
            tag: tag_to_wire(tag),
            value,
            lineage: lineage(l),
        },
        Request::Freeze {
            id,
            epoch,
            ballot,
            to,
        } => RegisterRequest::Freeze {
            id: id_to_wire(id),
            epoch,
            ballot: tag_to_wire(ballot),
            to,
        },
        Request::Seal {
            id,
            epoch,
            ballot,
            to,
            tag,
            value,
            lineage: l,
        } => RegisterRequest::Seal {
            id: id_to_wire(id),
            epoch,
            ballot: tag_to_wire(ballot),
            to,
            tag: tag_to_wire(tag),
            value,
            lineage: lineage(l),
        },
        Request::Install {
            id,
            epoch,
            tag,
            value,
            lineage: l,
            adopted,
            from,
        } => RegisterRequest::Install {
            id: id_to_wire(id),
            epoch,
            tag: tag_to_wire(tag),
            value,
            lineage: lineage(l),
            adopted,
            from,
        },
        Request::Finished { id, ballot } => RegisterRequest::Finished {
            id: id_to_wire(id),
            ballot: tag_to_wire(ballot),
        },
    }
}

pub(super) fn request_from_wire(r: RegisterRequest) -> Request<Vec<u8>> {
    let lineage = |l: Vec<RegisterTag>| l.into_iter().map(tag_from_wire).collect();
    match r {
        RegisterRequest::Query { id, epoch } => Request::Query {
            id: id_from_wire(id),
            epoch,
        },
        RegisterRequest::Recover { id } => Request::Recover {
            id: id_from_wire(id),
        },
        RegisterRequest::Prepare { id, epoch, ballot } => Request::Prepare {
            id: id_from_wire(id),
            epoch,
            ballot: tag_from_wire(ballot),
        },
        RegisterRequest::Store {
            id,
            epoch,
            tag,
            value,
            lineage: l,
        } => Request::Store {
            id: id_from_wire(id),
            epoch,
            tag: tag_from_wire(tag),
            value,
            lineage: lineage(l),
        },
        RegisterRequest::Freeze {
            id,
            epoch,
            ballot,
            to,
        } => Request::Freeze {
            id: id_from_wire(id),
            epoch,
            ballot: tag_from_wire(ballot),
            to,
        },
        RegisterRequest::Seal {
            id,
            epoch,
            ballot,
            to,
            tag,
            value,
            lineage: l,
        } => Request::Seal {
            id: id_from_wire(id),
            epoch,
            ballot: tag_from_wire(ballot),
            to,
            tag: tag_from_wire(tag),
            value,
            lineage: lineage(l),
        },
        RegisterRequest::Install {
            id,
            epoch,
            tag,
            value,
            lineage: l,
            adopted,
            from,
        } => Request::Install {
            id: id_from_wire(id),
            epoch,
            tag: tag_from_wire(tag),
            value,
            lineage: lineage(l),
            adopted,
            from,
        },
        RegisterRequest::Finished { id, ballot } => Request::Finished {
            id: id_from_wire(id),
            ballot: tag_from_wire(ballot),
        },
    }
}

pub(super) fn recovered_to_wire(recovered: &[(WorkerId, Incarnation)]) -> Vec<Recovered> {
    recovered
        .iter()
        .map(|&(worker, incarnation)| Recovered {
            worker,
            incarnation,
        })
        .collect()
}

pub(super) fn reply_to_wire(r: Reply<Vec<u8>>) -> RegisterReply {
    let lineage = |l: Vec<register::Tag>| l.into_iter().map(tag_to_wire).collect();
    RegisterReply {
        id: id_to_wire(r.id),
        incarnation: r.incarnation,
        recovered: recovered_to_wire(&r.recovered),
        from: r.from,
        answer: match r.answer {
            Answer::Query {
                tag,
                value,
                lineage: l,
                adopted,
                promised,
                finished,
            } => RegisterAnswer::Query {
                tag: tag_to_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
                promised: tag_to_wire(promised),
                finished: tag_to_wire(finished),
            },
            Answer::Record { resolved, state } => RegisterAnswer::Record {
                unresolved: !resolved,
                record: Box::new((*state).into()),
            },
            Answer::Promise {
                tag,
                value,
                lineage: l,
                adopted,
            } => RegisterAnswer::Promise {
                tag: tag_to_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            Answer::Rejected { above } => RegisterAnswer::Rejected {
                above: tag_to_wire(above),
            },
            Answer::Stored => RegisterAnswer::Stored {},
            Answer::Fenced { epoch } => RegisterAnswer::Fenced { epoch },
            Answer::Pinned { set } => RegisterAnswer::Pinned { set },
            Answer::Recovering => RegisterAnswer::Recovering {},
            Answer::Moving { to } => RegisterAnswer::Moving { to },
            Answer::Sealed {
                ballot,
                promised,
                to,
                tag,
                value,
                lineage: l,
                adopted,
            } => RegisterAnswer::Sealed {
                ballot: tag_to_wire(ballot),
                promised: tag_to_wire(promised),
                to,
                tag: tag_to_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            Answer::Awaiting => RegisterAnswer::Awaiting {},
        },
    }
}

pub(super) fn reply_from_wire(r: RegisterReply) -> Reply<Vec<u8>> {
    let lineage = |l: Vec<RegisterTag>| l.into_iter().map(tag_from_wire).collect();
    Reply {
        id: id_from_wire(r.id),
        incarnation: r.incarnation,
        recovered: r
            .recovered
            .iter()
            .map(|r| (r.worker, r.incarnation))
            .collect(),
        from: r.from,
        answer: match r.answer {
            RegisterAnswer::Query {
                tag,
                value,
                lineage: l,
                adopted,
                promised,
                finished,
            } => Answer::Query {
                tag: tag_from_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
                promised: tag_from_wire(promised),
                finished: tag_from_wire(finished),
            },
            RegisterAnswer::Record { unresolved, record } => Answer::Record {
                resolved: !unresolved,
                state: Box::new((*record).into()),
            },
            RegisterAnswer::Promise {
                tag,
                value,
                lineage: l,
                adopted,
            } => Answer::Promise {
                tag: tag_from_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            RegisterAnswer::Rejected { above } => Answer::Rejected {
                above: tag_from_wire(above),
            },
            RegisterAnswer::Stored {} => Answer::Stored,
            RegisterAnswer::Fenced { epoch } => Answer::Fenced { epoch },
            RegisterAnswer::Pinned { set } => Answer::Pinned { set },
            RegisterAnswer::Recovering {} => Answer::Recovering,
            RegisterAnswer::Moving { to } => Answer::Moving { to },
            RegisterAnswer::Sealed {
                ballot,
                promised,
                to,
                tag,
                value,
                lineage: l,
                adopted,
            } => Answer::Sealed {
                ballot: tag_from_wire(ballot),
                promised: tag_from_wire(promised),
                to,
                tag: tag_from_wire(tag),
                value,
                lineage: lineage(l),
                adopted,
            },
            RegisterAnswer::Awaiting {} => Answer::Awaiting,
        },
    }
}

/// A key's replicas as stored.
pub(super) fn durable_of(r: &KeyReplicas) -> DurableRegister {
    let (d, counter) = (r.register.durable(), r.counter.durable());
    DurableRegister {
        epoch: d.epoch,
        promised: tag_to_wire(d.promised),
        tag: tag_to_wire(d.tag),
        value: d.value.clone(),
        lineage: d.lineage.iter().copied().map(tag_to_wire).collect(),
        adopted: d.adopted,
        set: d.set.clone(),
        recovered: recovered_to_wire(&d.recovered),
        recovering: r.register.is_recovering(),
        rivals: r.register.rivals().to_vec(),
        moving: d.moving.clone(),
        sealed: d.sealed.clone().map(register::Seal::into),
        awaiting: d.awaiting,
        from: d.from.clone(),
        counter: DurableCounter {
            epoch: epoch_to_wire(counter.epoch),
            accepted: epoch_to_wire(counter.accepted),
            adopted: counter.adopted,
            promised: epoch_to_wire(counter.promised),
            recovered: recovered_to_wire(&counter.recovered),
            recovering: r.counter.is_recovering(),
        },
    }
}

/// Raises a key's register epoch to the number of the largest ballot its
/// counter replica accepted: an operation fenced below the counter is
/// refused.
pub(super) fn raise(replicas: &mut KeyReplicas) {
    let number = replicas.counter.accepted().number;
    replicas.register.raise_epoch(number);
}

pub(super) fn epoch_to_wire(e: Epoch) -> EpochValue {
    EpochValue {
        number: e.number,
        maker: e.maker,
        incarnation: e.incarnation,
        op: e.op,
    }
}

pub(super) fn epoch_from_wire(e: EpochValue) -> Epoch {
    Epoch {
        number: e.number,
        maker: e.maker,
        incarnation: e.incarnation,
        op: e.op,
    }
}

pub(crate) fn epoch_request_to_wire(r: epoch::EpochRequest) -> wire::EpochRequest {
    use epoch::EpochRequest as R;
    match r {
        R::Query { id } => wire::EpochRequest::Query { id: id_to_wire(id) },
        R::Recover { id } => wire::EpochRequest::Recover { id: id_to_wire(id) },
        R::Prepare {
            id,
            ballot,
            since,
            bids,
        } => wire::EpochRequest::Prepare {
            id: id_to_wire(id),
            ballot: epoch_to_wire(ballot),
            since,
            bids,
        },
        R::Store { id, epoch, ballot } => wire::EpochRequest::Store {
            id: id_to_wire(id),
            epoch: epoch_to_wire(epoch),
            ballot: epoch_to_wire(ballot),
        },
    }
}

pub(crate) fn epoch_request_from_wire(r: wire::EpochRequest) -> epoch::EpochRequest {
    use epoch::EpochRequest as R;
    match r {
        wire::EpochRequest::Query { id } => R::Query {
            id: id_from_wire(id),
        },
        wire::EpochRequest::Recover { id } => R::Recover {
            id: id_from_wire(id),
        },
        wire::EpochRequest::Prepare {
            id,
            ballot,
            since,
            bids,
        } => R::Prepare {
            id: id_from_wire(id),
            ballot: epoch_from_wire(ballot),
            since,
            bids,
        },
        wire::EpochRequest::Store { id, epoch, ballot } => R::Store {
            id: id_from_wire(id),
            epoch: epoch_from_wire(epoch),
            ballot: epoch_from_wire(ballot),
        },
    }
}

/// A claim in the form of the wire: its ballot is the promise it comes
/// with.
fn claim_to_wire(c: epoch::Claim) -> wire::EpochClaim {
    wire::EpochClaim {
        since: c.since,
        bids: c.bids,
    }
}

fn claim_from_wire(c: wire::EpochClaim, ballot: EpochValue) -> epoch::Claim {
    epoch::Claim {
        ballot: epoch_from_wire(ballot),
        since: c.since,
        bids: c.bids,
    }
}

pub(crate) fn epoch_reply_to_wire(r: epoch::EpochReply) -> wire::EpochReply {
    use epoch::EpochAnswer as A;
    wire::EpochReply {
        id: id_to_wire(r.id),
        incarnation: r.incarnation,
        recovered: r
            .recovered
            .iter()
            .map(|&(worker, incarnation)| Recovered {
                worker,
                incarnation,
            })
            .collect(),
        answer: match r.answer {
            A::Query {
                epoch,
                accepted,
                adopted,
                promised,
                claim,
            } => EpochAnswer::Query {
                epoch: epoch_to_wire(epoch),
                accepted: epoch_to_wire(accepted),
                adopted,
                promised: epoch_to_wire(promised),
                claim: claim.map(claim_to_wire),
            },
            A::Promise {
                epoch,
                accepted,
                adopted,
            } => EpochAnswer::Promise {
                epoch: epoch_to_wire(epoch),
                accepted: epoch_to_wire(accepted),
                adopted,
            },
            A::Rejected { above, claim } => EpochAnswer::Rejected {
                above: epoch_to_wire(above),
                claim: claim.map(claim_to_wire),
            },
            A::Stored => EpochAnswer::Stored {},
            A::Recovering => EpochAnswer::Recovering {},
        },
    }
}

pub(crate) fn epoch_reply_from_wire(r: wire::EpochReply) -> epoch::EpochReply {
    use epoch::EpochAnswer as A;
    epoch::EpochReply {
        id: id_from_wire(r.id),
        incarnation: r.incarnation,
        recovered: r
            .recovered
            .iter()
            .map(|r| (r.worker, r.incarnation))
            .collect(),
        answer: match r.answer {
            EpochAnswer::Query {
                epoch,
                accepted,
                adopted,
                promised,
                claim,
            } => A::Query {
                epoch: epoch_from_wire(epoch),
                accepted: epoch_from_wire(accepted),
                adopted,
                promised: epoch_from_wire(promised),
                claim: claim.map(|c| claim_from_wire(c, promised)),
            },
            EpochAnswer::Promise {
                epoch,
                accepted,
                adopted,
            } => A::Promise {
                epoch: epoch_from_wire(epoch),
                accepted: epoch_from_wire(accepted),
                adopted,
            },
            EpochAnswer::Rejected { above, claim } => A::Rejected {
                above: epoch_from_wire(above),
                claim: claim.map(|c| claim_from_wire(c, above)),
            },
            EpochAnswer::Stored {} => A::Stored,
            EpochAnswer::Recovering {} => A::Recovering,
        },
    }
}
