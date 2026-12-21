//! A move into a set that another lineage moved to: the members of that
//! lineage answer its `look` with their moves, and it is not made.

use super::super::super::Bus;
use super::super::{Plant, ended};

/// Worker 4 holds [4], a first set of its own, while workers 1, 2, 3 and
/// 5 are pinned to [1, 2, 3, 4, 5] by a move from [1, 2, 3]: two lineages
/// in use, as item 26 leaves them. Placement over all five moves [4] to
/// the set of the other lineage's name.
fn two_lineages(plant: Plant) -> Bus {
    let mut bus = ended(1, 5, false, plant);
    let all: Vec<_> = bus.workers.keys().copied().collect();
    assert_eq!(all, [1, 2, 3, 4, 5]);
    for (id, w) in &mut bus.workers {
        assert!(w.up);
        w.used = None;
        w.vote.certified = None;
        w.vote.named_by.clear();
        (w.chosen, w.vote.from) = match id {
            4 => (Some(vec![4]), None),
            _ => (Some(all.clone()), Some(vec![1, 2, 3])),
        };
    }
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
