//! Law tests for membership, as an input to the runtime primitives: one
//! property test per law, named after the law, with the law stated in its
//! doc comment.
//!
//! Placement (R5) and fan-out trees (R6) take the view membership produces,
//! and compare views by their digest. So the member list must merge as a
//! join-semilattice (R1): the record kept for a member is the largest by
//! (incarnation, status), whatever the order, batching or duplication of
//! the updates; and the digest must be a fold over the member set (R2).
//! Suspicions are left out: they start timers and count accusers, which no
//! merge law covers.

use noxerve_membership::{Config, Membership, Message, Meta, START_KEY, Status, Update};
use noxerve_placement::WorkerId;
use noxerve_placement::draw::{DrawKey, NodeDraws};
use proptest::prelude::*;

const ME: WorkerId = 1;

fn update() -> impl Strategy<Value = Update> {
    (
        2u64..8,
        0u64..3,
        prop_oneof![Just(Status::Alive), Just(Status::Dead), Just(Status::Left)],
    )
        .prop_map(|(id, incarnation, status)| Update {
            id,
            incarnation,
            status,
            addr: format!("quic://10.0.0.{id}:43100"),
            meta: Meta::new(),
            accuser: None,
        })
}

/// A member in a group it founded, so that it gives its list as any member
/// in the group does.
fn member() -> Membership {
    let mut m = Membership::new(
        ME,
        "quic://10.0.0.1:43100",
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"laws"), ME, 1),
    );
    m.join(Vec::<String>::new());
    m
}

/// A member that has received `batches` of updates, in that order.
fn after(batches: &[Vec<Update>]) -> Membership {
    let mut m = member();
    for gossip in batches {
        m.receive(
            9,
            Message::Gossip {
                heartbeat: 0,
                gossip: gossip.clone(),
            },
        );
    }
    m
}

/// What the member list holds: per member, its incarnation and status.
fn records(m: &Membership) -> Vec<(WorkerId, u64, Status)> {
    (2..8)
        .filter_map(|id| Some((id, m.member(id)?.incarnation, m.status(id)?)))
        .collect()
}

/// What `m` answers a ping that carries `gossip`.
fn acked(m: &mut Membership, gossip: Vec<Update>) -> Vec<Update> {
    let ping = Message::Ping {
        heartbeat: 0,
        seq: 1,
        target: ME,
        digest: m.digest(),
        gossip,
    };
    let out = m.receive(9, ping);
    let ack = out.messages.into_iter().find_map(|o| match o.message {
        Message::Ack { gossip, .. } => Some(gossip),
        _ => None,
    });
    ack.expect("an ack")
}

