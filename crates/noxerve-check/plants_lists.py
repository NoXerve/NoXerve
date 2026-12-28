"""The bugs that plants.py plants in the lists that workers name to each
other, each with the check that must find it: a replica that takes the
set an epoch request names as the key's own.
Each check runs through fails.sh, so that a plant that does not build
fails as itself and not as found.
"""

from plants_paths import FAILS, RUNTIME, on_runtime

PLANTS = {
    # The set an epoch request names chooses which losses a replica that
    # does not know the key's set names, and nothing else (docs/protocol.md,
    # section 9.5). Taken as the key's set, a request that names a wrong
    # one would change the replica.
    "adopts-the-asked-set": [
        (
            RUNTIME + "replicas.rs",
            "            reply.recovered = self.losses_of(set.iter());\n",
            "            reply.recovered = self.losses_of(set.iter());\n"
            f"            if {on_runtime('adopts-the-asked-set')} {{\n"
            "                let mut d = next.register.durable().clone();\n"
            "                d.set = set.to_vec();\n"
            "                next.register = RegisterReplica::from_durable(d, self.incarnation);\n"
            "            }\n",
        )
    ],
}

CHECKS = {
    "adopts-the-asked-set": FAILS + "-p noxerve-runtime --lib -- --exact "
    "replicas::epoch_set_tests::the_set_an_epoch_request_names_changes_no_replica",
}
