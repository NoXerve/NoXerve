#!/usr/bin/env python3
"""Plants the bugs that the simulation bus once found, for CI.

Each bug names the test in noxerve-replication that finds it for sure. CI
plants the bugs again and checks that those tests fail, each on its bug. A
stored seed of the bus tests something only as long as the code draws the
same numbers under it, so CI also checks that the seeds in `tests/bus.rs`
still find theirs.

    plants.py           plants every bug in the working tree, each behind
                        its name: NOXERVE_PLANTED=<name> turns it on
    plants.py --tests   prints each bug with the package and the test that
                        finds it
    plants.py --seeded  prints the bugs that the bus has seeds for

It fails, and changes nothing, when a place to plant in is gone. It never
runs on a tree that is kept: `git checkout crates` removes the bugs again.
"""

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
REPLICATION = "crates/noxerve-replication/src/"
EPOCH = REPLICATION + "epoch/operation.rs"
HOLD = REPLICATION + "hold.rs"
REGISTER = REPLICATION + "register.rs"
RUNTIME = "crates/noxerve-runtime/src/"


def on(name):
    return f'crate::planted("{name}")'


def on_runtime(name):
    return f'noxerve_replication::planted("{name}")'


# By name: the file, the text there, and the text that plants the bug.
PLANTS = {
    "never-yield": [
        (
            REPLICATION + "contention.rs",
            "other != me && self.precedence",
            f"!{on('never-yield')} && other != me && self.precedence",
        )
    ],
    "unread-handover": [
        (
            HOLD,
            "if reading && !superseded && !behind {\n",
            "if reading && !superseded && !behind {\n"
            f"if {on('unread-handover')} {{ return self.hold(token, c); }}\n",
        )
    ],
    "back-names-newest": [
        (
            HOLD,
            "token: kept,\n",
            f"token: if {on('back-names-newest')} "
            "{ self.highest.max(kept) } else { kept },\n",
        )
    ],
    "hands-to-one-behind": [
        (
            HOLD,
            "rank < self.rank && version >= self.version =>",
            f"rank < self.rank && (version >= self.version || {on('hands-to-one-behind')}) =>",
        ),
    ],
    "takes-superseded": [
        (
            HOLD,
            "let superseded = self.highest > token;",
            f"let superseded = self.highest > token && !{on('takes-superseded')};",
        )
    ],
    "takes-while-behind": [
        (
            HOLD,
            "let behind = self.version < version;",
            f"let behind = self.version < version && !{on('takes-while-behind')};",
        )
    ],
    "releases-successors-epoch": [
        (
            HOLD,
            "if t == h && last < h => last,",
            f"if t == h && last < h && !{on('releases-successors-epoch')} => last,",
        )
    ],
    "asks-a-refuser-once": [
        (
            HOLD,
            "if round.age >= renew {",
            f"if round.age >= renew && !{on('asks-a-refuser-once')} {{",
        )
    ],
    "heeds-older-refusal": [
        (
            HOLD,
            "if self.answers_older_copy(&reply) {",
            f"if !{on('heeds-older-refusal')} && self.answers_older_copy(&reply) {{",
        ),
        (
            HOLD,
            "let behind = self.is_behind(&reply);",
            f"let behind = self.is_behind(&reply) || ({on('heeds-older-refusal')}"
            " && self.answers_older_copy(&reply));",
        ),
    ],
    "stops-on-a-newer-token": [
        (
            HOLD,
            "let me = self.lifetime();\n        let ok = match",
            f"let behind = behind || ({on('stops-on-a-newer-token')} && matches!("
            "(&self.state, &reply), (State::Holding { token, .. }, "
            "HoldReply::Refused { highest, .. }) if highest > token));\n"
            "let me = self.lifetime();\n        let ok = match",
        )
    ],
    "tag-without-incarnation": [
        (
            REGISTER,
            "incarnation: self.id.incarnation,\n            op: self.id.op,\n        }\n    }\n\n    /// Starts a round",
            f"incarnation: if {on('tag-without-incarnation')} {{ 0 }} else {{ self.id.incarnation }},\n"
            "            op: self.id.op,\n        }\n    }\n\n    /// Starts a round",
        )
    ],
    "reply-to-earlier-start": [
        (
            REGISTER,
            "if (reply.id != self.id && reply.id != repair)\n            || self.phase == Phase::Done",
            f"if (!(reply.id == self.id || ({on('reply-to-earlier-start')}"
            " && (reply.id.op, reply.id.attempt) == (self.id.op, self.id.attempt)))"
            " && reply.id != repair)\n            || self.phase == Phase::Done",
        )
    ],
    "ignores-claims": [
        (
            EPOCH,
            "claim.precedes(&self.claim())",
            f"!{on('ignores-claims')} && claim.precedes(&self.claim())",
        )
    ],
    "waits-for-false-claims": [
        (
            EPOCH,
            "claim.is_possible()",
            f"(claim.is_possible() || {on('waits-for-false-claims')})",
        )
    ],
    "ballot-without-operation": [
        (
            EPOCH,
            "incarnation: maker.1,\n                op,\n            },",
            "incarnation: maker.1,\n"
            f"                op: if {on('ballot-without-operation')} {{ 0 }} else {{ op }},\n            }},",
        )
    ],
    "largest-epoch-for-value": [
        (
            EPOCH,
            ".max()\n            .unwrap_or_default();\n        let with",
            f".max_by_key(|&(a, e)| if {on('largest-epoch-for-value')} {{ (e, a) }} else {{ (a, e) }})\n"
            "            .unwrap_or_default();\n        let with",
        )
    ],
    "waits-for-gone-voters": [
        (
            HOLD,
            ".extend(gone.iter().filter(|v| self.config.voters",
            f".extend(gone.iter().filter(|v| !{on('waits-for-gone-voters')} && self.config.voters",
        )
    ],
    "resolves-nothing": [
        (
            RUNTIME + "replicas/resolve.rs",
            "    pub(crate) fn resolve_all(&self, mesh: &Arc<Mesh>) {\n",
            "    pub(crate) fn resolve_all(&self, mesh: &Arc<Mesh>) {\n"
            f"if {on_runtime('resolves-nothing')} {{ return; }}\n",
        )
    ],
}

