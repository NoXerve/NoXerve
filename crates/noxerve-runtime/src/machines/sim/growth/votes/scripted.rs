//! Shapes that the sweeps reach seldom, set up by hand on a group of five
//! that grew whole: each shows its planted bug.

use super::super::super::Bus;
use super::super::{Plant, ended, placed};
use super::VoterAnswer;

/// A group of five that grew whole, each worker's use over: worker 1's
/// voter pinned to `first`, a first set; the others' to `others`, by a
/// move from `from` if that is given.
fn set_up(plant: Plant, first: &[u64], others: &[u64], from: Option<&[u64]>) -> Bus {
    set_up_of(5, plant, first, others, from)
}

/// [`set_up`] in a group of `n`.
fn set_up_of(n: u64, plant: Plant, first: &[u64], others: &[u64], from: Option<&[u64]>) -> Bus {
    let mut bus = ended(1, n, false, plant);
    for (id, w) in &mut bus.workers {
        assert!(w.up);
        w.used = None;
        w.vote.certified = None;
        w.vote.named_by.clear();
        // Nor did any move end at a set the script names.
        w.vote.moves.clear();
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
/// The same check keeps a move out of a set whose members are pinned to it
/// as another first set, which the sweep no longer reaches since a refusal
/// for an epoch names that set (rule 3), as seed 208087272 did before.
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
/// for ever, untold. The sweep reaches this seldom now: a candidate that
/// hears of the set in use before it moves asks that one first (rule 3),
/// as in seed 4341, which found it before, so only a first pin whose other
/// members are pinned by moves of a set it never heard of in use is left.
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
/// Planted, it asks its own pin, and its voter grants it. The sweep cannot
/// tell it now: in the runs where the planted worker splits, as seed
/// 208081283 did, it learned the set in use and started again before its
/// voter answered, the memory-only case of item 26, and a worker that
/// learns of the second set by the grants holds neither (rule 3).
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
        bus.propose((2, 1, bus.life(2, 1)), own.clone(), promised + 1);
        let granted = bus.workers[&1].vote.promised > promised;
        assert_eq!(granted, plant != Plant::None, "{plant:?}");
    }
}

/// Worker 1's voter is pinned to the first set [1, 2, 3], and worker 1
/// held [4], which moved to [3, 4, 5] since: the voter grants its pin,
/// standing on no set that grew. Planted, it stands on [4], refuses its
/// own pin, and those that ask it wait untold. The sweep reached it only by
/// a move into the voter's own pin, as in seed 208089357, which the voter
/// now refuses at the move's look; a set it held growing into another set
/// is left, which takes a worker that holds a set beside its voter's pin.
#[test]
fn a_pinned_voter_stands_on_no_set_that_grew() {
    for plant in [Plant::None, Plant::PinnedStandsOnShown] {
        let own = vec![1, 2, 3];
        let mut bus = set_up(plant, &own, &[3, 4, 5], Some(&[4]));
        for id in [2, 3] {
            bus.workers.get_mut(&id).unwrap().chosen = Some(own.clone());
            bus.workers.get_mut(&id).unwrap().vote.from = None;
        }
        bus.workers.get_mut(&1).unwrap().vote.certified = Some(vec![4]);
        let promised = bus.workers[&1].vote.promised;
        bus.propose((2, 1, bus.life(2, 1)), own.clone(), promised + 1);
        let granted = bus.workers[&1].vote.promised > promised;
        assert_eq!(granted, plant == Plant::None, "{plant:?}");
    }
}

/// A worker that is no voter of a first set that placement gives it, and
/// that its voters refused for good, is told of the dead set (rule 7): its
/// own voter never refuses it. Planted, it is not, and asks for ever. The
/// sweep no longer reaches this since a refusal for an epoch names the set
/// (rule 3), as seed 208071955 did before; the check stays, as a second
/// line, and this is its test.
#[test]
fn a_worker_outside_a_dead_first_set_it_placed_is_told() {
    for plant in [Plant::None, Plant::SilentNonVoter] {
        // Of four, placement gives three: one worker is outside the set.
        let all = [1, 2, 3, 4];
        let mut bus = set_up_of(4, plant, &all, &all, None);
        let set = placed(bus.salt, &bus.workers[&1].pins().base(&[]));
        let id = *all
            .iter()
            .find(|w| !set.contains(w))
            .expect("a worker outside");
        assert_eq!(placed(bus.salt, &bus.workers[&id].pins().base(&[])), set);
        let w = bus.workers.get_mut(&id).unwrap();
        w.asking.0 = set.clone();
        let refusers = set.iter().copied().collect();
        w.vote.refusing.insert(set.clone(), (refusers, None));
        assert_eq!(bus.first_sets(id), plant == Plant::None, "{plant:?}");
    }
}

/// A worker advertises its voter's pin only once it is certified (rule
/// 4): a set no majority granted may be no first set in use, and one that
/// takes it from the advertisement asks it as if it were. Planted, the
/// others' uncertified pins are advertised. Since a refusal for an epoch
/// names the set (rule 3), the sweep reaches a wrong end from it seldom:
/// seed 208073818 of five, one in 10,000 scanned.
#[test]
fn a_pin_no_majority_granted_is_not_advertised() {
    for plant in [Plant::None, Plant::AdvertiseUncertified] {
        let others = vec![2, 3, 4];
        let bus = set_up(plant, &[1, 2, 3], &others, None);
        let expected = (plant == Plant::AdvertiseUncertified).then(|| others.clone());
        assert_eq!(bus.advertised(1), expected, "{plant:?}");
    }
}