fn rank(s: Status) -> u8 {
    match s {
        Status::Alive => 0,
        Status::Suspect => 1,
        Status::Dead => 2,
        Status::Left => 3,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// R1: the member list is a join-semilattice: the record kept for each
    /// member is the largest update by (incarnation, status), so any order,
    /// batching and duplication of the same updates gives the same list,
    /// the same view members and the same digest. (The view's epoch is
    /// local: it counts this member's changes, so it may differ.)
    #[test]
    fn member_list_is_independent_of_update_order(
        (updates, shuffled) in prop::collection::vec(update(), 0..16)
            .prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle())),
        split in 0usize..16,
    ) {
        let one = after(std::slice::from_ref(&updates));
        // Shuffled, cut into two batches, and the first batch sent twice.
        let (a, b) = shuffled.split_at(split.min(shuffled.len()));
        let other = after(&[a.to_vec(), b.to_vec(), a.to_vec()]);
        prop_assert_eq!(records(&one), records(&other));
        prop_assert_eq!(one.view().members().to_vec(), other.view().members().to_vec());
        prop_assert_eq!(one.digest(), other.digest());
        // Each record is the largest update about its member.
        for (id, incarnation, status) in records(&one) {
            let best = updates
                .iter()
                .filter(|u| u.id == id)
                .map(|u| (u.incarnation, rank(u.status)))
                .max();
            prop_assert_eq!(Some((incarnation, rank(status))), best);
        }
    }

    /// R2: the view digest is a fold over the member set, by XOR: it depends
    /// on the set only, and digest(A ∪ B) ⊕ digest({me}) = digest(A) ⊕
    /// digest(B) for member sets A and B that share only this member.
    #[test]
    fn view_digest_is_a_homomorphism(updates in prop::collection::vec(update(), 0..16)) {
        // Only alive members are in the view; split them by id.
        let alive: Vec<Update> = updates
            .into_iter()
            .map(|u| Update { status: Status::Alive, ..u })
            .collect();
        let (low, high): (Vec<_>, Vec<_>) = alive.iter().cloned().partition(|u| u.id < 5);
        let both = after(&[alive]);
        let (a, b) = (after(&[low]), after(&[high]));
        prop_assert_eq!(both.digest() ^ member().digest(), a.digest() ^ b.digest());
        // Same set, same digest, whatever the epoch.
        let again = after(&[both.view().members().iter().filter(|&&id| id != ME).map(|&id| Update {
            id,
            incarnation: 0,
            status: Status::Alive,
            addr: format!("quic://10.0.0.{id}:43100"),
            meta: Meta::new(),
            accuser: None,
        }).collect()]);
        prop_assert_eq!(again.view().members().to_vec(), both.view().members().to_vec());
        prop_assert_eq!(again.digest(), both.digest());
    }

    /// R1 again, for the corrections in an ack: an ack says nothing about a
    /// member that is older than what its ping said, so a responder that
    /// knows less never corrects. And as the prober merges a correction as
    /// any update, its list ends up the same whether a correction comes
    /// before or after later news: a member that died at the corrected
    /// incarnation or later stays dead.
    #[test]
    fn a_correction_only_raises_a_record(
        knows in prop::collection::vec(update(), 0..16),
        believes in prop::collection::btree_map(2u64..8, update(), 0..6),
        later in prop::collection::vec(update(), 0..16),
    ) {
        let ping: Vec<Update> = believes
            .into_iter()
            .map(|(id, u)| Update { id, addr: format!("quic://10.0.0.{id}:43100"), ..u })
            .collect();
        let mut responder = after(std::slice::from_ref(&knows));
        let knew = records(&responder);
        // Its rumors are used up, so that only corrections are left.
        while !acked(&mut responder, vec![]).is_empty() {}
        let ack = acked(&mut responder, ping.clone());
        for said in ping.iter().filter(|u| u.status != Status::Alive) {
            let order = |u: &Update| (u.incarnation, rank(u.status));
            for answered in ack.iter().filter(|u| u.id == said.id) {
                prop_assert!(order(answered) >= order(said));
            }
            // A death that the member refuted since is corrected.
            let refuted = knew.iter().any(|&(id, incarnation, status)| {
                id == said.id && status == Status::Alive && incarnation > said.incarnation
            });
            if refuted && said.status == Status::Dead {
                prop_assert!(ack.iter().any(|u| u.id == said.id && u.status == Status::Alive));
            }
        }
        let before = after(&[ping.clone(), ack.clone(), later.clone()]);
        let behind = after(&[ping.clone(), later.clone(), ack]);
        prop_assert_eq!(records(&before), records(&behind));
        for (id, incarnation, status) in records(&after(&[ping, later])) {
            let records = records(&behind);
            let (_, i, s) = records.iter().find(|r| r.0 == id).expect("known");
            prop_assert!((*i, rank(*s)) >= (incarnation, rank(status)));
        }
    }
}

/// The worker whose refutation the laws below follow, and the others.
const X: WorkerId = 2;
const OTHERS: std::ops::Range<WorkerId> = 10..30;

fn record(id: WorkerId, incarnation: u64, status: Status) -> Update {
    Update {
        id,
        incarnation,
        status,
        addr: format!("quic://10.0.0.{id}:43100"),
        meta: Meta::new(),
        accuser: (status == Status::Suspect).then_some(9),
    }
}

/// A member that knows the others alive and `X` alive at incarnation 1,
/// with its rumors used up.
fn knows_x() -> Membership {
    let mut gossip: Vec<Update> = OTHERS.map(|id| record(id, 0, Status::Alive)).collect();
    gossip.push(record(X, 1, Status::Alive));
    let mut m = after(&[gossip]);
    while !acked(&mut m, vec![]).is_empty() {}
    m
}

fn gossip(m: &mut Membership, gossip: Vec<Update>) {
    m.receive(
        9,
        Message::Gossip {
            heartbeat: 0,
            gossip,
        },
    );
}

/// Runs `rounds` rounds of `m`, every probe answered, so that it suspects
/// nobody of its own.
fn run_answered(m: &mut Membership, rounds: u64) {
    for _ in 0..rounds {
        for o in m.tick().messages {
            if let (Some(to), Message::Ping { seq, .. }) = (o.to, o.message) {
                let digest = m.digest();
                m.receive(
                    to,
                    Message::Ack {
                        heartbeat: 0,
                        seq,
                        digest,
                        gossip: vec![],
                    },
                );
            }
        }
    }
}

