"""The bugs of the register's rounds and of contention between them
(docs/protocol.md, section 9.5) that plants.py plants, each with the test or
the check that must find it: tags that repeat, replies taken from an earlier
start, a round that ends without a notice, a notice taken from anywhere, and
a wait that bids past a newer round.
"""

from plants_paths import FAILS

REPLICATION = "crates/noxerve-replication/src/"
REGISTER = REPLICATION + "register.rs"


def on(name):
    return f'crate::planted("{name}")'


PLANTS = {
    "tag-without-incarnation": [
        (
            REGISTER,
            "incarnation: self.id.incarnation,\n            op: self.id.op,\n        }\n    }\n\n    /// Starts a round",
            f"incarnation: if {on('tag-without-incarnation')} {{ 0 }} else {{ self.id.incarnation }},\n"
            "            op: self.id.op,\n        }\n    }\n\n    /// Starts a round",
        )
    ],
    "reply-to-earlier-start": [
        (
            REGISTER,
            "if reply.id != self.id\n            || self.phase == Phase::Done\n            || self.config.replicas",
            f"if !(reply.id == self.id || ({on('reply-to-earlier-start')}"
            " && (reply.id.op, reply.id.attempt) == (self.id.op, self.id.attempt)))\n"
            "            || self.phase == Phase::Done\n            || self.config.replicas",
        )
    ],
    "finishes-without-notice": [
        (
            REGISTER,
            "        self.finish();\n        self.notice()\n    }\n\n",
            "        self.finish();\n"
            f"        if {on('finishes-without-notice')} {{ Vec::new() }} else {{ self.notice() }}\n"
            "    }\n\n",
        )
    ],
    "bids-past-a-newer-round": [
        (
            REPLICATION + "contention.rs",
            "if promised > self.ballot && promised > stored && yields(&promised) {",
            f"if !{on('bids-past-a-newer-round')} && promised > self.ballot && promised > stored\n"
            "            && yields(&promised)\n        {",
        )
    ],
    "takes-any-notice": [
        (
            REGISTER,
            "if !self.recovering && pinned && ballot <= d.promised.max(d.tag) {",
            f"if {on('takes-any-notice')} || !self.recovering && pinned && ballot <= d.promised.max(d.tag) {{",
        )
    ],
}

TESTS = {
    "tag-without-incarnation": "register::tests::a_restarted_writer_never_reuses_a_tag",
    "reply-to-earlier-start": "register::tests::a_reply_to_an_earlier_incarnation_is_ignored",
    "finishes-without-notice": "register::tests::"
    "a_compare_and_set_that_mismatches_a_chosen_value_tells_the_replicas_its_round_is_over",
    "bids-past-a-newer-round": "contention::tests::a_wait_ends_when_the_round_resolves_or_after_patience",
}

CHECKS = {
    "takes-any-notice": FAILS + "-p noxerve-replication --test register_vectors "
    "replicas_answer_as_the_vectors_say -- --exact",
}
