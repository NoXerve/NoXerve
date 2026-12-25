//! Holders that let go: each candidate that holds may release the hold
//! once ([`WaitsModel::lets_go`]), and then wants it no more. The others
//! still reach a holder, and no release leaves a voter keeping the epoch
//! for the member that let it go.
//!
//! Each is a sample by random walks, not a search: the runs that let go
//! after a turn of ranks, a missed release or a closed link are too deep
//! for a search on every run. `WAITS_LET_GO_STATES` sets how many states
//! each visits, two million by default.

use super::*;

/// How many states each walk of this module visits.
fn let_go_states() -> usize {
    std::env::var("WAITS_LET_GO_STATES")
        .ok()
        .filter(|v| !v.is_empty())
        .map(|v| v.parse().expect("WAITS_LET_GO_STATES is a number"))
        .unwrap_or(2_000_000)
}

/// `bits` as [`WaitsModel::pattern`] links them, where a holder may let
/// go once.
fn letting_go(bits: u16) -> WaitsModel {
    WaitsModel {
        lets_go: 1,
        ..WaitsModel::pattern(bits)
    }
}

/// 10 and 20 reach every voter, and a grant may come late. 20 holds while
/// its grant to a voter that refused it `named` before is still on its
/// way, and lets go: its release reaches that voter after the grant, so
/// that the voter, should it take the grant, takes the release too.
/// Before what an attempt knew of its voters ended with holding, the
/// release went past that voter.
#[test]
fn a_holder_that_lets_go_releases_where_its_grant_may_still_land() {
    walk_for(&late_grant_let_go(), 1, let_go_states());
}

/// The model of [`a_holder_that_lets_go_releases_where_its_grant_may_still_land`].
pub(super) fn late_grant_let_go() -> WaitsModel {
    WaitsModel {
        delays: 1,
        ..letting_go(0b0_0011_1111)
    }
}

/// Every candidate reaches every voter, and the ranks of 20 and 30 may
/// turn. A holder lets go while a worse-ranked member's claim is kept,
/// whose attempt keeps an epoch at a voter for the handover it waits
/// for: the holder tells it that no handover comes, and it asks with
/// that epoch. Told nothing, it kept the epoch for good, and the voters
/// that named the others waited on it.
#[test]
fn a_holder_that_lets_go_tells_the_members_whose_claims_it_kept() {
    walk_for(&claims_let_go(), 1, let_go_states());
}

/// The model of [`a_holder_that_lets_go_tells_the_members_whose_claims_it_kept`].
pub(super) fn claims_let_go() -> WaitsModel {
    WaitsModel {
        reranks: 1,
        ..letting_go(0b1_1111_1111)
    }
}

/// Every candidate reaches every voter, and a voter may miss a release.
/// The holder lets go, a voter that named it misses the release, and a
/// quorum takes it: once the voter is back, the release goes to it again.
/// The waiters there rank after the holder and never heard that it holds,
/// so nobody else would ever tell it.
#[test]
fn a_release_lost_during_its_round_goes_again_once_the_voter_is_back() {
    walk_for(&lost_let_go(), 1, let_go_states());
}

/// The model of [`a_release_lost_during_its_round_goes_again_once_the_voter_is_back`].
pub(super) fn lost_let_go() -> WaitsModel {
    WaitsModel {
        misses: 1,
        ..letting_go(0b1_1111_1111)
    }
}

/// Each candidate reaches voters 1 and 2, and the ranks of 20 and 30 turn
/// while the voters' order stays: 30 ranks before 20 in the members'
/// views, 20 before 30 at the voters. Once 10 lets go, 30 keeps an epoch
/// at one voter and waits at the other, which names 20, and 20 waits at
/// the first. 30 makes way for 20, which that voter names in its place,
/// and releases the epoch it kept for a member that claims the hold
/// itself.
#[test]
fn views_that_disagree_with_the_voters_order_leave_no_stall() {
    walk_for(&disagreeing_let_go(), 1, let_go_states());
}

/// The model of [`views_that_disagree_with_the_voters_order_leave_no_stall`].
pub(super) fn disagreeing_let_go() -> WaitsModel {
    WaitsModel {
        reranks: 1,
        ..letting_go(0b0_1101_1011)
    }
}

/// 10 and 20 reach every voter, and a link may close and open again. The
/// link that took a candidate's pre-vote closes after the voter answered
/// it, and the voter drops that pre-vote once it learns of the close: the
/// candidate sends it again over the next link, and a grant round makes
/// way nowhere at that voter. Before, it made way at a voter that kept
/// nothing of it, and waited for a word that never came.
#[test]
fn a_pre_vote_lost_with_its_link_goes_again() {
    walk_for(&closed_let_go(), 1, let_go_states());
}

/// The model of [`a_pre_vote_lost_with_its_link_goes_again`].
pub(super) fn closed_let_go() -> WaitsModel {
    WaitsModel {
        reopens: 1,
        ..letting_go(0b0_0011_1111)
    }
}
