//! The sweeps of joins alone: workers that found a group, or join one, over
//! every way to hand out their addresses, some crashing.

use super::*;

#[test]
fn three_workers_found_one_group_whatever_their_addresses() {
    for founding in [
        [FOUND, WAIT, WAIT],
        [FOUND, WAIT, MEMBER],
        [FOUND, FAIL, FAIL],
        [FOUND, FAIL, WAIT],
        [FAIL, FAIL, FAIL],
        [FAIL, FAIL, MEMBER],
        [FOUND, FOUND, WAIT],
        [FOUND, FOUND, FOUND],
        [FOUND, FOUND, MEMBER],
    ] {
        holds(&sweep(&founding, 2, true, (0, 0), Rule::Closed, false));
    }
}

/// Three joining workers next to a member of an existing group: all 512
/// ways to hand out their addresses.
#[test]
fn no_worker_founds_next_to_a_group_that_can_admit_it() {
    let swept = sweep(
        &[FOUND, WAIT, WAIT, MEMBER],
        3,
        false,
        (0, 0),
        Rule::Closed,
        false,
    );
    assert_eq!(swept.settings, 512);
    holds(&swept);
}

/// The planted rules: a founder that looks at its own addresses alone, and
/// one that looks one worker further. The sweep finds the second group
/// each starts.
#[test]
fn a_founder_that_does_not_look_all_the_way_is_found() {
    let settings = [FOUND, WAIT, WAIT, MEMBER];
    let joining = sweep(&settings, 3, false, (0, 0), Rule::Joining, false);
    let waiting = sweep(&settings, 3, false, (0, 0), Rule::Waiting, false);
    assert!(joining.broken.len() > waiting.broken.len());
    let (chain, broken) = waiting
        .broken
        .iter()
        .min_by_key(|(s, _)| s.addresses.iter().map(BTreeSet::len).sum::<usize>())
        .expect("a second group");
    assert_eq!(
        chain.addresses,
        [vec![1], vec![2], vec![3], vec![]].map(BTreeSet::from_iter),
        "{broken}"
    );
}

/// One joining worker crashes and starts again, at any point.
#[test]
fn a_crash_of_a_joining_worker_starts_no_second_group() {
    for founding in [[FOUND, WAIT, MEMBER], [FOUND, FAIL, MEMBER]] {
        holds(&sweep(&founding, 2, true, (1, 0), Rule::Closed, false));
    }
}

/// The sweeps of protocol.yml.
#[test]
fn the_nightly_sweeps_hold() {
    if !full() {
        return;
    }
    let one = [FOUND, WAIT, WAIT, MEMBER];
    let two = [FOUND, FOUND, WAIT, MEMBER];
    for founding in [[FOUND, WAIT, WAIT], [FOUND, FAIL, WAIT], [FAIL, FAIL, FAIL]] {
        holds(&sweep(&founding, 2, true, (1, 0), Rule::Closed, true));
    }
    holds(&sweep(&one, 3, true, (0, 0), Rule::Closed, true));
    holds(&sweep(&two, 3, true, (0, 0), Rule::Closed, true));
    holds(&sweep(&one, 3, false, (1, 0), Rule::Closed, true));
    holds(&sweep(&one, 3, false, (0, 1), Rule::Closed, true));
    holds(&sweep(&two, 3, false, (0, 1), Rule::Closed, true));
    let alone = [FOUND, WAIT, WAIT, WAIT];
    holds(&sweep(&alone, 2, true, (0, 0), Rule::Closed, true));
    // Two founders, and a crash of either or of the worker between them,
    // which comes back or stays down; planted, the rule before giving way.
    let two = [FOUND, FOUND, WAIT];
    holds(&sweep(&two, 2, true, (1, 0), Rule::Closed, true));
    holds(&downs(&two, Rule::Closed));
    let eager = sweep(&two, 2, true, (1, 0), Rule::Eager, true);
    assert!(
        eager.broken.iter().any(|(_, e)| e.contains("founds, and")),
        "{:?}",
        eager.broken.first()
    );
}

/// Every way to hand out up to two addresses each to `founding`, with
/// each link cut or not, and one joining worker that crashes and stays
/// down.
fn downs(founding: &[Option<Founding>], rule: Rule) -> Swept {
    let settings: Vec<Setting> = sweep_settings(founding, 2, true, (0, 0), rule, true)
        .into_iter()
        .map(|s| Setting { downs: 1, ..s })
        .collect();
    run(
        &settings,
        &format!("{founding:?}, one crash that stays down, {rule:?}"),
    )
}
