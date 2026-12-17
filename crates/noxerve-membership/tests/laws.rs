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

use noxerve_membership::{Config, Membership, Message, Meta, Status, Update};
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

fn member() -> Membership {
    Membership::new(
        ME,
        "quic://10.0.0.1:43100",
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"laws"), ME, 1),
    )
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
}