/// The others' deaths, more than an ack holds: failure news that a
/// refutation has to pass.
fn deaths() -> Vec<Update> {
    OTHERS.map(|id| record(id, 0, Status::Dead)).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A raise of `X`'s incarnation, with the same address and metadata,
    /// goes ahead of failure news where `X` was heard suspected or declared
    /// dead within one suspicion period, up to its last round, and is plain
    /// news otherwise. So a worker that raises its incarnation at will, with
    /// nobody accusing it, gains no room in others' messages.
    #[test]
    fn a_raise_goes_ahead_of_failure_news_only_after_an_accusation(
        heard in prop::option::of(prop_oneof![Just(Status::Suspect), Just(Status::Dead)]),
        // 0 to 2 rounds, one period, one more, or three periods.
        wait in 0usize..6,
    ) {
        let mut m = knows_x();
        if let Some(status) = heard {
            // Stale: it holds X at incarnation 1 already.
            gossip(&mut m, vec![record(X, 0, status)]);
            while !acked(&mut m, vec![]).is_empty() {}
        }
        let period = Config::default().suspicion_rounds(m.view().members().len());
        let rounds = [0, 1, 2, period, period + 1, 3 * period][wait];
        run_answered(&mut m, rounds);
        // The raise first: the deaths shrink the view, and the period with
        // it.
        gossip(&mut m, vec![record(X, 2, Status::Alive)]);
        gossip(&mut m, deaths());
        let ack = acked(&mut m, vec![]);
        let first = heard.is_some() && rounds <= period;
        prop_assert_eq!(ack.iter().any(|u| u.id == X && u.incarnation == 2), first);
    }

    /// A worker refutes with the metadata it holds now, and a change of it
    /// may not have reached those that accuse it yet: a raise over a
    /// suspicion or a death held, or a raise of the same start where an
    /// accusation was heard lately, goes ahead of failure news whatever its
    /// other metadata.
    #[test]
    fn a_refutation_with_new_metadata_goes_first(
        held in prop_oneof![Just(Status::Alive), Just(Status::Suspect), Just(Status::Dead)],
    ) {
        let mut m = knows_x();
        // X suspected or declared dead at incarnation 1, or held alive at 1
        // with a stale suspicion heard.
        let accusation = match held {
            Status::Alive => record(X, 0, Status::Suspect),
            _ => record(X, 1, held),
        };
        gossip(&mut m, vec![accusation]);
        while !acked(&mut m, vec![]).is_empty() {}
        gossip(&mut m, deaths());
        let mut raise = record(X, 2, Status::Alive);
        raise.meta.insert("health".into(), "degraded".into());
        gossip(&mut m, vec![raise]);
        let ack = acked(&mut m, vec![]);
        prop_assert_eq!(ack.first().map(|u| (u.id, u.incarnation)), Some((X, 2)));
    }

    /// A raise of another start of `X`, with another address or another
    /// `start` entry, gains no room from an accusation of the start before
    /// that this member heard but does not hold: it is news.
    #[test]
    fn a_new_start_gains_no_room_from_an_accusation_heard(addr in any::<bool>()) {
        let mut m = knows_x();
        gossip(&mut m, vec![record(X, 0, Status::Suspect)]);
        while !acked(&mut m, vec![]).is_empty() {}
        gossip(&mut m, deaths());
        let mut raise = record(X, 2, Status::Alive);
        if addr {
            raise.addr = "quic://10.0.1.2:43100".into();
        } else {
            raise.meta.insert(START_KEY.into(), "2".into());
        }
        gossip(&mut m, vec![raise]);
        let ack = acked(&mut m, vec![]);
        prop_assert!(!ack.iter().any(|u| u.id == X && u.incarnation == 2));
    }

    /// A death held is refuted only by the start that was declared dead:
    /// after a real crash, a new start, with another address or another
    /// `start` entry, is a rejoin and goes with the rest, behind the
    /// failure news of those still down. The same start goes first.
    #[test]
    fn a_death_is_refuted_only_by_its_own_start(
        start in prop_oneof![Just(None), Just(Some(true)), Just(Some(false))],
    ) {
        let mut m = knows_x();
        gossip(&mut m, vec![record(X, 1, Status::Dead)]);
        while !acked(&mut m, vec![]).is_empty() {}
        gossip(&mut m, deaths());
        let mut raise = record(X, 2, Status::Alive);
        match start {
            Some(true) => raise.addr = "quic://10.0.1.2:43100".into(),
            Some(false) => {
                raise.meta.insert(START_KEY.into(), "2".into());
            }
            None => {}
        }
        gossip(&mut m, vec![raise]);
        let ack = acked(&mut m, vec![]);
        let first = ack.first().map(|u| (u.id, u.incarnation)) == Some((X, 2));
        prop_assert_eq!(first, start.is_none());
        prop_assert_eq!(ack.iter().any(|u| u.id == X), start.is_none());
    }

    /// A worker that holds `X` alive at a higher incarnation than a
    /// suspicion or a death of `X` it hears, of the same start whatever its
    /// other metadata, sends its record of `X` ahead of failure news, even if it
    /// sent it as often as any rumor before: the accusation still spreads,
    /// so the refutation must catch up. Once per incarnation: a later stale
    /// copy finds the record sent as often as any rumor and adds nothing,
    /// so stale copies cannot keep a refutation ahead of failure news.
    #[test]
    fn a_stale_accusation_sends_its_refutation_first_once(
        status in prop_oneof![Just(Status::Suspect), Just(Status::Dead)],
        again in prop_oneof![Just(Status::Suspect), Just(Status::Dead)],
        older_meta in any::<bool>(),
    ) {
        let mut m = knows_x();
        gossip(&mut m, deaths());
        let mut stale = record(X, 0, status);
        if older_meta {
            stale.meta.insert("health".into(), "degraded".into());
        }
        gossip(&mut m, vec![stale]);
        let ack = acked(&mut m, vec![]);
        prop_assert_eq!(
            ack.first().map(|u| (u.id, u.incarnation, u.status)),
            Some((X, 1, Status::Alive))
        );
        while !acked(&mut m, vec![]).is_empty() {}
        gossip(&mut m, deaths());
        gossip(&mut m, vec![record(X, 0, again)]);
        let ack = acked(&mut m, vec![]);
        prop_assert!(!ack.iter().any(|u| u.id == X));
    }

    /// A stale accusation of another start of `X`, with another address or
    /// another `start` entry, is not answered ahead of failure news: a
    /// restarted worker does not gain room from the deaths of its earlier
    /// life.
    #[test]
    fn a_stale_accusation_of_another_start_is_not_answered(
        status in prop_oneof![Just(Status::Suspect), Just(Status::Dead)],
        addr in any::<bool>(),
    ) {
        let mut m = knows_x();
        gossip(&mut m, deaths());
        let mut old = record(X, 0, status);
        if addr {
            old.addr = "quic://10.0.1.2:43100".into();
        } else {
            old.meta.insert(START_KEY.into(), "1".into());
        }
        gossip(&mut m, vec![old]);
        let ack = acked(&mut m, vec![]);
        prop_assert!(!ack.iter().any(|u| u.id == X));
    }
}

