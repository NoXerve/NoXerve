//! The planted bugs that the waits model finds, each by the model and
//! the property that `NOXERVE_PLANTED` names.

use super::*;

/// The planted bug that `NOXERVE_PLANTED` names, found:
/// - `keeps-waiting`: without withdrawals, the voters keep naming
///   candidates that cannot win, and nobody gets the hold;
/// - `names-past-a-grant`: a voter keeps naming a member after another
///   came to hold there;
/// - `waits-for-a-better-claim`: a waiting candidate that voters keep an
///   epoch for goes on waiting when a better-ranked member claims the
///   hold, and nobody gets it;
/// - `probe-kept-waiting`: a voter keeps a probe waiting, and names the
///   candidate that only asked for its key;
/// - `older-pre-vote-replaces`: an older pre-vote that comes late takes
///   the place of the newer one at the voter;
/// - `late-no-way-counts`: a late report that no way took a request puts
///   a voter out of reach for good, and nobody gets the hold;
/// - `withdrawn-pre-vote-waits`: a late pre-vote of a round that the
///   candidate withdrew waits at the voter all the same;
/// - `votes-for-an-unseen-successor`: a voter votes for the successor of
///   a handover that has no path to it, and keeps an epoch for it that its
///   release cannot reach;
/// - `names-past-a-holder-alive-again`: a voter that took the holder for
///   dead and hears that it is alive again keeps naming another member
///   while that holder holds there;
/// - `ignores-members-apart`: a candidate goes on waiting at voters that
///   name a member that membership has out of its reach, which no claim
///   tells to make way, and nobody gets the hold. With releases of kept
///   epochs on, the waits model does not reach this stall within its
///   bound: a gap of the model, on the hardening list. It is searched for
///   with releases off, which the runtime does not run, and its unit test
///   finds the bug;
/// - `keeps-a-voter-unreleased`: a candidate that heard a release found
///   no way to a voter keeps counting that voter out of reach after the
///   voter answered it without naming that member;
/// - `drops-a-newer-pre-vote-on-a-grant`: a grant of an older attempt that
///   comes late drops the newer pre-vote that waits at the voter, and the
///   candidate waits there for nothing;
/// - `drops-any-pre-vote-on-a-close`: the voter takes in the close of a
///   link after a pre-vote that came on the next one, drops that one, and
///   the candidate waits there for nothing;
/// - `releases-kept-where-made-way`: with 10 and 20 linked to every
///   voter, 20 makes way at a voter that names 10, keeps the epoch it
///   asked for as 10 holds elsewhere, and releases it on telling 10 that
///   it is back also at that voter, which ends the pre-vote that waits
///   there for 20's turn;
/// - `releases-where-made-way-on-a-back`: on the same links, 20 makes way
///   at voters that name 10, and 10, asking at a voter that keeps 20's
///   epoch still, tells 20 that it claims the hold; 20 releases that
///   epoch also where it made way, which ends the pre-votes that wait
///   there.
/// - `stays-past-holding`, `forgets-a-release-lost-in-its-round` and
///   `sends-no-pre-vote-again-on-a-close`: the models of `let_go`, where
///   a holder lets go, each by random walks alone (see there).
///
/// Two plants of the same kind are for the bus and their unit tests alone:
/// `keeps-a-behind-waiter-silent` needs a voter whose state version moves,
/// and `lets-a-replaced-naming-go` a yes that a closing link loses, and the
/// model has neither.
///
/// The model does not find `answers-no-later-claim` (rule 11: a
/// candidate tells a later-ranked member once more when that member
/// claims the hold), and its unit test alone finds it
/// (`waits::a_later_claim_of_a_named_holder_is_answered_once`). The rule
/// covers a member that took an epoch at the voters after it was first
/// told. That grant changes the voter, and the candidate hears the newer
/// epoch from the voter anyway: a pre-vote that waits there is answered
/// again (voter rule 7), and a grant asked there is refused naming the
/// member with a newer `highest`, which sends it `back` again (rule 9).
/// An answer that a closing link loses is asked for again once the voter
/// is back. So rule 11 tells the member one answer earlier, and no run
/// that the model makes needs it to reach a holder.
///
/// Nor does it find `keeps-claims-silent` (a member that lets go, or
/// gives up asking, tells each claimant that no handover comes), which
/// its unit test alone finds
/// (`let_go::a_holder_that_lets_go_tells_each_member_whose_claim_it_kept`).
/// Planted, a claimant keeps the epoch it asked for at a voter for a
/// handover that never comes. It waits then only where a voter names in
/// its place a member that claims the hold from it, as the voters' order
/// puts that member first where the views do not: the claimant makes way
/// for it, and releases the epoch, by the rule that it heeds the voters'
/// order (`ignores-the-voters-order`). Where the views agree with the
/// voters' order, it is named at the voters it waits at, and asks with
/// the epoch it kept. So the word spares a claimant one more turn, and no
/// walk found a run that needs it to reach a holder: on
/// `let_go::claims_let_go`, walks of 20 million states from seeds 0 to 3
/// found no stall with it planted, nor walks from seeds 0 and 1 with the
/// answer of a member that wants nothing planted too.
///
/// Nor does it find `counts-an-older-back-as-kept` (rule 12b: an older
/// epoch that only a `back` named counts as nothing kept before), which
/// its unit test alone finds
/// (`a_contender_keeps_its_epoch_for_a_handover_after_a_back_of_an_older_one`).
/// Planted, a candidate releases the epoch it asked for though its claim
/// may bring a handover of it, and the handover fails at every voter that
/// the release reached first. Such releases went round for ever only
/// where the successor had no path to a voter. A voter now votes for a
/// successor only if it sees a path from it (voter rule 5), so the
/// handover is a plain release there and the next attempt ends it; the
/// plant then costs messages, not a holder, and every graph of
/// `every_reach_pattern` with one missed release stays within its
/// allowance with it.
pub(super) fn find() {
    let bug = std::env::var("NOXERVE_PLANTED").expect("NOXERVE_PLANTED names a bug");
    let (m, property) = match bug.as_str() {
        "keeps-waiting" => (stall(), HOLDER),
        "names-past-a-grant" => (WaitsModel::pattern(0b1_1111_1111), NAMING),
        "waits-for-a-better-claim" => (released_late(), HOLDER),
        "drops-any-pre-vote-on-a-close" => (reopened(), WAITING),
        "tells-a-holder-once" => (missed_without_a_path(), TOLD),
        "makes-way-where-withdrawn" => (spoke_again(), HOLDER),
        "tells-waiters-no-holder" => (WaitsModel::pattern(0b1_1111_1111), TOLD),
        "probe-kept-waiting" => (probing(), ASKED),
        "older-pre-vote-replaces" => (late(), NEWEST),
        "late-no-way-counts" => (reopened(), HOLDER),
        "keeps-a-voter-unreleased" => (missed(), UNRELEASED),
        "ignores-members-apart" => (
            WaitsModel {
                releases_kept: false,
                ..missed_without_a_path()
            },
            HOLDER,
        ),
        "names-past-a-holder-alive-again" => (revived(), NAMING),
        "votes-for-an-unseen-successor" => (missed_without_a_path(), SEEN),
        "withdrawn-pre-vote-waits" => (late(), NEWEST),
        "releases-kept-where-made-way" | "releases-where-made-way-on-a-back" => {
            (made_way(), MADE_WAY)
        }
        "stays-past-holding" => (super::let_go::late_grant_let_go(), LET_GO),
        "forgets-a-release-lost-in-its-round" => (super::let_go::lost_let_go(), HOLDER),
        "sends-no-pre-vote-again-on-a-close" => (super::let_go::closed_let_go(), MADE_WAY),
        other => panic!("no model finds {other}"),
    };
    // Depth first, for three minutes or 60 million states: a search
    // breadth first keeps every state of a level, more than a runner's
    // memory before the stall of `missed` is reached, and one depth first
    // keeps every state it saw, past the memory of a runner in three
    // minutes on some models. Then random walks, which reach deep runs of
    // the models too large to search.
    // The models of `let_go` are walked alone: their runs that let go
    // after a fault are past what a search reaches in three minutes.
    let walks_alone = [
        "stays-past-holding",
        "forgets-a-release-lost-in-its-round",
        "sends-no-pre-vote-again-on-a-close",
    ];
    let finish = || HasDiscoveries::AnyOf([property].into());
    let searched = (!walks_alone.contains(&bug.as_str())).then(|| {
        (m.clone().checker().threads(threads()))
            .finish_when(finish())
            .timeout(Duration::from_secs(180))
            .target_state_count(60_000_000)
            .spawn_dfs()
            .join()
    });
    let path = searched.and_then(|c| c.discovery(property)).or_else(|| {
        let c = (m.checker().threads(threads()))
            .finish_when(finish())
            .target_state_count(50_000_000)
            .spawn_simulation(0, UniformChooser)
            .join();
        c.discovery(property)
    });
    let path = path.expect("the bug is found");
    eprintln!("{property}: {:#?}", path.into_actions());
}
