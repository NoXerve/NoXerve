#!/usr/bin/env python3
"""Plants the bugs that the simulation bus once found, and others that a
test must find, for CI.

Each bug names the test in noxerve-replication that finds it for sure, or
a check of its own that ends well only if it finds the bug. CI plants the
bugs again and checks that those tests fail, and those checks end well,
each on its bug. A
stored seed of the bus tests something only as long as the code draws the
same numbers under it, so CI also checks that the seeds in `tests/bus.rs`
still find theirs.

A bug counts as found only if its planted build compiles and a test fails.
`! cargo test` would count a build that does not compile as found, since
cargo fails either way, so a test that must fail runs through fails.sh,
which builds first and ends with 3 when the build does not compile, and
found.sh fails the job then with its own message. CI plants a bug that
does not compile (`--broken`) to see that it does.

    plants.py --plant all
                        plants every bug in the working tree, each behind
                        its name: NOXERVE_PLANTED=<name> turns it on
    plants.py --plant <name>...
                        plants only the bugs named
    plants.py --tests   prints each bug with the package and the test
                        that find it
    plants.py --checks  prints each bug that a test or a check finds, with
                        the command that finds it, for found.sh
    plants.py --broken  prints a plant that does not compile, with its
                        check, which found.sh must fail with 3
    plants.py --seeded  prints the bugs that the bus has seeds for
    plants.py --models  prints each bug that a model finds, with the
                        model's test target
    plants.py --costs   prints each bug that only costs show, with a
                        promise of the costs check that it breaks: a run
                        of the workflow costs.yml with the input
                        planted=<name> checks it

It fails, and changes nothing, when a place to plant in is gone, or on an
argument it does not know; without `--plant` it changes nothing. It never
runs on a tree that is kept: `git checkout crates .github` removes the bugs
again.
"""

import argparse
import pathlib
import sys

from plants_paths import (
    ROOT,
    REPLICATION,
    EPOCH,
    HOLD,
    KEEP,
    ATTEMPT,
    UNRELEASED,
    WAIT,
    NAMED,
    VOTES,
    REACH,
    MEMBERSHIP,
    VERDICT,
    RUNTIME,
    PLACEMENT,
    NET,
    TOOL,
    PKG,
    FAILS,
    FAILS_ON_SEED_1,
    CREDENTIAL,
    DATATYPE,
    BENCH,
    on,
    on_runtime,
)
import plants_admission
import plants_answers
import plants_costs
import plants_credential
import plants_datatype
import plants_drops
import plants_ends
import plants_host
import plants_joint
import plants_lists
import plants_reconcile
import plants_secrets
import plants_register
import plants_starts
import plants_wit
from plants_links import PLANTS as LINK_PLANTS
from plants_replication import PLANTS as REPLICATION_PLANTS

# By name: the file, the text there, and the text that plants the bug.
PLANTS = dict(REPLICATION_PLANTS) | LINK_PLANTS

# By name: the model that finds the bug, as the test target of
# noxerve-check whose ignored test `a_planted_bug_is_found` finds it.
MODELS = {
    "votes-for-an-unseen-successor": "waits_model",
    "keeps-a-voter-unreleased": "waits_model",
    "names-past-a-holder-alive-again": "waits_model",
    "keeps-waiting": "waits_model",
    "names-past-a-grant": "waits_model",
    "waits-for-a-better-claim": "waits_model",
    "drops-any-pre-vote-on-a-close": "waits_model",
    "probe-kept-waiting": "waits_model",
    "older-pre-vote-replaces": "waits_model",
    "late-no-way-counts": "waits_model",
    "withdrawn-pre-vote-waits": "waits_model",
    "tells-a-holder-once": "waits_model",
    "keeps-a-way-made-when-granted": "hold_model",
    "retries-a-refused-attempt-at-once": "hold_model",
    "names-on-a-release-older-than-an-answer": "hold_model",
    "makes-way-where-withdrawn": "waits_model",
    "releases-kept-where-made-way": "waits_model",
    "releases-where-made-way-on-a-back": "waits_model",
    "tells-waiters-no-holder": "waits_model",
    "asks-past-a-kept-epoch": "hold_model",
    "asks-again-on-no-handover": "hold_model",
    "stays-past-holding": "waits_model",
    "forgets-a-release-lost-in-its-round": "waits_model",
    "sends-no-pre-vote-again-on-a-close": "waits_model",
}

# By name: a promise of crates/noxerve-runtime/src/sim/tests/costs/promises.rs
# that the bug breaks, for a bug that costs messages and not the hold.
COSTS = {
    "counts-out-on-a-closed-link": "hold, replaced after a crash: asked after/frames",
    "attempt-deadline": "hold, replaced after a crash: asked after/frames",
}

