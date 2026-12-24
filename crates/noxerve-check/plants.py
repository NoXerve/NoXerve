#!/usr/bin/env python3
"""Plants the bugs that the simulation bus once found, and others that a
test must find, for CI.

Each bug names the test in noxerve-replication that finds it for sure, or
a check of its own that ends well only if it finds the bug. CI plants the
bugs again and checks that those tests fail, and those checks end well,
each on its bug. A
stored seed of the bus tests something only as long as the code draws the
same numbers under it, so CI also checks that the seeds in `tests/bus.rs`
still find theirs.

    plants.py           plants every bug in the working tree, each behind
                        its name: NOXERVE_PLANTED=<name> turns it on
    plants.py --tests   prints each bug with the test that finds it
    plants.py --checks  prints each bug with the check that finds it
    plants.py --seeded  prints the bugs that the bus has seeds for

It fails, and changes nothing, when a place to plant in is gone. It never
runs on a tree that is kept: `git checkout crates .github` removes the bugs
again.
"""

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
REPLICATION = "crates/noxerve-replication/src/"
EPOCH = REPLICATION + "epoch/operation.rs"
HOLD = REPLICATION + "hold.rs"
REGISTER = REPLICATION + "register.rs"
MEMBERSHIP = "crates/noxerve-membership/src/"
VERDICT = MEMBERSHIP + "verdict.rs"
RUNTIME = "crates/noxerve-runtime/src/"
PLACEMENT = "crates/noxerve-placement/src/"
ISOLATION = RUNTIME + "host/isolation.rs"
TOOL = "crates/cargo-noxerve/src/"


def on(name):
    return f'crate::planted("{name}")'


def on_runtime(name):
    return f'noxerve_replication::planted("{name}")'


