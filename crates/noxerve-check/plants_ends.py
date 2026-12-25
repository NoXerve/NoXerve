"""The bugs of what a worker drops as it stops that plants.py plants, each
with the check that must find it: a lending whose release task is dropped
before it ends, and native functions dropped under their own lock. Each
check builds first: a plant that does not build fails as itself, not as
found.
"""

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
}

TESTS = {}

CHECKS = {
    "native-dropped-under-lock": "cargo test --release --locked -p noxerve-runtime --lib --no-run "
    "&& ! cargo test --release --locked -p noxerve-runtime --lib "
    "worker::tests::a_shutdown_drops_native_functions_with_their_lock_released -- --exact",
    "release-ends-when-run": "cargo test --release --locked -p noxerve-runtime --lib --no-run "
    "&& ! cargo test --release --locked -p noxerve-runtime --lib "
    "lend::tests::a_release_whose_task_is_dropped_still_gives_the_next_client_its_turn -- --exact",
}
