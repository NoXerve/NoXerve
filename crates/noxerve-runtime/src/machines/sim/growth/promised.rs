//! A voter's refusal of an epoch names the first set it is pinned to
//! (docs/protocol.md, section 9.5, voter set, rule 3): the two runs of the
//! sweep that split while candidates took no such refusal as a pin.

use super::{End, Plant, ended};

/// Seed 208127638 of three: voter 3 alone pins [3] and holds on it, and
/// every worker crashes. Worker 1 comes back, asks [3] before it caught
/// up, and voter 3 refuses its first epoch as stale. Its universe grows to
/// all three before another answer comes. Counting the refusal as 3's pin,
/// it asks [3] again at a later epoch; taking it as no sign of a pin, it
/// places [1, 2, 3], which 1 and 2 grant beside [3].
#[test]
fn a_set_refused_for_its_epoch_is_asked_again_and_not_placed_anew() {
    assert_eq!(ended(208_127_638, 3, true, Plant::None).end(), End::Whole);
    let end = ended(208_127_638, 3, true, Plant::IgnorePromised).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}

/// Seed 208120963 of three: voters 1 and 3 pin [1, 2, 3] while 2 is down,
/// and 1 holds on it. 3 is declared gone and 1 crashes; 2 places [2] over
/// the workers it knows and holds on it: the set of one of item 26, case 1,
/// which stays open. Then 3 comes back, its voter still pinned to
/// [1, 2, 3], asks that set, and voter 1 refuses its epoch as stale, while
/// voter 2 answers that it is pinned to [2]. Counting voter 1's refusal, 3
/// knows both sets in use and holds neither. Taking it as no sign of a pin,
/// it counts [1, 2, 3] as its own voter's pin alone, takes [2] as the one
/// set in use, and holds on it beside 1, knowing of [1, 2, 3]: it extends
/// one side of the split.
#[test]
fn a_worker_that_counts_refusals_as_pins_extends_no_side_of_a_split() {
    let end = ended(208_120_963, 3, true, Plant::None).end();
    assert!(matches!(end, End::Item26(_) | End::Told(_)), "{end:?}");
    let end = ended(208_120_963, 3, true, Plant::IgnorePromised).end();
    assert!(matches!(end, End::Split(_)), "{end:?}");
}
