"""The bugs that plants.py plants in what a worker drops as it stops, each
with the check that must find it. They are a lending's release or give-up
whose task is dropped before it ends, and the functions of a worker's
callables dropped under their own lock, and a run of the simulated world
that goes on past the bound of its trace. Each check runs through fails.sh,
so that a plant that does not build fails as itself and not as found.
"""

from plants_paths import FAILS

RUNTIME = "crates/noxerve-runtime/src/"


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
    "runs-past-the-trace-bound": [
        (
            RUNTIME + "sim.rs",
            "            if let Some(told) = full {\n",
            f"            if let Some(told) = full.filter(|_| !{on('runs-past-the-trace-bound')}) {{\n",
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
    "runs-past-the-trace-bound": FAILS
    + "-p noxerve-runtime --lib "
    "sim::trace::tests::a_run_whose_test_goes_on_fails_at_the_bound_of_its_trace -- --exact",
}
