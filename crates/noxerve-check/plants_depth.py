"""The bugs that plants.py plants in the depth of the hot paths, each with
the check that must find it. They are a module that only passes a call on
to the mesh, which the depth check does not know or which takes the call
over the limit, and a list of the hot paths over the limit that grows or
stops measuring one. Each check runs in the dev profile, whose line tables
the depth check reads.
"""

from plants_paths import RUNTIME, on

# The build of the depth check's tests before they run, so that a check
# whose planted build does not compile ends with 3, as fails.sh does, and
# not as blind.
BUILDS_DEPTH = "cargo test --locked -p noxerve-runtime --lib --no-run || exit 3; "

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


PLANTS = {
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

CHECKS = {
    "pass-on-module": BUILDS_DEPTH + "cargo test --locked -p noxerve-runtime --lib "
    "sim::tests::depth::hot_paths_are_shallow -- --exact 2>&1 "
    "| grep 'call: callables.rs:[0-9]* is on the path and in no module'",
    "pass-on-declared-module": BUILDS_DEPTH + "cargo test --locked -p noxerve-runtime --lib "
    "sim::tests::depth::hot_paths_are_shallow -- --exact 2>&1 "
    "| grep 'call: depth 5 is over the limit of 4: sdk > wit > host > replicas > mesh'",
    "deep-path-added": "sh .github/deep-paths.sh HEAD 2>&1 | grep 'call: not listed at HEAD'",
    "path-dropped": "sh .github/deep-paths.sh HEAD 2>&1 "
    "| grep 'register-read: measured at HEAD and no longer'",
}
