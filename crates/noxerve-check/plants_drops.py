"""The bugs that plants.py plants in the drop of a hold voter's first pin
(docs/protocol.md, voter set, rule 7). One is a voter that reads whom its
worker heard before its turn, so before the drop it waits for is stored.
The other is a worker that forgets at a start that its voter dropped, so it
does not hear the others again. Each entry names the file, the text there, and the text
that plants the bug. All are in the runtime, and each test of TESTS fails
with its bug."""

from plants_paths import RUNTIME, on_runtime

# By name.
PLANTS = {
    "gates-outside-the-turn": [
        (
            RUNTIME + "hold/desk.rs",
            "        let _turn = self.turn.lock().await;\n"
            "        let unpinned = self.lock().pinned.is_none();\n"
            "        let agreed = unpinned.then(|| agreed(true)).flatten();\n",
            f"        let early = {on_runtime('gates-outside-the-turn')}.then(|| {{\n"
            "            let unpinned = self.lock().pinned.is_none();\n"
            "            agreed(unpinned)\n"
            "        });\n"
            "        let _turn = self.turn.lock().await;\n"
            "        let unpinned = self.lock().pinned.is_none();\n"
            "        let agreed = match early {\n"
            "            Some(early) => early,\n"
            "            None => unpinned.then(|| agreed(true)).flatten(),\n"
            "        };\n",
        ),
    ],
    "forgets-a-drop-at-start": [
        (
            RUNTIME + "mesh.rs",
            "                pins.restore_hearing(object);\n",
            f"                if !{on_runtime('forgets-a-drop-at-start')} {{\n"
            "                    pins.restore_hearing(object);\n"
            "                }\n",
        )
    ],
}

# The test that finds each.
TESTS = {
    "gates-outside-the-turn": "hold::desk::tests::a_request_that_comes_during_a_drop_is_decided_after_it",
    "forgets-a-drop-at-start": "sim::tests::first_sets::a_voter_that_dropped_its_pin_and_stopped_hears_the_others_at_its_start",
}

IN_RUNTIME = set(TESTS)
