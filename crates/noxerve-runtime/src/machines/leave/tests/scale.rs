//! What a leave costs in a large group, and where its load goes.

use noxerve_placement::{GroupSalt, View, place};

use super::*;

/// What the leaves of some members at once came to.
#[derive(Debug)]
struct Cost {
    /// The most questions that one leaver asked.
    asked: usize,
    /// The most questions that one member got.
    got: usize,
    /// How often entries were sent.
    sent: usize,
    /// The most times one member that stays was sent entries.
    taken: usize,
    /// How many leaves ended without a member that holds the map.
    failed: usize,
}

/// The members `0..leaving` of `members` leave at once, each with one map
/// whose entries no other member holds. `width`: how many each asks at once.
fn leave(members: u64, leaving: u64, width: usize) -> Cost {
    // As worker ids are: spread over all numbers.
    let id = |i: u64| (i + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 1;
    let leavers: BTreeSet<WorkerId> = (0..leaving).map(id).collect();
    let salt = GroupSalt::derive(b"scale");
    let mut got: BTreeMap<WorkerId, usize> = BTreeMap::new();
    let mut taken: BTreeMap<WorkerId, usize> = BTreeMap::new();
    let (mut most, mut sent, mut failed) = (0, 0, 0);
    for &me in &leavers {
        let others = View::new(0, (0..members).map(id).filter(|&w| w != me));
        // The order of `mesh/leave.rs`.
        let order = place(&salt, &others, b"leave", &me.to_be_bytes(), usize::MAX);
        let (mut m, out) = start(&["a"], &order, width);
        let mut out = VecDeque::from(out);
        let (mut asked, mut of) = (0, BTreeMap::new());
        while let Some(o) = out.pop_front() {
            let (to, question) = match o {
                Output::Ask { to, questions, .. } => (to, *questions.keys().next().unwrap()),
                Output::Tell { answered, next } => {
                    let to = of[&answered];
                    *taken.entry(to).or_default() += 1;
                    sent += 1;
                    (to, next)
                }
                Output::Over(holder) => {
                    failed += usize::from(holder.is_none());
                    break;
                }
            };
            asked += 1;
            *got.entry(to).or_default() += 1;
            of.insert(question, to);
            out.extend(step(
                &mut m,
                match leavers.contains(&to) {
                    true => Input::Leaves { from: to, question },
                    false => answer(to, question, false),
                },
            ));
        }
        most = most.max(asked);
    }
    Cost {
        asked: most,
        got: got.into_values().max().unwrap_or_default(),
        sent,
        taken: taken.into_values().max().unwrap_or_default(),
        failed,
    }
}

/// What one leaver asks and sends does not grow with the group, and when
/// many leave at once, the members that stay share what they hand over.
#[test]
fn a_leave_costs_the_same_among_3_and_3000_members() {
    for members in [3, 30, 300, 3_000] {
        let one = leave(members, 1, 3);
        assert!(one.asked <= 6 && one.sent <= 3, "{members}: {one:?}");
        let many = leave(members, (members / 10).min(100), 3);
        assert_eq!(many.failed, 0, "{members}");
        assert!(many.asked <= 20, "{members}: {many:?}");
        assert!(many.got <= 20 && many.taken <= 6, "{members}: {many:?}");
    }
}