# Membership: the bugs that the guards of a refutation's priority are
# there for (crates/noxerve-sim/src/joins.rs and tests/laws.rs).
PLANTS |= {
    "refutation-as-news": [
        (
            MEMBERSHIP + "rumors.rs",
            "    pub(super) fn push(&mut self, update: Update, class: Class) {\n",
            "    pub(super) fn push(&mut self, update: Update, class: Class) {\n"
            f"let class = if {on('refutation-as-news')} && class == Class::Refutation "
            "{ Class::News } else { class };\n",
        )
    ],
    "every-raise-ahead": [
        (
            VERDICT,
            "let refutes = old_status == Status::Suspect\n",
            f"let refutes = old_status == Status::Suspect || ({on('every-raise-ahead')} && raise)\n",
        )
    ],
    "no-questions": [
        (
            MEMBERSHIP + "probe.rs",
            "let questions = self.questions(target);",
            f"let questions = if {on('no-questions')} {{ Vec::new() }} else {{ self.questions(target) }};",
        )
    ],
    "longer-window": [
        (
            VERDICT,
            "let end = self.round + self.config.suspicion_rounds(self.len());",
            "let end = self.round + self.config.suspicion_rounds(self.len())"
            f" + u64::from({on('longer-window')});",
        )
    ],
    "waits-for-gone-voters": [
        (
            ATTEMPT,
            "let out = |v: &WorkerId| self.gone.contains(v) || lost.contains(v)",
            f"let out = |v: &WorkerId| (!{on('waits-for-gone-voters')} && self.gone.contains(v)) || lost.contains(v)",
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

# The runtime (crates/noxerve-runtime/src/): a worker in limbo, admitted
# and not in the group yet, that admits whoever asks; one that keeps
# waiting for the start that admitted it once that start is gone, takes no
# member's word that it is, or asks no member again whose watch ended
# without one; a later start of the worker that admitted it that does not
# answer its watch, or that a watch naming the start before it teaches
# nothing; a member that keeps serving a worker over its old link when the
# worker opens another with the same start, instead of the new one from its
# hello on; and a catch-up that waits no more for a listed worker that
# membership declared dead, which may come back with a write; and a hold
# voter that, once it can vote, drops the requests it kept until then
# instead of deciding them, which the move model's `DropsKept` copies, or
# that stays silent when it cannot come to vote with the workers in reach;
# and a hold candidate whose set changes that asks with the new set before
# it goes on from the old candidate, under a round its voters saw, or
# that counts a voter out of the set it asks on a late answer to another,
# or that goes on asking a set its own voter dropped, or one a voter named,
# beside the one first set in use it knows, or whose voter, its pin dropped,
# grants a set before it has heard the others again, or tells its program it
# cannot get the hold before it has.
# And membership
# (crates/noxerve-membership/src/): a member not in the group yet that
# gives its list.
PLANTS |= {
    "admits-in-limbo": [
        (
            RUNTIME + "mesh/admission.rs",
            "Some((true, false)) => break,",
            f"Some((joined, false)) if joined || {on_runtime('admits-in-limbo')} => break,",
        )
    ],
    "waits-in-limbo": [
        (
            RUNTIME + "mesh/limbo.rs",
            "        let mut out = Vec::new();\n        self.join.step(input, &mut out);",
            f"        if matches!(input, join::Input::Again(_)) && {on_runtime('waits-in-limbo')} {{\n"
            "            return;\n        }\n"
            "        let mut out = Vec::new();\n        self.join.step(input, &mut out);",
        )
    ],
    "a-probe-takes-a-kept-place": [
        (
            HOLD,
            "    kept.round() <= new.round() && (probe(kept) || !probe(new))\n",
            f"    kept.round() <= new.round() && (probe(kept) || !probe(new) || {on('a-probe-takes-a-kept-place')})\n",
        )
    ],
    "a-new-set-asks-before-it-goes-on": [
        (
            RUNTIME + "hold/refusals.rs",
            "    pub(super) fn go_on(&self, mesh: &Arc<Mesh>, st: &mut RtState) {\n",
            "    pub(super) fn go_on(&self, mesh: &Arc<Mesh>, st: &mut RtState) {\n"
            f"        if {on_runtime('a-new-set-asks-before-it-goes-on')}\n"
            "            && let Some(earlier) = (st.candidate.clone())\n"
            "                .filter(|c| c.is_idle() || c.is_attempting())\n"
            "        {\n"
            "            st.candidate = None;\n"
            "            st.attempting = false;\n"
            "            self.refresh(mesh, st);\n"
            "            if let Some(c) = st.candidate_mut() {\n"
            "                c.continue_from(&earlier);\n"
            "                let out = match earlier.is_attempting() {\n"
            "                    true => c.ask_now(),\n"
            "                    false => Vec::new(),\n"
            "                };\n"
            "                self.run(mesh, st, out);\n"
            "            }\n"
            "            return;\n"
            "        }\n",
        )
    ],
    "abstains-on-an-answer-to-another-set": [
        (
            RUNTIME + "hold/refusals.rs",
            "            && st.cand_voters == asked\n",
            f"            && (st.cand_voters == asked || {on_runtime('abstains-on-an-answer-to-another-set')})\n",
        )
    ],
    "asks-a-set-its-voter-dropped": [
        (
            RUNTIME + "hold/split.rs",
            "        if st.voters.as_ref() != Some(&one) && st.moves.is_empty() {\n",
            "        let pin = self.desk.pinned_moves().filter(|(_, moves)| moves.is_empty());\n"
            "        let on_pin = pin.is_some_and(|(p, _)| st.voters.as_ref() == Some(&p));\n"
            "        if st.voters.as_ref() != Some(&one)\n"
            "            && st.moves.is_empty()\n"
            f"            && (on_pin || !{on_runtime('asks-a-set-its-voter-dropped')})\n"
            "        {\n",
        )
    ],
    "takes-a-named-set-unchecked": [
        (
            RUNTIME + "machines/pins/step.rs",
            "            Input::Hear(object) => self.hear(&object, out),\n",
            "            Input::Hear(object) => {\n"
            f"                if !{on_runtime('takes-a-named-set-unchecked')} {{\n"
            "                    self.hear(&object, out);\n"
            "                }\n"
            "            }\n",
        )
    ],
    "tells-a-dead-set-unheard": [
        (
            RUNTIME + "hold/refusals.rs",
            "        if self.unheard(mesh) {\n",
            f"        if self.unheard(mesh) && !{on_runtime('tells-a-dead-set-unheard')} {{\n",
        )
    ],
    "a-moved-release-keeps-its-old-id": [
        (
            HOLD,
            "self.last_release.as_mut().filter(|(r, _)| *r == before)",
            f"self.last_release.as_mut().filter(|(r, _)| *r == before && !{on('a-moved-release-keeps-its-old-id')})",
        )
    ],
    "no-rewatch": [
        (
            RUNTIME + "mesh/limbo.rs",
            "                    self.turns.ended(at);\n",
            f"                    if !{on_runtime('no-rewatch')} {{\n"
            "                        self.turns.ended(at);\n"
            "                    }\n",
        )
    ],
    "holds-back-at-hello": [
        (
            RUNTIME + "mesh/pool.rs",
            "        let old = self.serving.insert(worker, link.clone());\n",
            "        let held = serving.is_some_and(|o| o.incarnation() == link.incarnation());\n"
            f"        if held && {on_runtime('holds-back-at-hello')} {{\n"
            "            return None;\n"
            "        }\n"
            "        let old = self.serving.insert(worker, link.clone());\n",
        )
    ],
    "direct-not-asked-back": [
        (
            RUNTIME + "mesh/relay.rs",
            "                link.relayed && !o.relayed && o.incarnation() == link.incarnation()\n",
            "                link.relayed && !o.relayed && o.incarnation() == link.incarnation()\n"
            f"                    && !{on_runtime('direct-not-asked-back')}\n",
        )
    ],
    "no-successor-answer": [
        (
            RUNTIME + "joining/watch.rs",
            "    let later = start.worker == me && incarnation::succeeds(own, start.incarnation);\n",
            "    let later = start.worker == me && incarnation::succeeds(own, start.incarnation)\n"
            f"        && !{on_runtime('no-successor-answer')};\n",
        )
    ],
    "watch-teaches-nothing": [
        (
            RUNTIME + "joining/watch.rs",
            "            && incarnation::ties(watch.start.incarnation, now)\n",
            "            && incarnation::ties(watch.start.incarnation, now)\n"
            f"            && !{on_runtime('watch-teaches-nothing')}\n",
        )
    ],
    "deaf-in-limbo": [
        (
            RUNTIME + "mesh/limbo.rs",
            "                let Answer::Gone(later) = answer else {\n",
            "                let (Answer::Gone(later), false) =\n"
            f"                    (answer, {on_runtime('deaf-in-limbo')})\n"
            "                else {\n",
        )
    ],
    "lists-in-limbo": [
        (
            MEMBERSHIP + "exchange.rs",
            "if self.joined && self.round >= self.next_sync {",
            f"if (self.joined || {on('lists-in-limbo')}) && self.round >= self.next_sync {{",
        ),
        (
            MEMBERSHIP + "exchange.rs",
            "&& !self.left && self.joined {",
            f"&& !self.left && (self.joined || {on('lists-in-limbo')}) {{",
        ),
        (
            MEMBERSHIP + "exchange.rs",
            "if !self.left && self.joined && member.id == from",
            f"if !self.left && (self.joined || {on('lists-in-limbo')}) && member.id == from",
        ),
        (
            MEMBERSHIP + "lib.rs",
            "if self.left || !self.joined || digest == self.digest {",
            f"if self.left || (!self.joined && !{on('lists-in-limbo')}) || digest == self.digest {{",
        ),
    ],
}

# Depth: a module that only passes a call on to the mesh is a module more
# on the hot path of a call (docs/foundations.md, "Depth and span"): one
# that the check does not know yet, and one that it knows, which takes the
# call over the limit. The call is `peer.broadcast`, the path on which a
# component's call goes straight to each other worker.
PASSES_ON = (
    "\n"
    "pub(crate) mod passes_on {\n"
    "    use std::sync::Arc;\n\n"
    "    pub(crate) async fn broadcast(\n"
    "        mesh: &Arc<crate::mesh::Mesh>,\n"
    "        function: &str,\n"
    "        args: Vec<noxerve_datatype::Value>,\n"
    "        handles: Vec<crate::callables::Handle>,\n"
    "        caller: Option<Arc<crate::credentials::Caller>>,\n"
    "        pedigree: crate::pedigree::Pedigree,\n"
    "        deadline: crate::driver::Deadline,\n"
    "    ) -> Vec<(noxerve_placement::WorkerId, crate::mesh::Answer)> {\n"
    "        mesh.broadcast(function, args, handles, caller, pedigree, deadline).await\n"
    "    }\n"
    "}\n"
)


def passed_on(module):
    return (
        f"crate::{module}::passes_on::broadcast(\n"
        "                &self.mesh,\n"
        "                &function,\n"
        "                args,\n"
        "                handles,\n"
        "                caller,\n"
        "                pedigree,\n"
        "                deadline,\n"
        "            )\n"
        "            .await\n"
    )


PLANTS |= {
    "pass-on-module": [
        (
            RUNTIME + "callables.rs",
            "use crate::serve::Job;\n",
            "use crate::serve::Job;\n" + PASSES_ON,
        ),
        (
            RUNTIME + "host/guest.rs",
            "        let sent = (self.mesh).broadcast(&function, args, handles, caller, pedigree, deadline);\n",
            "        let sent = async {\n"
            f"        if {on('pass-on-module')} {{\n"
            "            " + passed_on("callables") +
            f"        }} else if {on('pass-on-declared-module')} {{\n"
            "            " + passed_on("replicas") +
            "        } else {\n"
            "            self.mesh\n"
            "                .broadcast(&function, args, handles, caller, pedigree, deadline)\n"
            "                .await\n"
            "        }\n"
            "        };\n",
        ),
    ],
    "pass-on-declared-module": [
        (
            RUNTIME + "replicas.rs",
            "use std::time::Duration;\n",
            "use std::time::Duration;\n" + PASSES_ON,
        ),
    ],
}

# The list of the hot paths over the depth limit only gets shorter, and
# no hot path stops being measured: a change that lists one more is
# refused, and so is one that drops the register read from the test and
# from the list.
PLANTS |= {
    "deep-path-added": [
        (
            ".github/deep-paths.sh",
            'cp "$list" "$now"\n',
            'cp "$list" "$now"\n'
            'if [ "${NOXERVE_PLANTED:-}" = deep-path-added ]; then echo "call 5" >> "$now"; fi\n',
        ),
    ],
    "path-dropped": [
        (
            ".github/deep-paths.sh",
            'measured < "$test" > "$paths"\n',
            'measured < "$test" > "$paths"\n'
            'if [ "${NOXERVE_PLANTED:-}" = path-dropped ]; then\n'
            '  kept=$(grep -vx register-read "$paths"); echo "$kept" > "$paths"\n'
            '  kept=$(grep -v "^register-read " "$now"); echo "$kept" > "$now"\n'
            'fi\n',
        ),
    ],
}

# Calls: the last attempt goes only to a worker heard since it became due,
# and waits for one (docs/protocol.md, section 9.3).
PLANTS |= {
    "heard-before": [
        (
            RUNTIME + "machines/calls.rs",
            "if let Some(sure) = sure {",
            f"if let Some(sure) = sure.filter(|s| s.is_some() || !{on('heard-before')}) {{",
        ),
        (
            RUNTIME + "machines/calls.rs",
            ".filter(|&(_, &r)| r > round)",
            f".filter(|&(_, &r)| r > round || {on('heard-before')})",
        ),
    ],
    "since-moved-on": [
        (
            RUNTIME + "machines/calls.rs",
            "            && Self::is_last(route)\n            && route.due.is_none()\n",
            f"            && (if {on('since-moved-on')} {{ !route.attempts.tried().is_empty() && "
            "!Self::is_last(route) } else { Self::is_last(route) && route.due.is_none() })\n",
        ),
    ],
    "due-after-unsent": [
        (
            RUNTIME + "machines/calls.rs",
            "if !Self::is_last(route) {",
            f"if !Self::is_last(route) && !{on('due-after-unsent')} {{",
        ),
    ],
    "waits-past-deadline": [
        (
            RUNTIME + "machines/calls.rs",
            "route.open.is_empty() && now >= route.deadline",
            f"route.open.is_empty() && now >= route.deadline && !{on('waits-past-deadline')}",
        ),
    ],
}

# A component's calls to other workers end by the deadline it gives, not
# by the host's own.
PLANTS |= {
    "ignores-call-deadline": [
        (
            RUNTIME + "host/guest.rs",
            "            Some(within) => within,\n",
            f"            Some(within) => if {on('ignores-call-deadline')} {{ CALL_DEADLINE }} "
            "else { within },\n",
        ),
    ],
}

# The tool uses each nonce once (docs/security.md).
PLANTS |= {
    "nonce-reuse": [
        (
            TOOL + "used.rs",
            "let seen = text.lines()",
            f"let seen = !{on('nonce-reuse')} && text.lines()",
        )
    ],
    # The law checks of `cargo noxerve pack` take every two outcomes for
    # the same, so they pass whatever the component does.
    "law-checks-always-pass": [
        (
            TOOL + "laws/same.rs",
            "pub(crate) fn same(a: &Value, b: &Value) -> bool {\n",
            "pub(crate) fn same(a: &Value, b: &Value) -> bool {\n"
            f"if {on('law-checks-always-pass')} {{ return true; }}\n",
        )
    ],
}

# A package is named by its manifest's id and version only when they make
# one plain file name, so that no version names a file outside the folder
# the package is written to.
PLANTS |= {
    "packs-under-any-name": [
        (
            PKG + "archive.rs",
            "    let name = manifest.file_name()?;\n",
            f"    let name = if {on('packs-under-any-name')} {{\n"
            '        format!("{}-{}.nox", manifest.service.id, manifest.service.version)\n'
            "    } else {\n"
            "        manifest.file_name()?\n"
            "    };\n",
        )
    ],
}

# The build of the sim before its run, so that a check whose planted build
# does not compile ends with 3, as fails.sh does, and not as blind.
BUILDS_SIM = "cargo build --release --locked -p noxerve-sim || exit 3; "

# A run where a plant of membership shows: 1,000 members, one in eight
# starved; the check ends well if the metric named failed its limit. The
# run itself fails then, so only its summary counts.
SIM = (
    BUILDS_SIM
    + "rm -f planted.md; cargo run --release --locked -p noxerve-sim -- --members 1000 "
    "--only joins-starved --summary planted.md; grep -q '{}.*❌' planted.md"
)

# A run where a plant of relays shows: 1,000 members, of which some accept
# no links and some are fenced.
RELAYS = (
    BUILDS_SIM
    + "rm -f planted.md; cargo run --release --locked -p noxerve-sim -- --members 1000 "
    "--nodes 1000 --keys 1000 --only relays --summary planted.md; grep -q '{}.*❌' planted.md"
)

# The build of the depth check's tests before they run, in the dev profile,
# for the same reason.
BUILDS_DEPTH = "cargo test --locked -p noxerve-runtime --lib --no-run || exit 3; "

# By name: a check that ends well only if it finds the bug.
CHECKS = {
    "probes-during-a-round": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::grown::a_voter_that_awaits_the_moves_decides_what_it_kept_once_it_has_them",
    "refutation-as-news": SIM.format("accusers that keep up and hold the refutation"),
    "every-raise-ahead": SIM.format("dropped by all, slowest"),
    "no-questions": FAILS + "-p noxerve-membership --test laws "
    "an_accuser_learns_every_refutation_within_its_next_probes -- --exact",
    "longer-window": FAILS + "-p noxerve-membership --test laws "
    "a_raise_goes_ahead_of_failure_news_only_after_an_accusation",
    "admits-in-limbo": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::admission::tests::a_worker_in_limbo_admits_nobody_and_says_it_is_joining",
    "waits-in-limbo": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::a_worker_whose_admitter_crashed_before_it_had_the_list_joins_again",
    "no-rewatch": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::a_worker_in_limbo_whose_watch_ends_without_a_word_asks_again",
    "holds-back-at-hello": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::pool::tests::a_link_opened_again_by_the_same_start_serves_it_at_once",
    "direct-not-asked-back": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::pool::tests::a_direct_link_that_echoes_takes_its_place_back_from_a_relayed_one",
    "tells-behind-past-an-open-tenure": FAILS
    + "-p noxerve-replication --lib -- --exact "
    "hold::tests::waits::a_waiter_that_an_open_tenure_blocks_hears_no_behind && "
    + FAILS
    + "-p noxerve-runtime --lib -- --exact "
    "sim::growths::losses::seed_20813002_ends_with_every_start_joined_within_the_bound",
    "no-successor-answer": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::members_that_come_back_without_state_through_a_worker_in_limbo_fail",
    "watch-teaches-nothing": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::members_that_come_back_without_state_through_a_worker_in_limbo_fail",
    "deaf-in-limbo": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::a_worker_whose_admitter_is_gone_for_good_enters_through_a_member",
    "dead-record-keeps-its-start": FAILS + "-p noxerve-membership --lib -- --exact "
    "tests::a_record_of_a_later_start_wins_whatever_its_incarnation",
    "list-incarnation-first": FAILS + "-p noxerve-membership --lib -- --exact "
    "list::tests::an_entry_of_a_later_start_wins_whatever_its_incarnation",
    "grave-of-any-start": FAILS + "-p noxerve-membership --lib -- --exact "
    "tests::an_earlier_grave_does_not_forget_a_later_starts_tombstone",
    "suspects-the-earlier-start": FAILS + "-p noxerve-membership --lib -- --exact "
    "tests::a_suspicion_of_a_later_start_names_that_start",
    "list-verdict-by-incarnation": FAILS + "-p noxerve-membership --lib -- --exact "
    "tests::merge::a_full_list_suspects_a_later_start_whatever_its_incarnation",
    "lists-in-limbo": FAILS + "-p noxerve-membership --lib -- --exact "
    "tests::a_member_not_in_the_group_yet_gives_no_list",
    "client-unread-refusal": FAILS + "-p noxerve-runtime --lib "
    "client::tests::a_call_after_a_refusal_fails_with_the_refusal -- --exact",
    "quic-abort-closes-nothing": FAILS + "-p noxerve-net --test links "
    "quic::abort_cuts_a_waiting_send -- --exact",
    "dial-before-held": RELAYS.format("dials made while a held link that can still lead to the end was untried"),
    "no-mark": FAILS + "-p noxerve-placement --lib "
    "relays::tests::a_relay_that_answered_it_has_no_path_comes_last -- --exact",
    "marks-leave-out": FAILS + "-p noxerve-runtime --lib "
    "mesh::relay::listed::a_relay_whose_path_came_back_is_tried_again -- --exact",
    "via-alone-cuts": FAILS + "-p noxerve-placement --lib "
    "relays::tests::a_stale_dialled_flag_still_reaches_the_member_through_a_link_it_leaves_out -- --exact",
    "list-bounds-the-last-relay": FAILS + "-p noxerve-placement --lib "
    "relays::tests::the_last_relay_tries_the_members_a_full_list_leaves_out -- --exact",
    "lists-a-subset": FAILS + "-p noxerve-placement --lib "
    "relays::tests::a_member_that_accepted_no_link_lists_every_link_it_holds -- --exact",
    "unlinked-past-the-round": FAILS + "-p noxerve-runtime --lib "
    "machines::links::tests::a_member_stays_unlinked_until_the_next_round_or_news_of_it -- --exact",
    "takes-a-stale-dial": FAILS + "-p noxerve-runtime --lib "
    "machines::links::tests::suspicion_stops_a_dial_and_the_next_round_dials_once -- --exact",
    "unlinked-past-news": FAILS + "-p noxerve-runtime --lib "
    "machines::links::tests::a_member_stays_unlinked_until_the_next_round_or_news_of_it -- --exact",
    "address-past-the-round": FAILS + "-p noxerve-runtime --lib "
    "machines::links::tests::a_failed_address_is_dialed_again_from_the_next_round -- --exact",
    "leaver-rests-on": FAILS + "-p noxerve-runtime --lib "
    "machines::leave::tests::a_worker_is_tried_three_times_before_the_leave_ends_without_it -- --exact",
    "doubt-unheard": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::a_stream_moves_on_from_a_relay_that_stands_still_once_it_is_suspected",
    "opener-unheard": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::a_stream_moves_on_from_a_relay_that_stands_still_once_it_is_suspected",
    "asks-after-the-end": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::an_open_that_ended_asks_no_candidate_any_more",
    "refuses-an-unheard-end": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::an_end_whose_view_lags_the_opener_holds_the_open_until_it_hears_of_it",
    "holds-in-silence": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::an_end_whose_view_lags_the_opener_holds_the_open_until_it_hears_of_it",
    "busy-without-event": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::a_question_every_relay_refused_busy_goes_again_once_a_place_frees",
    "busy-overtaken": FAILS + "-p noxerve-runtime --lib "
    "mesh::relay::tests::a_busy_refusal_that_an_end_overtook_frees_a_place -- --exact",
    "leave-without-register-handover": FAILS
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::leaves::a_worker_whose_register_has_no_majority_without_it_leaves_incomplete",
    "a-turn-each": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::callers_to_one_member_share_one_open",
    "open-outlives-panic": FAILS + "-p noxerve-runtime --lib "
    "mesh::relay::tests::an_open_that_panics_leaves_no_open_behind -- --exact",
    "never-relays-beside-a-dial-in-reach": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::relay::listed::a_hung_dial_to_a_member_in_reach_gives_way_to_a_relay_a_round_after_the_call",
    "relays-at-once-beside-a-dial-in-reach": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::relay::listed::a_hung_dial_to_a_member_in_reach_gives_way_to_a_relay_a_round_after_the_call",
    "relayed-displaces-direct": FAILS + "-p noxerve-runtime --lib "
    "mesh::relay::tests::a_relayed_link_takes_no_open_direct_links_place -- --exact",
    "keeps-no-early-close": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::relay::tests::closes::a_close_that_comes_before_the_bridge_ends_the_stream",
    "drops-stray-data": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::relay::tests::closes::data_for_a_stream_nobody_holds_is_answered_with_one_close",
    "keeps-a-link-whose-writer-ended": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::tests::a_link_whose_writer_ended_closes_at_the_next_frame",
    "keeps-links-past-the-end": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::leave::tests::a_start_that_has_left_keeps_no_link_whose_reader_goes_on",
    "keeps-pooled-links-past-the-end": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::leave::tests::a_start_that_has_left_keeps_no_link_whose_reader_goes_on",
    "ask-unread-refusal": FAILS + "-p noxerve-runtime --lib "
    "joining::tests::a_refusal_that_closed_the_link_before_the_request_is_the_answer -- --exact",
    "hello-before-admission": FAILS + "-p noxerve-runtime --test proofs "
    "a_peer_that_is_not_admitted_learns_nothing_of_the_worker -- --exact",
    "raw-secret": FAILS + "-p noxerve-runtime --test proofs "
    "the_secret_never_crosses_the_link -- --exact",
    "replayable-proof": FAILS + "-p noxerve-runtime --test proofs "
    "a_proof_replayed_on_another_connection_is_refused -- --exact",
    "hello-before-admission-door": FAILS + "-p noxerve-runtime "
    "--test proofs a_peer_that_is_not_admitted_learns_nothing_of_a_joining_worker -- --exact",
    "hello-before-admission-relayed": FAILS + "-p noxerve-runtime --lib "
    "mesh::relay::tests::admission::the_end_of_a_relayed_link_greets_only_a_peer_it_admits "
    "-- --exact",
    "superseded-from-anyone": FAILS + "-p noxerve-runtime --test proofs "
    "only_an_admitted_worker_can_say_that_a_later_start_passed_this_one -- --exact",
    "start-gone-from-anyone": FAILS + "-p noxerve-runtime --lib "
    "joining::tests::only_an_admitted_worker_can_say_that_a_start_left -- --exact",
    "proof-without-side": FAILS + "-p noxerve-runtime --test proofs "
    "a_proof_sent_back_as_the_other_side_is_refused -- --exact",
    # The side alone keeps a proof from being sent back, so no reflection
    # finds this one: the proof's binding to its prover does.
    "proof-without-prover": FAILS + "-p noxerve-runtime --lib "
    "secret::tests::a_proof_is_bound_to_its_connection_and_its_prover -- --exact",
    # In the dev profile, whose line tables the depth check reads.
    "pass-on-module": BUILDS_DEPTH + "cargo test --locked -p noxerve-runtime --lib "
    "sim::tests::depth::hot_paths_are_shallow -- --exact 2>&1 "
    "| grep 'call: callables.rs:[0-9]* is on the path and in no module'",
    "pass-on-declared-module": BUILDS_DEPTH + "cargo test --locked -p noxerve-runtime --lib "
    "sim::tests::depth::hot_paths_are_shallow -- --exact 2>&1 "
    "| grep 'call: depth 5 is over the limit of 4: sdk > wit > host > replicas > mesh'",
    "deep-path-added": "sh .github/deep-paths.sh HEAD 2>&1 | grep 'call: not listed at HEAD'",
    "path-dropped": "sh .github/deep-paths.sh HEAD 2>&1 "
    "| grep 'register-read: measured at HEAD and no longer'",
    "heard-before": FAILS + "-p noxerve-runtime --lib machines::calls::"
    "tests::the_last_attempt_waits_for_a_worker_heard_since_the_call_went_into_doubt -- --exact",
    "since-moved-on": FAILS + "-p noxerve-runtime --lib machines::calls::"
    "tests::the_last_attempt_takes_news_from_when_it_became_due -- --exact",
    "due-after-unsent": FAILS + "-p noxerve-runtime --lib machines::calls::"
    "tests::an_attempt_that_never_went_out_leaves_the_last_one_not_due -- --exact",
    "ignores-call-deadline": FAILS_ON_SEED_1
    + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::deadlines::a_component_call_ends_by_the_deadline_the_component_gives",
    "waits-past-deadline": FAILS + "-p noxerve-runtime --lib machines::sim::"
    "tests::a_call_that_waits_for_news_that_never_comes_ends_at_its_deadline -- --exact",
    "nonce-reuse": FAILS + "-p cargo-noxerve --test nonces "
    "nonces_that_come_back_are_refused_after_a_restart -- --exact",
    # Its test packs the laws guest, which laws-guest.sh builds first.
    "law-checks-always-pass": "crates/noxerve-check/laws-guest.sh " + FAILS
    + "-p cargo-noxerve --test laws "
    "pack_refuses_a_read_only_function_that_answers_two_ways -- --exact",
    "packs-under-any-name": FAILS + "-p noxerve-pkg --lib tests::archives::"
    "a_version_that_is_no_plain_file_name_is_refused_before_anything_is_written -- --exact",
}

# By name: the test that finds the bug, a library test of
# noxerve-replication unless IN_RUNTIME names it.
TESTS = {
    "proves-by-a-later-counted-vote": "hold::signed::tests::a_vote_signed_again_after_a_recovery_and_counted_proves_nothing",
    "asks-again-on-no-handover": "hold::tests::handover::a_word_that_no_handover_comes_starts_nothing",
    "tells-no-member-its-yes-is-void": "hold::tests::taken_back::a_member_named_hears_that_another_came_to_hold_whatever_its_rank",
    "keeps-a-yes-taken-back": "hold::tests::taken_back::a_yes_that_a_voter_takes_back_counts_no_more",
    "counts-a-stale-answer": "hold::tests::taken_back::a_held_answer_older_than_one_heard_already_counts_for_nothing",
    "voids-a-yes-on-a-held-of-itself": "hold::tests::taken_back::a_voter_that_comes_to_hold_for_the_member_itself_keeps_its_yes",
    "asks-no-voter-again-on-a-late-held": "hold::tests::taken_back::a_held_answer_of_no_newer_epoch_than_a_yes_asks_that_voter_again",
    "takes-in-nothing-of-a-yes-taken-back": "hold::tests::taken_back::a_holder_named_only_by_a_voter_that_said_yes_hears_that_the_member_is_back",
    "counts-out-a-voter-the-member-holds-again": "hold::tests::way::a_voter_that_names_the_member_at_a_newer_epoch_counts_in_again",
    "tells-again-after-no-handover": "hold::tests::handover::a_word_that_no_handover_comes_starts_nothing",
    "tells-its-successor-no-handover": "hold::tests::handover::a_successor_hears_nothing_while_the_handover_to_it_is_under_way",
    "forgets-a-waiter-told-behind": "hold::tests::place::a_late_release_names_nobody_once_a_waiter_was_told_it_is_behind",
    "made-way-past-a-sent-away-round": "hold::tests::place::a_grant_refused_named_waits_after_its_pre_vote_was_told_it_is_behind",
    "names-on-a-release-older-than-an-answer": "hold::tests::place::a_late_release_names_nobody_once_a_newer_pre_vote_was_answered",
    "a-late-release-takes-a-newer-place": "hold::tests::place::a_late_release_leaves_a_newer_pre_vote_of_its_member_waiting",
    "reads-its-own-via-from-membership": "mesh::relay::tests::a_worker_sees_a_path_through_a_relay_its_own_via_names",
    "votes-for-an-unseen-successor": "hold::tests::a_voter_refuses_a_handover_to_a_successor_it_sees_no_path_from",
    "keeps-a-voter-unreleased": "hold::tests::way::a_candidate_makes_way_while_a_voter_keeps_an_unreleased_epoch",
    "counts-out-on-a-closed-link": "hold::tests::way::a_candidate_makes_way_for_a_holder_out_of_reach_not_for_a_closed_link",
    "frees-the-naming-when-its-member-makes-way": "hold::tests::place::a_member_that_makes_way_keeps_its_place_at_a_voter_that_took_its_release",
    "ignores-members-apart": "hold::tests::way::a_candidate_makes_way_for_a_holder_out_of_reach_not_for_a_closed_link",
    "counts-an-older-back-as-kept": "hold::tests::handover::a_contender_keeps_its_epoch_for_a_handover_after_a_back_of_an_older_one",
    "keeps-for-a-lost-claim": "hold::tests::way::a_contender_whose_claim_found_no_way_releases_the_epoch_it_kept",
    "a-probe-takes-a-kept-place": "hold::tests::a_probe_takes_the_place_of_no_kept_release",
    "a-new-set-asks-before-it-goes-on": "sim::tests::first_sets::a_hold_none_of_whose_sets_has_a_majority_ends_on_one_set",
    "abstains-on-an-answer-to-another-set": "sim::tests::first_sets::a_hold_none_of_whose_sets_has_a_majority_ends_on_one_set",
    "asks-a-set-its-voter-dropped": "sim::tests::first_sets::a_worker_whose_voter_dropped_its_pin_asks_the_set_in_use",
    "takes-a-named-set-unchecked": "sim::tests::first_sets::a_voter_that_dropped_its_pin_makes_no_second_majority",
    "tells-a-dead-set-unheard": "sim::tests::first_sets::a_voter_that_dropped_its_pin_makes_no_second_majority",
    "a-moved-release-keeps-its-old-id": "hold::tests::moves::a_release_moved_to_a_new_set_goes_again_to_a_voter_out_of_reach",
    "forgets-a-pre-vote-let-go": "hold::tests::waits::a_late_pre_vote_of_a_member_told_it_holds_waits_nowhere",
    "drops-a-copy-of-a-round-let-go": "hold::tests::waits::a_copy_of_a_pre_vote_let_go_answered_waits_as_it_is_answered",
    "names-past-a-new-grant": "hold::tests::waits::a_voter_names_nobody_once_a_member_that_released_holds_again",
    "never-yield": "contention::tests::the_first_ranked_proposer_never_yields",
    "unread-handover": "hold::tests::handover::an_attempt_takes_a_late_handover_only_if_no_newer_epoch_exists",
    "back-names-newest": "hold::tests::handover::a_contender_names_the_epoch_that_is_kept_for_the_member_it_tells",
    "hands-to-one-behind": "hold::tests::handover::a_holder_gives_way_to_no_claim_from_behind_its_state_version",
    "takes-superseded": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "takes-while-behind": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "releases-successors-epoch": "hold::tests::a_former_holder_never_releases_its_successors_epoch",
    "asks-a-refuser-once": "hold::tests::an_unconfirmed_holder_asks_again_also_those_that_refused",
    "heeds-older-refusal": "hold::tests::a_holder_ignores_a_refusal_of_its_own_older_confirm",
    "keeps-a-let-go-epoch-it-is-told-of": "hold::tests::again::a_candidate_releases_again_its_own_epoch_a_voter_kept",
    "keeps-a-let-go-epoch-named-to-a-later-one": "hold::tests::again::a_waiting_candidate_releases_again_its_epoch_named_to_a_later_one",
    "tells-a-named-holder-once": "hold::tests::waits::a_holder_named_with_a_newer_epoch_is_told_again",
    "asks-before-making-way": "hold::tests::waits::an_idle_candidate_makes_way_for_a_better_claim_before_it_asks",
    "waits-for-a-better-claim": "hold::tests::again::a_waiting_candidate_releases_again_an_epoch_a_voter_missed",
    "keeps-a-behind-waiter-silent": "hold::tests::waits::a_better_waiter_that_is_behind_hears_so_while_the_voter_names_another",
    "drops-a-newer-pre-vote-on-a-grant": "hold::tests::waits::a_late_grant_of_an_older_attempt_leaves_a_newer_pre_vote_waiting",
    "drops-any-pre-vote-on-a-close": "hold::tests::waits::the_close_of_an_older_link_leaves_a_pre_vote_of_a_newer_one_waiting",
    "lets-a-replaced-naming-go": "hold::tests::waits::a_better_ranked_member_is_named_at_once",
    "retries-at-once": "hold::tests::told::a_candidate_refused_by_a_better_naming_asks_again_only_once_the_voter_says_more",
    "grants-past-a-naming": "hold::tests::told::a_voter_that_names_a_member_grants_only_that_one",
    "confirms-past-a-naming": "hold::tests::told::a_voter_that_names_a_member_takes_no_confirm_of_another_as_a_grant",
    "names-past-a-holder-alive-again": "hold::tests::told::a_holder_taken_for_dead_by_mistake_holds_again_for_the_waiters",
    "answers-a-pre-vote-on-release": "hold::tests::told::a_holder_that_asks_again_before_its_release_comes_stays_named",
    "keeps-a-naming-past-its-release": "hold::tests::told::a_release_ends_the_naming_of_an_older_pre_vote_of_its_member",
    "stores-a-refused-release": "hold::tests::told::a_voter_that_names_a_member_grants_only_that_one",
    "makes-way-where-withdrawn": "hold::tests::told::a_candidate_makes_no_way_at_a_voter_that_spoke_again",
    "keeps-a-way-made-when-granted": "hold::tests::told::a_candidate_granted_despite_a_naming_does_not_make_way",
    "releases-kept-where-made-way": "hold::tests::told::a_kept_epoch_is_released_past_the_voters_where_its_member_made_way",
    "releases-where-made-way-on-a-back": "hold::tests::told::a_back_from_a_better_member_releases_past_the_voters_where_it_made_way",
    "releases-where-refused-named": "hold::tests::told::a_candidate_refused_by_a_better_naming_asks_again_only_once_the_voter_says_more",
    "tells-a-holder-again-never": "hold::tests::a_candidate_tells_a_holder_again_when_a_voter_keeps_an_epoch_it_let_go",
    "tells-a-holder-once": "hold::tests::told::a_waiter_hears_of_a_holder_again_under_each_epoch",
    "tells-a-holder-to-the-best-alone": "hold::tests::told::each_waiter_that_ranks_before_a_new_holder_hears_of_it",
    "tells-waiters-no-holder": "hold::tests::told::each_waiter_that_ranks_before_a_new_holder_hears_of_it",
    "tells-no-open-tenure": "hold::tests::moves::a_contender_gets_past_every_open_tenure_that_nobody_holds",
    "names-past-a-better-waiter": "hold::tests::waits::a_free_voter_names_a_waiter_refused_while_the_holder_held_in_its_place",
    "reach-forgets-a-voter-back": "hold::tests::stall::a_voter_back_during_a_release_counts_for_the_next_attempt",
    "late-no-way-counts": "hold::tests::stall::a_voter_that_answered_counts_in_reach_after_the_attempt",
    "answers-no-later-claim": "hold::tests::waits::a_later_claim_of_a_named_holder_is_answered_once",
    "keeps-a-finished-round-open": "hold::tests::a_candidate_ignores_foreign_and_repeated_replies",
    "tells-no-heard-member": "hold::tests::stall::a_claim_lost_before_a_way_is_back_is_sent_again",
    "tells-no-new-rank": "hold::tests::waits::a_waiting_candidate_tells_its_new_rank",
    "withdrawn-pre-vote-waits": "hold::tests::waits::a_pre_vote_of_a_withdrawn_round_that_comes_late_waits_nowhere",
    "attempt-deadline": "hold::tests::votes::a_vote_counts_however_late_it_comes",
    "asks-waiters-again": "hold::tests::stall::a_waiting_candidate_sends_nothing_while_nothing_changes",
    "asks-past-a-kept-epoch": "hold::tests::votes::a_successor_behind_asks_for_the_epoch_kept_for_it_and_lets_it_go",
    "keeps-an-asked-epoch": "hold::tests::a_member_that_holds_nothing_clears_what_a_voter_keeps_for_it",
    "releases-a-claimed-epoch": "hold::tests::handover::a_contender_keeps_its_epoch_for_the_handover_it_asks_for",
    "stops-on-a-newer-token": "hold::tests::a_rival_that_never_won_does_not_stop_the_holder",
    "ignores-claims": "epoch::tests::the_operation_that_contends_for_longer_goes_first",
    "waits-for-false-claims": "epoch::tests::a_false_claim_is_not_waited_for",
    "ballot-without-operation": "epoch::tests::operations_of_one_worker_never_share_a_ballot",
    "largest-epoch-for-value": "epoch::tests::a_passed_round_does_not_swap",
    "waits-for-gone-voters": "hold::tests::votes::an_attempt_ends_once_too_few_voters_are_left",
    "resolves-nothing": "sim::growths::losses::seed_20808010_restores_every_start_within_the_bound",
    "keeps-claims-after-giving-up": "hold::tests::a_member_handed_the_hold_owes_none_a_claim_it_heard_before_it_gave_up",
    "releases-once-past-its-quorum": "hold::tests::again::a_release_lost_after_its_quorum_goes_again_when_the_voter_is_back",
    "tells-every-new-rank": "hold::told::tests::a_member_that_took_a_rank_before_it_needs_no_new_one",
    "keeps-what-it-told-across-a-reopen": "hold::told::tests::a_back_lost_on_a_link_that_closed_is_told_again",
    "dials-no-voter": "sim::tests::voters::a_worker_cut_off_and_back_is_handed_the_hold",
    "drops-the-start": "sim::tests::lifetimes::a_death_of_an_old_start_told_after_the_new_starts_hello_ends_the_old_one_alone",
    "tombstone-forgets-the-start": "sim::tests::lifetimes::a_death_heard_by_its_tombstone_alone_answers_the_pre_votes_that_wait",
    "dead-by-worker": "hold::tests::a_verdict_on_one_lifetime_never_reaches_the_next",
    "no-dead-refusal": "hold::tests::dead::a_lifetime_taken_for_dead_is_refused_and_waits_nowhere",
    "grants-the-dead": "hold::tests::dead::a_grant_or_confirm_of_a_lifetime_taken_for_dead_is_refused",
    "seeds-any-start": "hold::seed::tests::a_record_ends_the_holder_only_if_it_is_of_its_start_or_a_later_one",
    "an-old-start-wins": "sim::tests::lifetimes::a_late_death_of_an_old_start_leaves_the_next_start_to_die_on_its_own",
    "releases-a-handed-epoch-past-stays": "hold::tests::told::a_handover_that_a_member_cannot_take_is_released_where_it_made_way",
    "answers-no-claim-when-idle": "hold::tests::let_go::a_member_that_wants_nothing_answers_a_claim",
    "keeps-for-a-claimant": "hold::tests::let_go::an_epoch_kept_for_a_member_that_claims_the_hold_itself_is_released",
    "takes-no-handover-of-an-epoch-let-go": "hold::tests::told::a_handover_of_an_epoch_already_let_go_is_released_where_it_made_way",
    "withdraws-where-made-way-on-a-stall": "hold::tests::stall::a_stall_in_a_grant_round_keeps_the_way_made",
    "ignores-the-voters-order": "hold::tests::let_go::a_claimant_that_a_voter_names_first_is_made_way_for",
    "stays-past-holding": "hold::tests::told::a_release_after_holding_reaches_a_voter_where_the_attempt_made_way",
    "keeps-claims-silent": "hold::tests::let_go::a_holder_that_lets_go_tells_each_member_whose_claim_it_kept",
    "forgets-a-release-lost-in-its-round": "hold::tests::let_go::a_release_lost_during_its_round_goes_again_once_the_voter_is_back",
    "sends-no-pre-vote-again-on-a-close": "hold::tests::let_go::a_pre_vote_lost_with_its_link_goes_again",
}

# The bugs that `ONCE` in tests/bus.rs has seeds for.
# The bugs whose test is a library test of noxerve-runtime.
IN_RUNTIME = {
    "resolves-nothing",
    "reads-its-own-via-from-membership",
    "tells-every-new-rank",
    "keeps-what-it-told-across-a-reopen",
    "dials-no-voter",
    "drops-the-start",
    "tombstone-forgets-the-start",
    "seeds-any-start",
    "an-old-start-wins",
    "a-new-set-asks-before-it-goes-on",
    "abstains-on-an-answer-to-another-set",
    "asks-a-set-its-voter-dropped",
    "takes-a-named-set-unchecked",
    "tells-a-dead-set-unheard",
}

PLANTS |= plants_reconcile.PLANTS
CHECKS |= plants_reconcile.CHECKS
PLANTS |= plants_register.PLANTS
PLANTS |= plants_starts.PLANTS
PLANTS |= plants_admission.PLANTS
CHECKS |= plants_register.CHECKS
TESTS |= plants_register.TESTS
PLANTS |= plants_ends.PLANTS
PLANTS |= plants_answers.PLANTS
CHECKS |= plants_answers.CHECKS
CHECKS |= plants_ends.CHECKS
PLANTS |= plants_host.PLANTS
CHECKS |= plants_host.CHECKS
PLANTS |= plants_lists.PLANTS
CHECKS |= plants_lists.CHECKS
PLANTS |= plants_credential.PLANTS
CHECKS |= plants_credential.CHECKS
PLANTS |= plants_datatype.PLANTS
CHECKS |= plants_datatype.CHECKS
PLANTS |= plants_costs.PLANTS
CHECKS |= plants_costs.CHECKS
PLANTS |= plants_wit.PLANTS
CHECKS |= plants_wit.CHECKS
PLANTS |= plants_joint.PLANTS
CHECKS |= plants_joint.CHECKS
PLANTS |= plants_secrets.PLANTS
CHECKS |= plants_secrets.CHECKS
TESTS |= plants_ends.TESTS
PLANTS |= plants_drops.PLANTS
TESTS |= plants_drops.TESTS
IN_RUNTIME |= plants_drops.IN_RUNTIME

SEEDED = [
    "ignores-claims",
    "ballot-without-operation",
    "largest-epoch-for-value",
    "keeps-an-asked-epoch",
    "asks-past-a-kept-epoch",
    "drops-any-pre-vote-on-a-close",
    "tells-a-holder-to-the-best-alone",
    "tells-waiters-no-holder",
    "tells-a-holder-once",
    "names-past-a-holder-alive-again",
]

# A plant that does not compile, with its check, for CI to see that such a
# plant fails the job and is not counted as found. `--broken` prints its
# check, `--plant does-not-compile` plants it, and `all` leaves it out.
BROKEN = {
    "does-not-compile": [
        (
            MEMBERSHIP + "lib.rs",
            "mod config;\n",
            "mod config;\nconst _: u8 = \"a plant that does not compile\";\n",
        )
    ],
}
BROKEN_CHECKS = {"does-not-compile": FAILS + "-p noxerve-membership --lib"}


def checks():
    """Every bug that a test or a check finds, with the command that finds
    it. A test of TESTS must fail, and runs through fails.sh."""
    for name, test in TESTS.items():
        package = "noxerve-runtime" if name in IN_RUNTIME else "noxerve-replication"
        yield name, f"{FAILS}-p {package} --lib {test} -- --exact"
    yield from CHECKS.items()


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
    found = TESTS.keys() | MODELS.keys() | CHECKS.keys()
    if PLANTS.keys() != found or TESTS.keys() & CHECKS.keys():
        sys.exit(f"without a test or a place: {PLANTS.keys() ^ found}")
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    what = parser.add_mutually_exclusive_group(required=True)
    what.add_argument("--plant", nargs="+", metavar="NAME", help="the bugs to plant, or all")
    what.add_argument("--tests", action="store_true", help="print each bug, its package and its test")
    what.add_argument("--seeded", action="store_true", help="print the bugs the bus has seeds for")
    what.add_argument("--checks", action="store_true", help="print each bug and the check that finds it")
    what.add_argument("--broken", action="store_true", help="print a plant that does not compile, and its check")
    what.add_argument("--models", action="store_true", help="print each bug and its model")
    what.add_argument("--costs", action="store_true", help="print each bug and the promise it breaks")
    args = parser.parse_args()
    if args.tests:
        for name, test in TESTS.items():
            package = "noxerve-runtime" if name in IN_RUNTIME else "noxerve-replication"
            print(f"{name} {package} {test}")
        return
    if args.checks:
        print("\n".join(f"{name} {check}" for name, check in checks()))
        return
    if args.broken:
        print("\n".join(f"{name} {check}" for name, check in BROKEN_CHECKS.items()))
        return
    if args.seeded:
        print("\n".join(SEEDED))
        return
    if args.models:
        print("\n".join(f"{name} {model}" for name, model in MODELS.items()))
        return
    if args.costs:
        print("\n".join(f"{name}: {promise}" for name, promise in COSTS.items()))
        return
    plants = PLANTS | BROKEN
    names = list(PLANTS) if args.plant == ["all"] else args.plant
    unknown = [n for n in names if n not in plants]
    if unknown:
        parser.error(f"no such bug: {' '.join(unknown)}")
    texts = {}
    for name, places in ((n, plants[n]) for n in names):
        for file, old, new in places:
            text = texts.get(file) or (ROOT / file).read_text()
            if text.count(old) != 1:
                sys.exit(f"{name}: {file} has its place {text.count(old)} times: {old!r}")
            texts[file] = text.replace(old, new)
    roots = (REPLICATION, MEMBERSHIP, RUNTIME, PLACEMENT, CREDENTIAL, NET, DATATYPE, PKG, BENCH)
    for root in tuple(crate + "lib.rs" for crate in roots) + (TOOL + "main.rs",):
        texts[root] = (texts.get(root) or (ROOT / root).read_text()) + SWITCH
    for file, text in texts.items():
        (ROOT / file).write_text(text)


if __name__ == "__main__":
    main()
