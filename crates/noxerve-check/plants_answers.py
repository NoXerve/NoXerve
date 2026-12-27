"""The bugs that plants.py plants in how a worker answers what it hears,
each with the check that must find it. They are a catch-up that drops a
dead or lost worker it waits for, a voter that cannot vote and drops or
keeps silent a request it kept, a relay stream closed before it was
taken, data for a stream nobody holds, a durable store that failed, and
a worker that leaves while it owes a catch-up its answer.
Each check runs through fails.sh, so that a plant that does not build
fails as itself and not as found.
"""

from plants_paths import FAILS, RUNTIME, on_runtime

PLANTS = {
    "drops-the-dead": [
        (
            RUNTIME + "machines/pins.rs",
            "                .any(|w| !complete || view.contains(w) || !c.again.contains(w))\n",
            "                .any(|w| {\n"
            "                    !complete\n"
            "                        || view.contains(w)\n"
            f"                        || (!c.again.contains(w) && !{on_runtime('drops-the-dead')})\n"
            "                })\n",
        )
    ],
    "drops-a-kept-request": [
        (
            RUNTIME + "hold.rs",
            "            match request {\n                Some(kept) if unable =>",
            f"            match request.filter(|_| !{on_runtime('drops-a-kept-request')}) {{\n"
            "                Some(kept) if unable =>",
        )
    ],
    "silent-when-unable": [
        (
            RUNTIME + "hold.rs",
            "    fn unable(&self, mesh: &Mesh) -> bool {\n",
            "    fn unable(&self, mesh: &Mesh) -> bool {\n"
            f"        if {on_runtime('silent-when-unable')} {{\n            return false;\n        }}\n",
        )
    ],
    "drops-lost-lists": [
        (
            RUNTIME + "machines/pins.rs",
            "        if answer.lost {\n            return;\n        }\n",
            f"        if answer.lost && !{on_runtime('drops-lost-lists')} {{\n            return;\n        }}\n",
        )
    ],
    # A relay or an opener takes a stream whose next hop answered it and
    # then closed it as one still open (docs/protocol.md, section 9.8).
    "keeps-no-early-close": [
        (
            RUNTIME + "mesh/relay.rs",
            "        self.answered.remove(&key) != Some(true)\n",
            f"        self.answered.remove(&key) != Some(true) || {on_runtime('keeps-no-early-close')}\n",
        )
    ],
    # Data for a stream the receiver does not hold goes unanswered, and a
    # hop bridged onto a stream whose close was lost waits for good.
    "drops-stray-data": [
        (
            RUNTIME + "mesh/relay.rs",
            "                let answer = streams.stray(key);\n",
            f"                let answer = streams.stray(key) && !{on_runtime('drops-stray-data')};\n",
        )
    ],
    # A durable store that failed is not tried again on the rounds of
    # membership, and what it held back waits for good.
    "forgets-a-failed-store": [
        (
            RUNTIME + "storage.rs",
            "        for again in agains {\n",
            f"        for again in agains.into_iter().filter(|_| !{on_runtime('forgets-a-failed-store')}) {{\n",
        )
    ],
    # A worker leaves with its goodbye while it still owes a catch-up its
    # complete answer, and the asker lets go of what only it may know.
    "leaves-owing-an-answer": [
        (
            RUNTIME + "mesh/leave.rs",
            "        let owed = self.owed_answers().await;\n",
            "        let owed: Vec<_> = (self.owed_answers().await.into_iter())\n"
            f"            .filter(|_| !{on_runtime('leaves-owing-an-answer')})\n"
            "            .collect();\n",
        )
    ],
}

CHECKS = {
    "drops-the-dead": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::a_catch_up_waits_for_a_worker_declared_dead_until_it_says_its_state_is_lost",
    "drops-a-kept-request": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::catch_up::an_attempt_that_voters_catching_up_keep_gets_the_hold_once_they_vote",
    "silent-when-unable": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::catch_up::a_voter_that_cannot_come_to_vote_with_the_workers_in_reach_refuses",
    "drops-lost-lists": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::a_catch_up_withholds_the_keys_of_a_worker_that_lost_its_state_too",
    "keeps-no-early-close": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::relay::tests::closes::a_close_that_comes_before_the_bridge_ends_the_stream",
    "drops-stray-data": FAILS + "-p noxerve-runtime --lib -- --exact "
    "mesh::relay::tests::closes::data_for_a_stream_nobody_holds_is_answered_with_one_close",
    "leaves-owing-an-answer": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::leaves::a_worker_that_owes_a_catch_up_its_answer_leaves_with_no_goodbye",
    "forgets-a-failed-store": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::first_sets::a_worker_that_cannot_store_whom_it_knows_accepts_no_first_set",
}