/// A member that suspects `X` keeps putting the suspicion to the members it
/// probes, also once it passed the rumor on as often as any, until it is
/// refuted. A member that holds `X`'s newer record answers with that record
/// first, and never takes the suspicion in; the answer ends the suspicion.
/// So a refutation reaches those that accused, not only those it meets by
/// chance.
#[test]
fn an_accuser_asks_until_it_is_refuted() {
    let mut m = knows_x();
    gossip(&mut m, vec![record(X, 1, Status::Suspect)]);
    // The rumor is spent.
    while !acked(&mut m, vec![]).is_empty() {}
    assert!(m.suspects().any(|id| id == X));
    let mut put = None;
    for _ in 0..5 {
        for o in m.tick().messages {
            if let Message::Ping { target, .. } = &o.message
                && *target != X
                && put.is_none()
            {
                put = Some((*target, o.message.clone()));
            }
        }
        if put.is_some() {
            break;
        }
    }
    let (target, ping) = put.expect("a probe of a member other than X");
    let Message::Ping { gossip: asked, .. } = &ping else {
        unreachable!()
    };
    assert!(
        asked
            .iter()
            .any(|u| (u.id, u.incarnation, u.status) == (X, 1, Status::Suspect)),
        "the probe puts the suspicion: {asked:?}"
    );

    // The target holds X alive at incarnation 2.
    let mut n = Membership::new(
        target,
        &format!("quic://10.0.0.{target}:43100"),
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"laws"), target, 1),
    );
    let mut known: Vec<Update> = OTHERS.map(|id| record(id, 0, Status::Alive)).collect();
    known.push(record(ME, 0, Status::Alive));
    known.push(record(X, 2, Status::Alive));
    n.receive(
        9,
        Message::Gossip {
            heartbeat: 0,
            gossip: known,
        },
    );
    let out = n.receive(ME, ping);
    let ack = out
        .messages
        .into_iter()
        .find(|o| matches!(o.message, Message::Ack { .. }));
    let ack = ack.expect("an ack").message;
    let Message::Ack { gossip: answer, .. } = &ack else {
        unreachable!()
    };
    assert_eq!(
        answer.first().map(|u| (u.id, u.incarnation, u.status)),
        Some((X, 2, Status::Alive))
    );
    assert_eq!(n.status(X), Some(Status::Alive));
    assert!(
        !n.suspects().any(|id| id == X),
        "the target takes the suspicion in"
    );

    // The answer refutes the suspicion at the member that asked.
    m.receive(target, ack);
    assert_eq!(m.status(X), Some(Status::Alive));
    assert!(!m.suspects().any(|id| id == X));
}

