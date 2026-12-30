"""The bugs that plants.py plants in what a worker drops as it stops, each
with the check that must find it. They are a lending's release or give-up
whose task is dropped before it ends, and the functions of a worker's
callables dropped under their own lock, a run of the simulated world that
goes on past the bound of its trace, and two waits of a worker that leaves
that would end on nothing, a link with no member that waits for a verdict
and a goodbye that outlives its failed dials, four wakes of the
challenges dropped, each the news that a test waits on, and the end of a
run of an effect key that tells no worker whose copy of the call waits
for it, so that the copy, whose deadline is past the guard of its test,
hangs there. The wakes are a sink of the jobs challenge, a history of
operations on the store, a follower of the configuration that applies a
version, and a merge counter that a count reached. Those tests look at
no clock, so each one gives up. A worker that keeps its listeners as it
ends holds its address after its shutdown returned, where a fresh bind
then fails. Each check runs through fails.sh, so that a plant that does
not build fails as itself and not as found.
"""

from plants_paths import FAILS

RUNTIME = "crates/noxerve-runtime/src/"
CHALLENGES = "examples/challenges/"


def on(name):
    return f'crate::planted("{name}")'


PLANTS = {
    "native-dropped-under-lock": [
        (
            RUNTIME + "worker/stop.rs",
            "        let functions = std::mem::take(",
            f"        if {on('native-dropped-under-lock')} "
            "{ self.inner.native.lock().expect(\"native lock\").clear(); }\n"
            "        let functions = std::mem::take(",
        )
    ],
    "give-up-ends-when-run": [
        (
            RUNTIME + "lend.rs",
            "        let ending = Released(self.clone());\n",
            f"        let ending = (!{on('give-up-ends-when-run')}).then(|| Released(self.clone()));\n"
            "        let this = self.clone();\n",
        ),
        (
            RUNTIME + "lend.rs",
            "            drop(ending);\n",
            f"            if {on('give-up-ends-when-run')} {{ this.end(); }}\n"
            "            drop(ending);\n",
        ),
    ],
    "release-ends-when-run": [
        (
            RUNTIME + "lend.rs",
            "            drop(released);\n",
            f"            if {on('release-ends-when-run')} {{ released.0.end(); }}\n"
            "            drop(released);\n",
        ),
        (
            RUNTIME + "lend.rs",
            "        self.0.end();\n",
            f"        if !{on('release-ends-when-run')} {{ self.0.end(); }}\n",
        ),
    ],
    "waits-for-no-verdict": [
        (
            RUNTIME + "mesh/leave.rs",
            "                    () = link.hello_ended(), if member.is_none() => {}\n",
            f"                    () = link.hello_ended(), if member.is_none() && !{on('waits-for-no-verdict')} => {{}}\n",
        )
    ],
    "goodbye-outlives-its-dials": [
        (
            RUNTIME + "mesh/gossip.rs",
            "                        Err(_) => {}\n",
            f"                        Err(_) if {on('goodbye-outlives-its-dials')} => std::future::pending::<()>().await,\n"
            "                        Err(_) => {}\n",
        ),
        (
            RUNTIME + "mesh/gossip.rs",
            "                    if let Ok(link) = mesh.member_link(id).await {\n"
            "                        let _ = link.post(&frame);\n"
            "                    }\n",
            "                    match mesh.member_link(id).await {\n"
            "                        Ok(link) => { let _ = link.post(&frame); }\n"
            f"                        Err(_) if {on('goodbye-outlives-its-dials')} => std::future::pending::<()>().await,\n"
            "                        Err(_) => (),\n"
            "                    }\n",
        ),
    ],
    "runs-past-the-trace-bound": [
        (
            RUNTIME + "sim.rs",
            "            if let Some(told) = full {\n",
            f"            if let Some(told) = full.filter(|_| !{on('runs-past-the-trace-bound')}) {{\n",
        )
    ],
    "sink-wakes-nobody": [
        (
            CHALLENGES + "src/jobs.rs",
            "        self.news.notify_waiters();\n",
            "        if !noxerve_runtime::planted(\"sink-wakes-nobody\") {\n"
            "            self.news.notify_waiters();\n"
            "        }\n",
        )
    ],
    "keeps-its-listeners": [
        (
            RUNTIME + "mesh/listening.rs",
            "        for (stop, task) in listening {\n",
            f"        let listening = if {on('keeps-its-listeners')} "
            "{ std::mem::forget(listening); Vec::new() } else { listening };\n"
            "        for (stop, task) in listening {\n",
        )
    ],
    "effect-done-unsent": [
        (
            RUNTIME + "effects.rs",
            "        for (to, key) in waiting {\n",
            f"        for (to, key) in waiting.into_iter().filter(|_| !{on('effect-done-unsent')}) {{\n",
        )
    ],
    "history-wakes-nobody": [
        (
            CHALLENGES + "src/history.rs",
            "        self.news.notify_waiters();\n",
            "        if !noxerve_runtime::planted(\"history-wakes-nobody\") {\n"
            "            self.news.notify_waiters();\n"
            "        }\n",
        )
    ],
    "follower-wakes-nobody": [
        (
            CHALLENGES + "src/config.rs",
            "            wake.notify_waiters();\n",
            "            if !noxerve_runtime::planted(\"follower-wakes-nobody\") {\n"
            "                wake.notify_waiters();\n"
            "            }\n",
        )
    ],
    "counter-wakes-nobody": [
        (
            CHALLENGES + "src/counter.rs",
            "                wake.notify_waiters();\n",
            "                if !noxerve_runtime::planted(\"counter-wakes-nobody\") {\n"
            "                    wake.notify_waiters();\n"
            "                }\n",
        )
    ],
}