# By name: the file, the text there, and the text that plants the bug.
PLANTS = {
    "never-yield": [
        (
            REPLICATION + "contention.rs",
            "other != me && self.precedence",
            f"!{on('never-yield')} && other != me && self.precedence",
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
    "unread-handover": [
        (
            HOLD,
            "if reading && !superseded && !behind {\n",
            "if reading && !superseded && !behind {\n"
            f"if {on('unread-handover')} {{ return self.hold(token, c); }}\n",
        )
    ],
    "back-names-newest": [
        (
            HOLD,
            "token: kept,\n",
            f"token: if {on('back-names-newest')} "
            "{ self.highest.max(kept) } else { kept },\n",
        )
    ],
    "hands-to-one-behind": [
        (
            HOLD,
            "rank < self.rank && version >= self.version =>",
            f"rank < self.rank && (version >= self.version || {on('hands-to-one-behind')}) =>",
        ),
    ],
    "takes-superseded": [
        (
            HOLD,
            "let superseded = self.highest > token;",
            f"let superseded = self.highest > token && !{on('takes-superseded')};",
        )
    ],
    "takes-while-behind": [
        (
            HOLD,
            "let behind = self.version < version;",
            f"let behind = self.version < version && !{on('takes-while-behind')};",
        )
    ],
    "releases-successors-epoch": [
        (
            HOLD,
            "if t == h && last < h => last,",
            f"if t == h && last < h && !{on('releases-successors-epoch')} => last,",
        )
    ],
    "asks-a-refuser-once": [
        (
            HOLD,
            "if round.age >= renew {",
            f"if round.age >= renew && !{on('asks-a-refuser-once')} {{",
        )
    ],
    "heeds-older-refusal": [
        (
            HOLD,
            "if self.answers_older_copy(&reply) {",
            f"if !{on('heeds-older-refusal')} && self.answers_older_copy(&reply) {{",
        ),
        (
            HOLD,
            "let behind = self.is_behind(&reply);",
            f"let behind = self.is_behind(&reply) || ({on('heeds-older-refusal')}"
            " && self.answers_older_copy(&reply));",
        ),
    ],
    "stops-on-a-newer-token": [
        (
            HOLD,
            "let me = self.lifetime();\n        let ok = match",
            f"let behind = behind || ({on('stops-on-a-newer-token')} && matches!("
            "(&self.state, &reply), (State::Holding { token, .. }, "
            "HoldReply::Refused { highest, .. }) if highest > token));\n"
            "let me = self.lifetime();\n        let ok = match",
        )
    ],
    "tag-without-incarnation": [
        (
            REGISTER,
            "incarnation: self.id.incarnation,\n            op: self.id.op,\n        }\n    }\n\n    /// Starts a round",
            f"incarnation: if {on('tag-without-incarnation')} {{ 0 }} else {{ self.id.incarnation }},\n"
            "            op: self.id.op,\n        }\n    }\n\n    /// Starts a round",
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
    "reply-to-earlier-start": [
        (
            REGISTER,
            "if reply.id != self.id\n            || self.phase == Phase::Done\n            || self.config.replicas",
            f"if !(reply.id == self.id || ({on('reply-to-earlier-start')}"
            " && (reply.id.op, reply.id.attempt) == (self.id.op, self.id.attempt)))\n"
            "            || self.phase == Phase::Done\n            || self.config.replicas",
        )
    ],
    "ignores-claims": [
        (
            EPOCH,
            "claim.precedes(&self.claim())",
            f"!{on('ignores-claims')} && claim.precedes(&self.claim())",
        )
    ],
    "waits-for-false-claims": [
        (
            EPOCH,
            "claim.is_possible()",
            f"(claim.is_possible() || {on('waits-for-false-claims')})",
        )
    ],
    "ballot-without-operation": [
        (
            EPOCH,
            "incarnation: maker.1,\n                op,\n            },",
            "incarnation: maker.1,\n"
            f"                op: if {on('ballot-without-operation')} {{ 0 }} else {{ op }},\n            }},",
        )
    ],
    "largest-epoch-for-value": [
        (
            EPOCH,
            ".max()\n            .unwrap_or_default();\n        let with",
            f".max_by_key(|&(a, e)| if {on('largest-epoch-for-value')} {{ (e, a) }} else {{ (a, e) }})\n"
            "            .unwrap_or_default();\n        let with",
        )
    ],
}

# Membership: the bugs that the guards of a refutation's priority are
# there for (crates/noxerve-sim/src/joins.rs and tests/laws.rs).
PLANTS |= {
    "refutation-as-news": [
        (
            MEMBERSHIP + "rumors.rs",
            "    pub(super) fn push(&mut self, update: Update, class: Class) {\n",
            "    pub(super) fn push(&mut self, update: Update, class: Class) {\n"
            f"let class = if {on('refutation-as-news')} && class == Class::Refutation "
            "{ Class::News } else { class };\n",
        )
    ],
    "every-raise-ahead": [
        (
            VERDICT,
            "let refutes = old_status == Status::Suspect\n",
            f"let refutes = old_status == Status::Suspect || ({on('every-raise-ahead')} && raise)\n",
        )
    ],
    "no-questions": [
        (
            MEMBERSHIP + "probe.rs",
            "let questions = self.questions(target);",
            f"let questions = if {on('no-questions')} {{ Vec::new() }} else {{ self.questions(target) }};",
        )
    ],
    "longer-window": [
        (
            VERDICT,
            "let end = self.round + self.config.suspicion_rounds(self.len());",
            "let end = self.round + self.config.suspicion_rounds(self.len())"
            f" + u64::from({on('longer-window')});",
        )
    ],
}

# The runtime (crates/noxerve-runtime/src/): a worker in limbo, admitted
# and not in the group yet, that admits whoever asks; one that keeps
# waiting for the start that admitted it once that start is gone, takes no
# member's word that it is, or asks no member again whose watch ended
# without one; a later start of the worker that admitted it that does not
# answer its watch, or that a watch naming the start before it teaches
# nothing; a member that keeps serving a worker over its old link when the
# worker opens another with the same start, instead of the new one from its
# hello on; and a catch-up that waits no more for a listed worker that
# membership declared dead, which may come back with a write. And membership
# (crates/noxerve-membership/src/): a member not in the group yet that
# gives its list.
PLANTS |= {
    "admits-in-limbo": [
        (
            RUNTIME + "mesh/admission.rs",
            "Some((true, false)) => break,",
            f"Some((joined, false)) if joined || {on_runtime('admits-in-limbo')} => break,",
        )
    ],
    "waits-in-limbo": [
        (
            RUNTIME + "mesh/limbo.rs",
            "        let mut out = Vec::new();\n        self.join.step(input, &mut out);",
            f"        if matches!(input, join::Input::Again(_)) && {on_runtime('waits-in-limbo')} {{\n"
            "            return;\n        }\n"
            "        let mut out = Vec::new();\n        self.join.step(input, &mut out);",
        )
    ],
    "drops-the-dead": [
        (
            RUNTIME + "replicas/catch_up.rs",
            "            while !pending.is_empty() {\n",
            "            while !pending.is_empty() {\n"
            f"                if {on_runtime('drops-the-dead')} {{\n"
            "                    let dead = |w: WorkerId| {\n"
            "                        let status = mesh.with_membership(|m| m.status(w)).flatten();\n"
            "                        status.is_some_and(|s| !s.in_view())\n"
            "                    };\n"
            "                    pending.retain(|(_, w)| !dead(*w));\n"
            "                }\n",
        )
    ],
    "drops-lost-lists": [
        (
            RUNTIME + "replicas/catch_up.rs",
            "                            if pending.remove(&(name.clone(), from)) {\n",
            "                            if pending.remove(&(name.clone(), from))\n"
            f"                                && (_complete || !{on_runtime('drops-lost-lists')})\n"
            "                            {\n",
        )
    ],
    "no-rewatch": [
        (
            RUNTIME + "mesh/limbo.rs",
            "                    self.turns.ended(at);\n",
            f"                    if !{on_runtime('no-rewatch')} {{\n"
            "                        self.turns.ended(at);\n"
            "                    }\n",
        )
    ],
    "holds-back-at-hello": [
        (
            RUNTIME + "mesh/pool.rs",
            "        let old = self.serving.insert(worker, link.clone());\n",
            "        let held = serving.is_some_and(|o| o.incarnation() == link.incarnation());\n"
            f"        if held && {on_runtime('holds-back-at-hello')} {{\n"
            "            return None;\n"
            "        }\n"
            "        let old = self.serving.insert(worker, link.clone());\n",
        )
    ],
    "direct-not-asked-back": [
        (
            RUNTIME + "mesh/relay.rs",
            "                link.relayed && !o.relayed && o.incarnation() == link.incarnation()\n",
            "                link.relayed && !o.relayed && o.incarnation() == link.incarnation()\n"
            f"                    && !{on_runtime('direct-not-asked-back')}\n",
        )
    ],
    "no-successor-answer": [
        (
            RUNTIME + "joining/watch.rs",
            "    let later = start.worker == me && incarnation::succeeds(own, start.incarnation);\n",
            "    let later = start.worker == me && incarnation::succeeds(own, start.incarnation)\n"
            f"        && !{on_runtime('no-successor-answer')};\n",
        )
    ],
    "watch-teaches-nothing": [
        (
            RUNTIME + "joining/watch.rs",
            "            && incarnation::ties(watch.start.incarnation, now)\n",
            "            && incarnation::ties(watch.start.incarnation, now)\n"
            f"            && !{on_runtime('watch-teaches-nothing')}\n",
        )
    ],
    "deaf-in-limbo": [
        (
            RUNTIME + "mesh/limbo.rs",
            "                let Answer::Gone(later) = answer else {\n",
            "                let (Answer::Gone(later), false) =\n"
            f"                    (answer, {on_runtime('deaf-in-limbo')})\n"
            "                else {\n",
        )
    ],
    "lists-in-limbo": [
        (
            MEMBERSHIP + "exchange.rs",
            "if self.joined && self.round >= self.next_sync {",
            f"if (self.joined || {on('lists-in-limbo')}) && self.round >= self.next_sync {{",
        ),
        (
            MEMBERSHIP + "exchange.rs",
            "&& !self.left && self.joined {",
            f"&& !self.left && (self.joined || {on('lists-in-limbo')}) {{",
        ),
        (
            MEMBERSHIP + "exchange.rs",
            "if !self.left && self.joined && member.id == from",
            f"if !self.left && (self.joined || {on('lists-in-limbo')}) && member.id == from",
        ),
        (
            MEMBERSHIP + "lib.rs",
            "if self.left || !self.joined || digest == self.digest {",
            f"if self.left || (!self.joined && !{on('lists-in-limbo')}) || digest == self.digest {{",
        ),
    ],
}

# Links: a peer whose send finds the link closed reads what is left, and a
# refusal there is its answer (docs/protocol.md, section 9.7).
PLANTS |= {
    "client-unread-refusal": [
        (
            RUNTIME + "client.rs",
            "Err(refused @ ClientError::Refused { .. }) => return Err(refused),",
            "Err(refused @ ClientError::Refused { .. }) "
            f"if !{on('client-unread-refusal')} => return Err(refused),",
        )
    ],
    "ask-unread-refusal": [
        (
            RUNTIME + "joining.rs",
            "&& !matches!(first, Ok(Answer::Refused(_)))",
            f"&& ({on('ask-unread-refusal')} || !matches!(first, Ok(Answer::Refused(_))))",
        )
    ],
}

# Relays: a worker tries the paths through links it holds before any it
# would dial, and one that accepted none of its links lists them all; a
# mark only demotes a relay, and a list leaves no member out
# (docs/placement.md, "Relays").
PLANTS |= {
    "no-mark": [
        (
            PLACEMENT + "relays.rs",
            ".partition(|&w| !links.no_path(w, to));",
            f".partition(|&w| {on('no-mark')} || !links.no_path(w, to));",
        )
    ],
    "marks-leave-out": [
        (
            PLACEMENT + "relays.rs",
            "(fresh.into_iter().chain(marked))",
            f"(fresh.into_iter().chain(marked.into_iter().filter(|_| !{on('marks-leave-out')})))",
        )
    ],
    "via-alone-cuts": [
        (
            PLACEMENT + "relays.rs",
            "classes.extend([lists, to_dial, rest]);",
            f"if {on('via-alone-cuts')} {{ classes.extend([lists, to_dial]); }} else {{ classes.extend([lists, to_dial, rest]); }}",
        )
    ],
    "list-bounds-the-last-relay": [
        (
            PLACEMENT + "relays.rs",
            "classes.extend([lists, rest, to_dial]);",
            f"if {on('list-bounds-the-last-relay')} && links.via(to).len() > VIA_COUNT {{ classes.push(to_dial); }} "
            "else { classes.extend([lists, rest, to_dial]); }",
        )
    ],
    "lists-a-subset": [
        (
            PLACEMENT + "relays.rs",
            "let most = if accepted {",
            f"let most = if accepted || {on('lists-a-subset')} {{",
        )
    ],
    "dial-before-held": [
        (
            PLACEMENT + "relays.rs",
            "classes.extend([two, three, to_dial]);",
            f"classes.extend(if {on('dial-before-held')} "
            "{ [two, to_dial, three] } else { [two, three, to_dial] });",
        )
    ],
}

# Giving up on events: a member that could not be dialled, and an address
# that did not answer, are worth a dial again from the next membership
# round, the member also on news of it; a leaver asks a worker whose link
# failed again from its next round; a relayed open gives up a worker that
# membership doubts, and a relay hears its opener give up; an open that
# ended asks no candidate any more, and callers to one member share one
# open (docs/protocol.md, sections 9.2, 9.5 and 9.8).
PLANTS |= {
    "unlinked-past-the-round": [
        (
            RUNTIME + "machines/links.rs",
            "                self.direct.clear();\n",
            f"                if !{on('unlinked-past-the-round')} {{ self.direct.clear(); }}\n",
        )
    ],
    "unlinked-past-news": [
        (
            RUNTIME + "machines/links.rs",
            "            Input::News(id) => {\n                self.direct.remove(&id);",
            "            Input::News(id) => {\n"
            f"                if !{on('unlinked-past-news')} {{ self.direct.remove(&id); }}",
        )
    ],
    "address-past-the-round": [
        (
            RUNTIME + "machines/links.rs",
            "                self.failed.clear();\n",
            f"                if !{on('address-past-the-round')} {{ self.failed.clear(); }}\n",
        )
    ],
    "leaver-rests-on": [
        (
            RUNTIME + "machines/leave.rs",
            "self.next.extend(std::mem::take(&mut self.resting));",
            f"if !{on('leaver-rests-on')} {{ self.next.extend(std::mem::take(&mut self.resting)); }}",
        )
    ],
    "doubt-unheard": [
        (
            RUNTIME + "mesh/relay/ends.rs",
            "    pub(super) fn doubts(&self, worker: WorkerId) -> bool {\n",
            "    pub(super) fn doubts(&self, worker: WorkerId) -> bool {\n"
            f"        if {on('doubt-unheard')} {{ return false; }}\n",
        )
    ],
    "opener-unheard": [
        (
            RUNTIME + "mesh/relay/ends.rs",
            "    pub(crate) fn up(&self) {\n",
            "    pub(crate) fn up(&self) {\n"
            f"        if {on('opener-unheard')} {{ return; }}\n",
        )
    ],
    "asks-after-the-end": [
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "            // Once the attempt has ended, no candidate is asked any more.\n            if self.ended(&ends) {",
            "            // Once the attempt has ended, no candidate is asked any more.\n"
            f"            if !{on('asks-after-the-end')} && self.ended(&ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "            // A link held already comes at once, even after the end.\n            if self.ended(&ends) {",
            "            // A link held already comes at once, even after the end.\n"
            f"            if !{on('asks-after-the-end')} && self.ended(&ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/onward.rs",
            "            // Once the open has ended, no candidate is asked any more.\n            if self.ended(&ends) {",
            "            // Once the open has ended, no candidate is asked any more.\n"
            f"            if !{on('asks-after-the-end')} && self.ended(&ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/onward.rs",
            "            // A link held already comes at once, even after the end.\n            if self.ended(&ends) {",
            "            // A link held already comes at once, even after the end.\n"
            f"            if !{on('asks-after-the-end')} && self.ended(&ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "            // Nor is a relay asked that is given up already.\n            if self.ended(&through) {",
            "            // Nor is a relay asked that is given up already.\n"
            f"            if !{on('asks-after-the-end')} && self.ended(&through) {{",
        ),
        (
            RUNTIME + "mesh/relay/onward.rs",
            "            // Nor is a candidate asked that is given up already.\n            if self.ended(&through) {",
            "            // Nor is a candidate asked that is given up already.\n"
            f"            if !{on('asks-after-the-end')} && self.ended(&through) {{",
        ),
    ],
    "a-turn-each": [
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "        let Shared {\n",
            f"        if {on('a-turn-each')} {{\n"
            "            let n = self.relays.next_attempt.fetch_add(1, Ordering::Relaxed) + 1;\n"
            "            return (n, self.relay_attempt(to, peer, direct, n).await);\n"
            "        }\n"
            "        let Shared {\n",
        )
    ],
    "open-outlives-panic": [
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "        // Ended otherwise, the entry goes before `tell`, a field, which\n",
            f"        if {on('open-outlives-panic')} {{ return; }}\n"
            "        // Ended otherwise, the entry goes before `tell`, a field, which\n",
        )
    ],
}

# Admission: the side that accepts a link says hello only once it has
# admitted the peer's, directly, through a relay and at a joining worker's
# door; no hello carries a shared secret; a proof of one is good on its own
# connection and for its own side only; and only an admitted worker can
# say that a later start passed this one (docs/protocol.md, section 9.7).
PLANTS |= {
    "hello-before-admission": [
        (
            RUNTIME + "mesh.rs",
            "if link.opened {\n            self.greet(&link);",
            f"if link.opened || {on('hello-before-admission')} {{\n            self.greet(&link);",
        )
    ],
    "raw-secret": [
        (
            RUNTIME + "secret.rs",
            "let message = self.bound(conn, side, prover)?;",
            f"if {on('raw-secret')} {{ return Ok(self.0.to_vec()); }}\n"
            "let message = self.bound(conn, side, prover)?;",
        )
    ],
    "replayable-proof": [
        (
            RUNTIME + "secret.rs",
            "let exporter = conn.export(PROOF_LABEL)?;",
            f"let exporter = if {on('replayable-proof')} {{ [0; 32] }} "
            "else { conn.export(PROOF_LABEL)? };",
        )
    ],
    "hello-before-admission-door": [
        (
            RUNTIME + "joining.rs",
            "        self.read(link);\n    }\n\n    /// Reads the next frame of a link",
            f"        self.read(link);\n        if {on('hello-before-admission-door')} {{\n"
            "            self.greet(link);\n        }\n    }\n\n    /// Reads the next frame of a link",
        )
    ],
    "hello-before-admission-relayed": [
        (
            RUNTIME + "mesh/relay/onward.rs",
            "let _ = self.adopt_with(conn, hop.opened, Some(hop));",
            "let link = self.adopt_with(conn, hop.opened, Some(hop));\n"
            f"if {on('hello-before-admission-relayed')} {{ self.greet(&link); }}",
        )
    ],
    "superseded-from-anyone": [
        (
            RUNTIME + "joining.rs",
            "RefusedReason::Superseded && from.is_none() =>",
            f"RefusedReason::Superseded && from.is_none() && !{on('superseded-from-anyone')} =>",
        )
    ],
    "start-gone-from-anyone": [
        (
            RUNTIME + "joining.rs",
            "Frame::StartGone(_) if from.is_none() =>",
            f"Frame::StartGone(_) if from.is_none() && !{on('start-gone-from-anyone')} =>",
        )
    ],
    "proof-without-side": [
        (
            RUNTIME + "secret.rs",
            "    let side = side.label();",
            f"    let side: &[u8] = if {on('proof-without-side')} {{ b\"\" }} else {{ side.label() }};",
        )
    ],
    "proof-without-prover": [
        (
            RUNTIME + "secret.rs",
            "    let prover = &prover.0[..];",
            f"    let prover: &[u8] = if {on('proof-without-prover')} {{ &[] }} else {{ &prover.0[..] }};",
        )
    ],
}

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
    "        wait: std::time::Duration,\n"
    "    ) -> Vec<(noxerve_placement::WorkerId, crate::mesh::Answer)> {\n"
    "        mesh.broadcast(function, args, handles, caller, pedigree, wait).await\n"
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
        "                wait,\n"
        "            )\n"
        "            .await\n"
    )


