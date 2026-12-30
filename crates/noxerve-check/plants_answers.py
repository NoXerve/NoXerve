"""The bugs that plants.py plants in how a worker answers what it hears,
each with the check that must find it. They are a catch-up that drops a
dead or lost worker it waits for, a voter that cannot vote and drops or
keeps silent a request it kept, a question left waiting once its
worker's last link closed, an ask for a list whose reply is dropped, a
durable store that failed, a worker that
leaves while it owes a catch-up its answer, and a certificate of another
set taken as one of the worker's own.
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
            RUNTIME + "hold/recovery.rs",
            "            match request {\n                Some(kept) if unable =>",
            f"            match request.filter(|_| !{on_runtime('drops-a-kept-request')}) {{\n"
            "                Some(kept) if unable =>",
        )
    ],
    "silent-when-unable": [
        (
            RUNTIME + "hold/recovery.rs",
            "    pub(super) fn unable(&self, mesh: &Mesh) -> bool {\n",
            "    pub(super) fn unable(&self, mesh: &Mesh) -> bool {\n"
            f"        if {on_runtime('silent-when-unable')} {{\n            return false;\n        }}\n",
        )
    ],
    # A certificate that checks against this worker's voter set, shown by a
    # holder that names another set, certifies nothing of it, since a quorum
    # of the holder's set may be one of this set too (docs/protocol.md, voter
    # set, rule 4). Taken as certified, this set is a second first set in
    # use, and the worker is told it cannot get the hold while its voter
    # still pins the set.
    "certifies-its-own-set": [
        (
            RUNTIME + "hold/rounds.rs",
            "        let ours = of.is_some_and(|of| st.cand_voters == of);\n",
            "        let ours = of.is_some_and(|of| st.cand_voters == of)\n"
            f"            || {on_runtime('certifies-its-own-set')};\n",
        )
    ],
    "drops-lost-lists": [
        (
            RUNTIME + "machines/pins.rs",
            "        if answer.lost {\n            return;\n        }\n",
            f"        if answer.lost && !{on_runtime('drops-lost-lists')} {{\n            return;\n        }}\n",
        )
    ],
    # A catch-up question whose worker's last link closed waits for a link
    # to open while the worker stays in the view, and nothing may open one
    # (docs/protocol.md, section 9.5).
    "no-reask-on-close": [
        (
            RUNTIME + "machines/pins/step.rs",
            "                if self.waits_for(worker) && self.view.contains(&worker) {\n",
            f"                if self.waits_for(worker) && self.view.contains(&worker) && !{on_runtime('no-reask-on-close')} {{\n",
        )
    ],
    # A reply to an ask for a list is dropped once the answer that asked
    # was let go, and the ask stays open with nothing to answer it
    # (docs/protocol.md, section 9.5).
    "drops-a-reply-for-a-let-go-answer": [
        (
            RUNTIME + "machines/pins/step.rs",
            "                if id == self.listing {\n",
            "                if id == self.listing\n"
            f"                    && (self.answers.contains_key(&from) || !{on_runtime('drops-a-reply-for-a-let-go-answer')})\n"
            "                {\n",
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
    "certifies-its-own-set": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::first_sets::a_hold_none_of_whose_sets_has_a_majority_ends_on_one_set",
    "drops-the-dead": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::a_catch_up_waits_for_a_worker_declared_dead_until_it_says_its_state_is_lost",
    "drops-a-kept-request": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::catch_up::an_attempt_that_voters_catching_up_keep_gets_the_hold_once_they_vote",
    "silent-when-unable": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::catch_up::a_voter_that_cannot_come_to_vote_with_the_workers_in_reach_refuses",
    "drops-lost-lists": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::a_catch_up_withholds_the_keys_of_a_worker_that_lost_its_state_too",
    "no-reask-on-close": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::holds::an_attempt_reaches_voters_through_another_worker",
    "drops-a-reply-for-a-let-go-answer": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::lists::a_reply_for_an_answer_let_go_counts",
    "leaves-owing-an-answer": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::leaves::a_worker_that_owes_a_catch_up_its_answer_leaves_with_no_goodbye",
    "forgets-a-failed-store": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::first_sets::a_worker_that_cannot_store_whom_it_knows_accepts_no_first_set",
}