TESTS = {}

CHECKS = {
    "native-dropped-under-lock": FAILS
    + "-p noxerve-runtime --lib "
    "worker::stop::tests::a_shutdown_drops_the_functions_of_its_callables_with_their_lock_released "
    "-- --exact",
    "give-up-ends-when-run": FAILS
    + "-p noxerve-runtime --lib "
    "lend::tests::a_give_up_whose_task_is_dropped_still_gives_the_next_client_its_turn -- --exact",
    "release-ends-when-run": FAILS
    + "-p noxerve-runtime --lib "
    "lend::tests::a_release_whose_task_is_dropped_still_gives_the_next_client_its_turn -- --exact",
    "waits-for-no-verdict": FAILS
    + "-p noxerve-runtime --lib "
    "sim::tests::leaves::a_link_with_no_member_that_takes_nothing_holds_no_leave_up -- --exact",
    "goodbye-outlives-its-dials": FAILS
    + "-p noxerve-runtime --lib "
    "sim::tests::leaves::a_worker_cut_off_from_every_other_leaves -- --exact",
    "runs-past-the-trace-bound": FAILS
    + "-p noxerve-runtime --lib "
    "sim::trace::tests::a_run_whose_test_goes_on_fails_at_the_bound_of_its_trace -- --exact",
    "sink-wakes-nobody": FAILS
    + "-p noxerve-example-challenges --test jobs every_job_is_done_once_in_effect -- --exact",
    "keeps-its-listeners": FAILS
    + "-p noxerve-runtime --test leave a_worker_that_left_frees_its_address -- --exact",
    "effect-done-unsent": FAILS
    + "-p noxerve-runtime --lib "
    "effects::tests::a_copy_on_another_worker_is_woken_by_the_end_of_the_run -- --exact",
    "history-wakes-nobody": FAILS
    + "-p noxerve-example-challenges --test kv "
    "linearizable_through_crashes_restarts_and_lost_links -- --exact",
    "follower-wakes-nobody": FAILS
    + "-p noxerve-example-challenges --test config "
    "every_worker_applies_the_newest_configuration -- --exact",
    "counter-wakes-nobody": FAILS
    + "-p noxerve-example-challenges --test counter "
    "the_merge_counter_counts_on_both_sides_of_a_partition -- --exact",
}