PLANTS |= {
    "pass-on-module": [
        (
            RUNTIME + "callables.rs",
            "use crate::serve::Job;\n",
            "use crate::serve::Job;\n" + PASSES_ON,
        ),
        (
            RUNTIME + "host/guest.rs",
            "        let answers = self\n"
            "            .mesh\n"
            "            .broadcast(&function, args, handles, caller, pedigree, wait)\n"
            "            .await;\n",
            f"        let answers = if {on('pass-on-module')} {{\n"
            "            " + passed_on("callables") +
            f"        }} else if {on('pass-on-declared-module')} {{\n"
            "            " + passed_on("replicas") +
            "        } else {\n"
            "            self.mesh\n"
            "                .broadcast(&function, args, handles, caller, pedigree, wait)\n"
            "                .await\n"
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

# Calls: the last attempt goes only to a worker heard since it became due,
# and waits for one (docs/protocol.md, section 9.3).
PLANTS |= {
    "heard-before": [
        (
            RUNTIME + "machines/calls.rs",
            "if let Some(sure) = sure {",
            f"if let Some(sure) = sure.filter(|s| s.is_some() || !{on('heard-before')}) {{",
        ),
        (
            RUNTIME + "machines/calls.rs",
            ".filter(|&(_, &r)| r > round)",
            f".filter(|&(_, &r)| r > round || {on('heard-before')})",
        ),
    ],
    "since-moved-on": [
        (
            RUNTIME + "machines/calls.rs",
            "            && Self::is_last(route)\n            && route.due.is_none()\n",
            f"            && (if {on('since-moved-on')} {{ !route.tried.is_empty() && "
            "!Self::is_last(route) } else { Self::is_last(route) && route.due.is_none() })\n",
        ),
    ],
    "due-after-unsent": [
        (
            RUNTIME + "machines/calls.rs",
            "if !Self::is_last(route) {",
            f"if !Self::is_last(route) && !{on('due-after-unsent')} {{",
        ),
    ],
    "waits-past-deadline": [
        (
            RUNTIME + "machines/calls.rs",
            "route.open.is_empty() && now >= route.deadline",
            f"route.open.is_empty() && now >= route.deadline && !{on('waits-past-deadline')}",
        ),
    ],
}

# A component's calls to other workers end by the deadline it gives, not
# by the host's own.
PLANTS |= {
    "ignores-call-deadline": [
        (
            RUNTIME + "host/guest.rs",
            "let within = Duration::from_nanos(within);",
            f"let within = if {on('ignores-call-deadline')} {{ CALL_DEADLINE }} "
            "else { Duration::from_nanos(within) };",
        ),
    ],
}

# The host: compiled code private to its account, one service per
# process, and coarse clocks for its guests (docs/security.md). The tool: nonces used once (the same).
PLANTS |= {
    "shared-cache-dir": [
        (
            RUNTIME + "host.rs",
            "noxerve_net::create_private_dir(dir)?;",
            f"if {on('shared-cache-dir')} {{ std::fs::create_dir_all(dir)?; }} "
            "else { noxerve_net::create_private_dir(dir)?; }",
        )
    ],
    "two-services-one-host": [
        (
            ISOLATION,
            "if held != service {",
            f"if held != service && !{on('two-services-one-host')} {{",
        )
    ],
    "fine-clock": [
        (
            ISOLATION,
            "let nanos = d.as_nanos() / step * step;",
            f"let nanos = if {on('fine-clock')} {{ d.as_nanos() }} "
            "else { d.as_nanos() / step * step };",
        )
    ],
    "nonce-reuse": [
        (
            TOOL + "used.rs",
            "let seen = text.lines()",
            f"let seen = !{on('nonce-reuse')} && text.lines()",
        )
    ],
}

# A run where a plant of membership shows: 1,000 members, one in eight
# starved; the check ends well if the metric named failed its limit. The
# run itself fails then, so only its summary counts.
SIM = (
    "rm -f planted.md; cargo run --release --locked -p noxerve-sim -- --members 1000 "
    "--only joins-starved --summary planted.md; grep -q '{}.*❌' planted.md"
)

# A run where a plant of relays shows: 1,000 members, of which some accept
# no links and some are fenced.
RELAYS = (
    "rm -f planted.md; cargo run --release --locked -p noxerve-sim -- --members 1000 "
    "--nodes 1000 --keys 1000 --only relays --summary planted.md; grep -q '{}.*❌' planted.md"
)

# By name: a check that ends well only if it finds the bug.
CHECKS = {
    "takes-any-notice": "! cargo test --release --locked -p noxerve-replication --test register_vectors "
    "replicas_answer_as_the_vectors_say -- --exact",
    "refutation-as-news": SIM.format("accusers that keep up and hold the refutation"),
    "every-raise-ahead": SIM.format("dropped by all, slowest"),
    "no-questions": "! cargo test --release --locked -p noxerve-membership --test laws "
    "an_accuser_learns_every_refutation_within_its_next_probes -- --exact",
    "longer-window": "! cargo test --release --locked -p noxerve-membership --test laws "
    "a_raise_goes_ahead_of_failure_news_only_after_an_accusation",
    "admits-in-limbo": "! cargo test --release --locked -p noxerve-runtime --lib -- --exact "
    "mesh::admission::tests::a_worker_in_limbo_admits_nobody_and_says_it_is_joining",
    "waits-in-limbo": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::a_worker_whose_admitter_crashed_before_it_had_the_list_joins_again",
    "drops-the-dead": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::catch_up::a_catch_up_waits_for_a_worker_declared_dead_that_comes_back_with_a_write",
    "drops-lost-lists": "! cargo test --release --locked -p noxerve-runtime --lib -- --exact "
    "mesh::leave::tests::a_catch_up_takes_the_keys_of_a_worker_that_lost_its_state_too",
    "no-rewatch": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::a_worker_in_limbo_whose_watch_ends_without_a_word_asks_again",
    "holds-back-at-hello": "! cargo test --release --locked -p noxerve-runtime --lib -- --exact "
    "mesh::pool::tests::a_link_opened_again_by_the_same_start_serves_it_at_once",
    "direct-not-asked-back": "! cargo test --release --locked -p noxerve-runtime --lib -- --exact "
    "mesh::pool::tests::a_direct_link_that_echoes_takes_its_place_back_from_a_relayed_one",
    "no-successor-answer": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::members_that_come_back_without_state_through_a_worker_in_limbo_fail",
    "watch-teaches-nothing": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::members_that_come_back_without_state_through_a_worker_in_limbo_fail",
    "deaf-in-limbo": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::starts::a_worker_whose_admitter_is_gone_for_good_enters_through_a_member",
    "lists-in-limbo": "! cargo test --release --locked -p noxerve-membership --lib -- --exact "
    "tests::a_member_not_in_the_group_yet_gives_no_list",
    "client-unread-refusal": "! cargo test --release --locked -p noxerve-runtime --lib "
    "client::tests::a_call_after_a_refusal_fails_with_the_refusal -- --exact",
    "dial-before-held": RELAYS.format("dials made while a held link that can still lead to the end was untried"),
    "no-mark": "! cargo test --release --locked -p noxerve-placement --lib "
    "relays::tests::a_relay_that_answered_it_has_no_path_comes_last -- --exact",
    "marks-leave-out": "! cargo test --release --locked -p noxerve-runtime --lib "
    "mesh::relay::listed::a_relay_whose_path_came_back_is_tried_again -- --exact",
    "via-alone-cuts": "! cargo test --release --locked -p noxerve-placement --lib "
    "relays::tests::a_stale_dialled_flag_still_reaches_the_member_through_a_link_it_leaves_out -- --exact",
    "list-bounds-the-last-relay": "! cargo test --release --locked -p noxerve-placement --lib "
    "relays::tests::the_last_relay_tries_the_members_a_full_list_leaves_out -- --exact",
    "lists-a-subset": "! cargo test --release --locked -p noxerve-placement --lib "
    "relays::tests::a_member_that_accepted_no_link_lists_every_link_it_holds -- --exact",
    "unlinked-past-the-round": "! cargo test --release --locked -p noxerve-runtime --lib "
    "machines::links::tests::a_member_stays_unlinked_until_the_next_round_or_news_of_it -- --exact",
    "unlinked-past-news": "! cargo test --release --locked -p noxerve-runtime --lib "
    "machines::links::tests::a_member_stays_unlinked_until_the_next_round_or_news_of_it -- --exact",
    "address-past-the-round": "! cargo test --release --locked -p noxerve-runtime --lib "
    "machines::links::tests::a_failed_address_is_dialed_again_from_the_next_round -- --exact",
    "leaver-rests-on": "! cargo test --release --locked -p noxerve-runtime --lib "
    "machines::leave::tests::a_worker_is_tried_three_times_before_the_leave_ends_without_it -- --exact",
    "doubt-unheard": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::a_stream_moves_on_from_a_relay_that_stands_still_once_it_is_suspected",
    "opener-unheard": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::a_stream_moves_on_from_a_relay_that_stands_still_once_it_is_suspected",
    "asks-after-the-end": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::an_open_that_ended_asks_no_candidate_any_more",
    "a-turn-each": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::relayed::callers_to_one_member_share_one_open",
    "open-outlives-panic": "! cargo test --release --locked -p noxerve-runtime --lib "
    "mesh::relay::tests::an_open_that_panics_leaves_no_open_behind -- --exact",
    "ask-unread-refusal": "! cargo test --release --locked -p noxerve-runtime --lib "
    "joining::tests::a_refusal_that_closed_the_link_before_the_request_is_the_answer -- --exact",
    "hello-before-admission": "! cargo test --release --locked -p noxerve-runtime --test proofs "
    "a_peer_that_is_not_admitted_learns_nothing_of_the_worker -- --exact",
    "raw-secret": "! cargo test --release --locked -p noxerve-runtime --test proofs "
    "the_secret_never_crosses_the_link -- --exact",
    "replayable-proof": "! cargo test --release --locked -p noxerve-runtime --test proofs "
    "a_proof_replayed_on_another_connection_is_refused -- --exact",
    "hello-before-admission-door": "! cargo test --release --locked -p noxerve-runtime "
    "--test proofs a_peer_that_is_not_admitted_learns_nothing_of_a_joining_worker -- --exact",
    "hello-before-admission-relayed": "! cargo test --release --locked -p noxerve-runtime --lib "
    "mesh::relay::tests::admission::the_end_of_a_relayed_link_greets_only_a_peer_it_admits "
    "-- --exact",
    "superseded-from-anyone": "! cargo test --release --locked -p noxerve-runtime --test proofs "
    "only_an_admitted_worker_can_say_that_a_later_start_passed_this_one -- --exact",
    "start-gone-from-anyone": "! cargo test --release --locked -p noxerve-runtime --lib "
    "joining::tests::only_an_admitted_worker_can_say_that_a_start_left -- --exact",
    "proof-without-side": "! cargo test --release --locked -p noxerve-runtime --test proofs "
    "a_proof_sent_back_as_the_other_side_is_refused -- --exact",
    # The side alone keeps a proof from being sent back, so no reflection
    # finds this one: the proof's binding to its prover does.
    "proof-without-prover": "! cargo test --release --locked -p noxerve-runtime --lib "
    "secret::tests::a_proof_is_bound_to_its_connection_and_its_prover -- --exact",
    # In the dev profile, whose line tables the depth check reads.
    "pass-on-module": "cargo test --locked -p noxerve-runtime --lib "
    "sim::tests::depth::hot_paths_are_shallow -- --exact 2>&1 "
    "| grep 'call: callables.rs:[0-9]* is on the path and in no module'",
    "pass-on-declared-module": "cargo test --locked -p noxerve-runtime --lib "
    "sim::tests::depth::hot_paths_are_shallow -- --exact 2>&1 "
    "| grep 'call: depth 5 is over the limit of 4: sdk > wit > host > replicas > mesh'",
    "deep-path-added": "sh .github/deep-paths.sh HEAD 2>&1 | grep 'call: not listed at HEAD'",
    "path-dropped": "sh .github/deep-paths.sh HEAD 2>&1 "
    "| grep 'register-read: measured at HEAD and no longer'",
    "heard-before": "! cargo test --release --locked -p noxerve-runtime --lib machines::calls::"
    "tests::the_last_attempt_waits_for_a_worker_heard_since_the_call_went_into_doubt -- --exact",
    "since-moved-on": "! cargo test --release --locked -p noxerve-runtime --lib machines::calls::"
    "tests::the_last_attempt_takes_news_from_when_it_became_due -- --exact",
    "due-after-unsent": "! cargo test --release --locked -p noxerve-runtime --lib machines::calls::"
    "tests::an_attempt_that_never_went_out_leaves_the_last_one_not_due -- --exact",
    "ignores-call-deadline": "! NOXERVE_SIM_SEEDS=1 cargo test --release --locked "
    "-p noxerve-runtime --lib -- --exact "
    "sim::tests::deadlines::a_component_call_ends_by_the_deadline_the_component_gives",
    "waits-past-deadline": "! cargo test --release --locked -p noxerve-runtime --lib machines::sim::"
    "tests::a_call_that_waits_for_news_that_never_comes_ends_at_its_deadline -- --exact",
    "shared-cache-dir": "! cargo test --release --locked -p noxerve-runtime --lib "
    "host::isolation::tests::the_compiled_code_is_this_accounts_alone -- --exact",
    "two-services-one-host": "! cargo test --release --locked -p noxerve-runtime --lib "
    "host::isolation::tests::a_host_runs_workers_of_one_service_only -- --exact",
    "fine-clock": "! cargo test --release --locked -p noxerve-runtime --lib "
    "host::isolation::tests::a_guest_reads_time_in_steps -- --exact",
    "nonce-reuse": "! cargo test --release --locked -p cargo-noxerve --test nonces "
    "nonces_that_come_back_are_refused_after_a_restart -- --exact",
}

# By name: the test that finds the bug.
TESTS = {
    "never-yield": "contention::tests::the_first_ranked_proposer_never_yields",
    "bids-past-a-newer-round": "contention::tests::a_wait_ends_when_the_round_resolves_or_after_patience",
    "unread-handover": "hold::tests::an_attempt_takes_a_late_handover_only_if_no_newer_epoch_exists",
    "back-names-newest": "hold::tests::a_contender_names_the_epoch_that_is_kept_for_the_member_it_tells",
    "hands-to-one-behind": "hold::tests::a_holder_gives_way_to_no_claim_from_behind_its_state_version",
    "takes-superseded": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "takes-while-behind": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "releases-successors-epoch": "hold::tests::a_former_holder_never_releases_its_successors_epoch",
    "asks-a-refuser-once": "hold::tests::a_confirm_round_asks_every_voter_again",
    "heeds-older-refusal": "hold::tests::a_holder_ignores_a_refusal_of_its_own_older_confirm",
    "stops-on-a-newer-token": "hold::tests::a_rival_that_never_won_does_not_stop_the_holder",
    "tag-without-incarnation": "register::tests::a_restarted_writer_never_reuses_a_tag",
    "reply-to-earlier-start": "register::tests::a_reply_to_an_earlier_incarnation_is_ignored",
    "finishes-without-notice": "register::tests::"
    "a_compare_and_set_that_mismatches_a_chosen_value_tells_the_replicas_its_round_is_over",
    "ignores-claims": "epoch::tests::the_operation_that_contends_for_longer_goes_first",
    "waits-for-false-claims": "epoch::tests::a_false_claim_is_not_waited_for",
    "ballot-without-operation": "epoch::tests::operations_of_one_worker_never_share_a_ballot",
    "largest-epoch-for-value": "epoch::tests::a_passed_round_does_not_swap",
}

# The bugs that `ONCE` in tests/bus.rs has seeds for.
SEEDED = [
    "ignores-claims",
    "ballot-without-operation",
    "heeds-older-refusal",
    "largest-epoch-for-value",
]

SWITCH = '''
/// Whether the planted bug `name` is on: see crates/noxerve-check/plants.py.
#[doc(hidden)]
pub fn planted(name: &str) -> bool {
    static ON: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ON.get_or_init(|| std::env::var("NOXERVE_PLANTED").ok())
        .as_deref()
        == Some(name)
}
'''


def main():
    found = TESTS.keys() | CHECKS.keys()
    if PLANTS.keys() != found or TESTS.keys() & CHECKS.keys():
        sys.exit(f"without a test or a place: {PLANTS.keys() ^ found}")
    if sys.argv[1:] == ["--tests"]:
        print("\n".join(f"{name} {test}" for name, test in TESTS.items()))
        return
    if sys.argv[1:] == ["--checks"]:
        print("\n".join(f"{name} {check}" for name, check in CHECKS.items()))
        return
    if sys.argv[1:] == ["--seeded"]:
        print("\n".join(SEEDED))
        return
    texts = {}
    for name, places in PLANTS.items():
        for file, old, new in places:
            text = texts.get(file) or (ROOT / file).read_text()
            if text.count(old) != 1:
                sys.exit(f"{name}: {file} has its place {text.count(old)} times: {old!r}")
            texts[file] = text.replace(old, new)
    roots = (REPLICATION, MEMBERSHIP, RUNTIME, PLACEMENT)
    for root in tuple(crate + "lib.rs" for crate in roots) + (TOOL + "main.rs",):
        texts[root] = (ROOT / root).read_text() + SWITCH
    for file, text in texts.items():
        (ROOT / file).write_text(text)


if __name__ == "__main__":
    main()