# By name: the test that finds the bug.
TESTS = {
    "never-yield": "contention::tests::the_first_ranked_proposer_never_yields",
    "unread-handover": "hold::tests::an_attempt_takes_a_late_handover_only_if_no_newer_epoch_exists",
    "back-names-newest": "hold::tests::a_contender_names_the_epoch_that_is_kept_for_the_member_it_tells",
    "hands-to-one-behind": "hold::tests::a_holder_gives_way_to_no_claim_from_behind_its_state_version",
    "takes-superseded": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "takes-while-behind": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "releases-successors-epoch": "hold::tests::a_former_holder_never_releases_its_successors_epoch",
    "asks-a-refuser-once": "hold::tests::a_confirm_round_asks_every_voter_again",
    "heeds-older-refusal": "hold::tests::a_holder_ignores_a_refusal_of_its_own_older_confirm",
    "stops-on-a-newer-token": "hold::tests::a_rival_that_never_won_does_not_stop_the_holder",
    "tag-without-incarnation": "register::tests::a_restarted_writer_never_reuses_a_tag",
    "reply-to-earlier-start": "register::tests::a_reply_to_an_earlier_incarnation_is_ignored",
    "ignores-claims": "epoch::tests::the_operation_that_contends_for_longer_goes_first",
    "waits-for-false-claims": "epoch::tests::a_false_claim_is_not_waited_for",
    "ballot-without-operation": "epoch::tests::operations_of_one_worker_never_share_a_ballot",
    "largest-epoch-for-value": "epoch::tests::a_passed_round_does_not_swap",
    "waits-for-gone-voters": "hold::tests::votes::an_attempt_ends_once_too_few_voters_are_left",
    "resolves-nothing": "sim::growths::losses::losing_one_state_at_a_time_breaks_no_promise",
}

# The package of each test, if it is not noxerve-replication: a law of the
# runtime's simulation, run on one seed of its own.
PACKAGES = {
    "resolves-nothing": "noxerve-runtime",
}

# The bugs that `ONCE` in tests/bus.rs has seeds for.
SEEDED = [
    "ignores-claims",
    "ballot-without-operation",
    "heeds-older-refusal",
    "largest-epoch-for-value",
]

SWITCH = '''
/// Whether the planted bug `name` is on: see crates/noxerve-check/plants.py.
#[doc(hidden)]
pub fn planted(name: &str) -> bool {
    static ON: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ON.get_or_init(|| std::env::var("NOXERVE_PLANTED").ok())
        .as_deref()
        == Some(name)
}
'''


def main():
    if PLANTS.keys() != TESTS.keys():
        sys.exit(f"without a test or a place: {PLANTS.keys() ^ TESTS.keys()}")
    if sys.argv[1:] == ["--tests"]:
        package = lambda name: PACKAGES.get(name, "noxerve-replication")
        print("\n".join(f"{name} {package(name)} {test}" for name, test in TESTS.items()))
        return
    if sys.argv[1:] == ["--seeded"]:
        print("\n".join(SEEDED))
        return
    texts = {}
    for name, places in PLANTS.items():
        for file, old, new in places:
            text = texts.get(file) or (ROOT / file).read_text()
            if text.count(old) != 1:
                sys.exit(f"{name}: {file} has its place {text.count(old)} times: {old!r}")
            texts[file] = text.replace(old, new)
    lib = REPLICATION + "lib.rs"
    texts[lib] = (ROOT / lib).read_text() + SWITCH
    for file, text in texts.items():
        (ROOT / file).write_text(text)


main()
