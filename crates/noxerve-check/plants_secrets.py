"""The bugs that plants.py plants in shared secrets and the links they
open: a secret that lets a hello in for an action it does not grant, an
answer to a link opened toward a named service that comes from a worker
of another service or proves no secret, and a callee the worker dialed
that calls it (docs/protocol.md, section 9.7). Each entry names the file,
the text there, and the text that plants the bug, and each check ends
well only if a test finds it."""

from plants_paths import FAILS, RUNTIME, on

PLANTS = {}

# A secret lets a hello in only for the action it asks, as a credential
# does (docs/protocol.md, section 9.7). The plant lets any secret the
# worker holds let any hello in.
PLANTS |= {
    "secret-ignores-role": [
        (
            RUNTIME + "joining/gate.rs",
            "secrets.allow(conn, self.peer_side, &hello.proof, joins)",
            "secrets.allow(conn, self.peer_side, &hello.proof, joins)\n"
            f"                || ({on('secret-ignores-role')} && secrets.allow(conn, self.peer_side, &hello.proof, !joins))",
        )
    ],
    # The worker that opened a link admits the answer only if it proves
    # the secret the worker proved there (docs/protocol.md, section 9.7).
    # The plant takes any answer that names the service it dialed.
    "answer-proof-ignored": [
        (
            RUNTIME + "joining/gate.rs",
            "&& proved.verify(conn, Side::Accepted, &hello.proof),",
            f"&& ({on('answer-proof-ignored')} || proved.verify(conn, Side::Accepted, &hello.proof)),",
        )
    ],
    # A link opened toward a named service is answered by a worker of that
    # service, whatever it proves or presents. The plant takes an answer of
    # any service.
    "answer-of-another-service": [
        (
            RUNTIME + "joining/gate.rs",
            "if named.is_some_and(|t| hello.service.as_deref() != Some(t)) {",
            f"if !{on('answer-of-another-service')} && named.is_some_and(|t| hello.service.as_deref() != Some(t)) {{",
        )
    ],
    # A peer calls a worker only as a caller, whichever side opened the
    # link. The plant serves the calls of a callee the worker dialed.
    "callee-calls": [
        (
            RUNTIME + "mesh.rs",
            "Frame::Call(call) if !link.calls() => {",
            f"Frame::Call(call) if !link.calls() && !{on('callee-calls')} => {{",
        )
    ],
}

CHECKS = {
    "secret-ignores-role": FAILS + "-p noxerve-runtime --test proofs "
    "a_secret_lets_a_hello_in_only_for_what_it_grants -- --exact",
    "answer-proof-ignored": FAILS + "-p noxerve-runtime --lib -- --exact "
    "secret::tests::toward::an_answer_admits_only_the_callee_that_proves_the_secret",
    "answer-of-another-service": FAILS + "-p noxerve-runtime --lib -- --exact "
    "secret::tests::toward::an_answer_of_another_service_than_the_one_dialed_is_refused",
    "callee-calls": FAILS + "-p noxerve-runtime --lib -- --exact "
    "secret::tests::toward::an_answer_admits_only_the_callee_that_proves_the_secret",
}