/// Worker 1 asks [3, 4, 5], a set of its own choice, while the group of
/// five is pinned to all five, certified. Answers to an attempt it made
/// before on that set come late: a grant by voter 3 and a refusal of an
/// epoch by voter 4. They name nothing of [3, 4, 5]: worker 1 knows one
/// set in use. Planted, each names its voter pinned to the set asked now,
/// as the runtime's hold did before a reply named the set its round
/// asked: two sets in use, and its program is told so.
#[test]
fn a_late_answer_for_another_set_names_no_pin_of_the_set_asked_now() {
    for plant in [Plant::None, Plant::NamesByCurrent] {
        let all = vec![1, 2, 3, 4, 5];
        let mut bus = set_up(plant, &all, &all, None);
        for w in bus.workers.values_mut() {
            w.vote.certified = Some(all.clone());
        }
        let asked = vec![3, 4, 5];
        let w = bus.workers.get_mut(&1).unwrap();
        w.chosen = Some(asked.clone());
        w.asking = (asked, Default::default());
        let epoch = w.vote.epoch;
        bus.proposed(3, 1, all.clone(), epoch, VoterAnswer::Granted);
        bus.proposed(4, 1, all.clone(), epoch, VoterAnswer::Stale(epoch + 1));
        assert_eq!(
            bus.two_in_use(1),
            plant == Plant::NamesByCurrent,
            "{plant:?}"
        );
    }
}

/// Worker 1 asks [3], a first set that voter 3 alone pins, and voter 3
/// refuses its epoch as stale. A voter refuses an epoch of a first set
/// only once it is pinned to it, so the refusal names [3] in use, as an
/// answer with the set does (rule 3): worker 1 asks it again at a later
/// epoch, and places no set anew as its universe grows. Planted, it takes
/// the refusal as no sign of a pin and knows no set in use, as seed
/// 208127638 of three showed before, where 1 placed [1, 2, 3] beside [3].
#[test]
fn a_set_refused_for_its_epoch_is_asked_again_and_not_placed_anew() {
    for plant in [Plant::None, Plant::IgnorePromised] {
        let all = [1, 2, 3, 4, 5];
        let mut bus = set_up(plant, &all, &all, None);
        bus.workers.get_mut(&3).unwrap().chosen = Some(vec![3]);
        let w = bus.workers.get_mut(&1).unwrap();
        w.asking.0 = vec![3];
        let epoch = w.vote.epoch;
        bus.proposed(3, 1, vec![3], epoch, VoterAnswer::Stale(epoch + 1));
        let named = bus.workers[&1].named == Some(vec![3]);
        let in_use = bus.in_use(1).contains(&vec![3]);
        let base = plant == Plant::None;
        assert_eq!((named, in_use), (base, base), "{plant:?}");
    }
}

/// Worker 3's voter is pinned to [1, 2, 3], and it asks that set. Voter 1
/// refuses its epoch as stale, and voter 2 answers that it is pinned to
/// [2], a set of one placed while 1 and 3 were away (item 26, case 1).
/// Counting voter 1's refusal, worker 3 knows both sets in use and holds
/// neither (rule 3). Planted, it counts [1, 2, 3] as its own voter's pin
/// alone, takes [2] as the one set in use, and would hold on it beside
/// voter 1, extending one side of the split, as seed 208120963 of three
/// showed before.
#[test]
fn a_worker_that_counts_refusals_as_pins_extends_no_side_of_a_split() {
    for plant in [Plant::None, Plant::IgnorePromised] {
        let own = vec![1, 2, 3];
        let mut bus = set_up(plant, &own, &own, None);
        bus.workers.get_mut(&2).unwrap().chosen = Some(vec![2]);
        let w = bus.workers.get_mut(&3).unwrap();
        w.asking.0 = own.clone();
        let epoch = w.vote.epoch;
        bus.proposed(1, 3, own.clone(), epoch, VoterAnswer::Stale(epoch + 1));
        let pinned = VoterAnswer::Voters {
            set: vec![2],
            pinned: true,
            placed: Vec::new(),
        };
        bus.proposed(2, 3, own.clone(), epoch, pinned);
        let in_use = bus.in_use(3);
        let base = plant == Plant::None;
        assert_eq!(in_use.contains(&own), base, "{plant:?}: {in_use:?}");
        assert!(in_use.contains(&vec![2]), "{plant:?}: {in_use:?}");
        if base {
            assert!(bus.two_in_use(3), "{in_use:?}");
        }
    }
}

/// Worker 1's voter is pinned to [1, 2, 3], its own first set, and worker
/// 1 asks it in a group of four. Voters 2 and 3 answer that they are
/// pinned to [2] and [3], first sets of their own that never pin [1, 2,
/// 3]: no majority of it ever granted, nor ever will, and the voter drops
/// it (rule 7), so that its worker places again. Planted, it keeps the pin,
/// and its worker waits on a set that never answers, as seed 1114 of four
/// showed before.
#[test]
fn a_first_pin_a_majority_of_its_set_refused_is_dropped() {
    for plant in [Plant::None, Plant::KeepDeadPin] {
        let own = vec![1, 2, 3];
        let mut bus = set_up_of(4, plant, &own, &own, None);
        for id in [2, 3] {
            bus.workers.get_mut(&id).unwrap().chosen = Some(vec![id]);
        }
        let w = bus.workers.get_mut(&1).unwrap();
        w.asking.0 = own.clone();
        let epoch = w.vote.epoch;
        for id in [2, 3] {
            let pinned = VoterAnswer::Voters {
                set: vec![id],
                pinned: true,
                placed: Vec::new(),
            };
            bus.proposed(id, 1, own.clone(), epoch, pinned);
        }
        let w = &bus.workers[&1];
        let dropped = w.chosen.is_none() && w.vote.refused.contains(&own);
        assert_eq!(dropped, plant == Plant::None, "{plant:?}: {:?}", w.chosen);
    }
}
