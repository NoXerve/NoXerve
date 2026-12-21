//! Shapes that the sweeps reach seldom, set up by hand on a group of five
//! that grew whole: each shows its planted bug.

use super::super::super::Bus;
use super::super::{Plant, ended};
use super::VoterAnswer;

/// A group of five that grew whole, each worker's use over: worker 1's
/// voter pinned to `first`, a first set; the others' to `others`, by a
/// move from `from` if that is given.
fn set_up(plant: Plant, first: &[u64], others: &[u64], from: Option<&[u64]>) -> Bus {
    let mut bus = ended(1, 5, false, plant);
    for (id, w) in &mut bus.workers {
        assert!(w.up);
        w.used = None;
        w.vote.certified = None;
        w.vote.named_by.clear();
        (w.chosen, w.vote.from) = match id {
            1 => (Some(first.to_vec()), None),
            _ => (Some(others.to_vec()), from.map(<[u64]>::to_vec)),
        };
    }
    bus
}

/// Worker 4 holds [4], a first set of its own, while workers 1, 2, 3 and
/// 5 are pinned to [1, 2, 3, 4, 5] by a move from [1, 2, 3]: two lineages
/// in use, as item 26 leaves them. Placement over all five moves [4] to
/// the set of the other lineage's name.
fn two_lineages(plant: Plant) -> Bus {
    let all = [1, 2, 3, 4, 5];
    let mut bus = set_up(plant, &all, &all, Some(&[1, 2, 3]));
    bus.workers.get_mut(&4).unwrap().chosen = Some(vec![4]);
    bus.workers.get_mut(&4).unwrap().vote.from = None;
    bus.workers.get_mut(&1).unwrap().vote.from = Some(vec![1, 2, 3]);
    let epoch = bus.workers[&4].vote.promised + 1;
    bus.hold(4, vec![4], epoch);
    bus
}

/// The members of the other lineage answer the move's `look` with their
/// moves: worker 4 knows both lineages in use and holds neither, and the
/// move is not made. Planted, it is, and one name stands for two
/// lineages, whose voters keep epochs that no floor of the move reached.
#[test]
fn a_move_into_the_set_of_another_lineage_is_not_made() {
    let bus = two_lineages(Plant::None);
    let w = &bus.workers[&4];
    assert!(w.vote.moves.is_empty(), "{:?}", w.vote.moves);
    assert!(bus.two_in_use(4));
    let bus = two_lineages(Plant::MovesIntoAHeldName);
    let all = vec![1, 2, 3, 4, 5];
    assert_eq!(bus.workers[&4].vote.moves, [(vec![4], all.clone())]);
    let from: Vec<_> = bus.workers.values().map(|x| x.vote.from.clone()).collect();
    let (a, b) = (Some(vec![1, 2, 3]), Some(vec![4]));
    assert_eq!(from, [a.clone(), a.clone(), a.clone(), b, a]);
    assert!(
        bus.workers
            .values()
            .all(|x| x.chosen.as_ref() == Some(&all))
    );
}

/// Worker 1's voter is pinned to the first set [1, 2, 4], whose other
/// members are pinned to [2, 3, 4] by a move from [3]: they answer its
/// request with their moves, which never pin [1, 2, 4], and it drops the
/// set (rule 7). Planted, it takes no such answer as a refusal, and asks
/// for ever, untold.
#[test]
fn a_first_pin_whose_voters_moved_elsewhere_is_dropped() {
    for plant in [Plant::None, Plant::IgnoreMoved] {
        let own = vec![1, 2, 4];
        let mut bus = set_up(plant, &own, &[2, 3, 4], Some(&[3]));
        let epoch = bus.workers[&1].vote.epoch;
        bus.workers.get_mut(&1).unwrap().asking.0 = own.clone();
        for voter in [2, 4] {
            let (set, from) = (vec![2, 3, 4], vec![3]);
            let answer = VoterAnswer::Moved {
                set,
                from,
                promised: 0,
            };
            bus.proposed(voter, 1, own.clone(), epoch, answer);
        }
        let dropped = bus.workers[&1].chosen.is_none();
        assert_eq!(dropped, plant == Plant::None, "{plant:?}");
    }
}

/// Worker 1 knows [3] in use, held by its member alone, and its voter is
/// pinned to [1, 2, 3], a first set no other voter granted: it asks [3],
/// and its voter refuses worker 2 the set it is pinned to (rule 3).
/// Planted, it asks its own pin, and its voter grants it.
#[test]
fn a_worker_that_knows_one_first_set_in_use_asks_it_before_its_own_pin() {
    for plant in [Plant::None, Plant::AsksOwnPastOneInUse] {
        let own = vec![1, 2, 3];
        let mut bus = set_up(plant, &own, &own, None);
        bus.workers.get_mut(&3).unwrap().chosen = Some(vec![3]);
        let named = &mut bus.workers.get_mut(&1).unwrap().vote.named_by;
        named.entry(vec![3]).or_default().insert(3);
        let asks = if plant == Plant::None {
            vec![3]
        } else {
            own.clone()
        };
        assert_eq!(bus.set_known(1), Some(asks), "{plant:?}");
        let promised = bus.workers[&1].vote.promised;
        bus.propose(2, 1, own.clone(), promised + 1);
        let granted = bus.workers[&1].vote.promised > promised;
        assert_eq!(granted, plant != Plant::None, "{plant:?}");
    }
}