/// What a member that holds every record of `records`, its rumors used up,
/// answers when `id` is probed.
fn answerer(id: WorkerId, records: &[Update]) -> Membership {
    let mut n = Membership::new(
        id,
        &format!("quic://10.0.0.{id}:43100"),
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"laws"), id, 1),
    );
    gossip(&mut n, records.to_vec());
    loop {
        let ping = Message::Ping {
            heartbeat: 0,
            seq: 1,
            target: id,
            digest: n.digest(),
            gossip: vec![],
        };
        let out = n.receive(9, ping);
        let spent = out.messages.iter().all(|o| match &o.message {
            Message::Ack { gossip, .. } => gossip.is_empty(),
            _ => true,
        });
        if spent {
            return n;
        }
    }
}

/// A member that holds `k` suspicions, each passed on as often as any
/// rumor, learns every refutation within `ceil(k / 2)` rounds once the
/// members it probes hold them: each probe puts the two suspicions put
/// longest ago to the member probed, which answers with the suspect's newer
/// record. Without that, a suspicion runs until this member probes the
/// suspect itself, which may take a whole pass over the view, or until its
/// verdict.
#[test]
fn an_accuser_learns_every_refutation_within_its_next_probes() {
    let suspects: Vec<WorkerId> = (2..7).collect();
    let mut known: Vec<Update> = OTHERS.map(|id| record(id, 0, Status::Alive)).collect();
    known.extend(suspects.iter().map(|&id| record(id, 1, Status::Alive)));
    let mut m = after(&[known]);
    while !acked(&mut m, vec![]).is_empty() {}
    let accused = suspects.iter().map(|&id| record(id, 1, Status::Suspect));
    gossip(&mut m, accused.collect());
    // The rumors are spent, on members that knew no better.
    while !acked(&mut m, vec![]).is_empty() {}
    assert_eq!(m.suspects().count(), suspects.len());

    // Every other member holds the refutations, and spreads them no more;
    // a suspect holds its own record above them.
    let mut refuted: Vec<Update> = OTHERS.map(|id| record(id, 0, Status::Alive)).collect();
    refuted.push(record(ME, 0, Status::Alive));
    refuted.extend(suspects.iter().map(|&id| record(id, 2, Status::Alive)));
    let mut others: std::collections::BTreeMap<WorkerId, Membership> = (OTHERS.chain(2..7))
        .map(|id| (id, answerer(id, &refuted)))
        .collect();

    let rounds = suspects.len().div_ceil(2);
    for _ in 0..rounds {
        for o in m.tick().messages {
            let Some(n) = o.to.and_then(|to| others.get_mut(&to).map(|n| (to, n))) else {
                continue;
            };
            if !matches!(o.message, Message::Ping { .. }) {
                continue;
            }
            for answer in n.1.receive(ME, o.message).messages {
                if matches!(answer.message, Message::Ack { .. }) {
                    m.receive(n.0, answer.message);
                }
            }
        }
    }
    for &id in &suspects {
        let held = m.member(id).map(|r| r.incarnation);
        assert!(
            held >= Some(2) && m.status(id) == Some(Status::Alive),
            "{id} is refuted within {rounds} rounds: {held:?}, {:?}",
            m.status(id)
        );
    }
    assert_eq!(m.suspects().count(), 0);
}
