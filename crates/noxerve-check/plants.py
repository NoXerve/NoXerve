#!/usr/bin/env python3
"""Plants the bugs that the simulation bus once found, for CI.

Each bug names the test in noxerve-replication that finds it for sure, or
a check of its own that ends well only if it finds the bug. CI plants the
bugs again and checks that those tests fail, and those checks end well,
each on its bug. A
stored seed of the bus tests something only as long as the code draws the
same numbers under it, so CI also checks that the seeds in `tests/bus.rs`
still find theirs.

    plants.py --plant all
                        plants every bug in the working tree, each behind
                        its name: NOXERVE_PLANTED=<name> turns it on
    plants.py --plant <name>...
                        plants only the bugs named
    plants.py --tests   prints each bug with the package and the test
                        that find it
    plants.py --checks  prints each bug with the check that finds it
    plants.py --seeded  prints the bugs that the bus has seeds for
    plants.py --models  prints each bug that a model finds, with the
                        model's test target
    plants.py --costs   prints each bug that only costs show, with a
                        promise of the costs check that it breaks: a run
                        of the workflow costs.yml with the input
                        planted=<name> checks it

It fails, and changes nothing, when a place to plant in is gone, or on an
argument it does not know; without `--plant` it changes nothing. It never
runs on a tree that is kept: `git checkout crates .github` removes the bugs
again.
"""

import argparse
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
REPLICATION = "crates/noxerve-replication/src/"
EPOCH = REPLICATION + "epoch/operation.rs"
HOLD = REPLICATION + "hold.rs"
KEEP = REPLICATION + "hold/keep.rs"
ATTEMPT = REPLICATION + "hold/attempt.rs"
UNRELEASED = REPLICATION + "hold/unreleased.rs"
WAIT = REPLICATION + "hold/wait.rs"
NAMED = REPLICATION + "hold/named.rs"
VOTES = REPLICATION + "hold/votes.rs"
REGISTER = REPLICATION + "register.rs"
REACH = "crates/noxerve-runtime/src/mesh/reach.rs"
MEMBERSHIP = "crates/noxerve-membership/src/"
VERDICT = MEMBERSHIP + "verdict.rs"
RUNTIME = "crates/noxerve-runtime/src/"
PLACEMENT = "crates/noxerve-placement/src/"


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
            KEEP,
            "if *unconfirmed {",
            f"if *unconfirmed && !{on('asks-a-refuser-once')} {{",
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
    "keeps-waiting": [
        (
            ATTEMPT,
            "|| self.reach() < self.config.quorum() {",
            f"|| (self.reach() < self.config.quorum() && !{on('keeps-waiting')}) {{",
        ),
        (
            HOLD,
            "} else if self.reach() < quorum {",
            f"}} else if self.reach() < quorum && !{on('keeps-waiting')} {{",
        ),
        (
            ATTEMPT,
            "        let open = std::mem::take(&mut self.open);\n",
            "        let open = std::mem::take(&mut self.open);\n"
            f"        if {on('keeps-waiting')} {{ return Vec::new(); }}\n",
        ),
        (
            HOLD,
            "true => vec![Output::Withdraw(from, reply.round())],",
            f"true if !{on('keeps-waiting')} => vec![Output::Withdraw(from, reply.round())],\n"
            "                true => Vec::new(),",
        ),
    ],
    "names-past-a-grant": [
        (
            WAIT,
            "if !durable.released && (durable.holder",
            f"if !durable.released && !{on('names-past-a-grant')} && (durable.holder",
        )
    ],
    "names-past-a-new-grant": [
        (
            WAIT,
            "|| before.released) =>",
            f"|| (before.released && !{on('names-past-a-new-grant')})) =>",
        )
    ],
    "forgets-a-pre-vote-let-go": [
        (
            WAIT,
            ".chain(w.answered.get(&from))",
            f".chain(w.answered.get(&from).filter(|_| !{on('forgets-a-pre-vote-let-go')}))",
        )
    ],
    "probe-kept-waiting": [
        (
            WAIT,
            "        if probe {",
            f"        if probe && !{on('probe-kept-waiting')} {{",
        )
    ],
    "older-pre-vote-replaces": [
        (
            WAIT,
            "            .any(|r| r > round)\n        {",
            f"            .any(|r| r > round)\n            && !{on('older-pre-vote-replaces')}\n        {{",
        )
    ],
    "keeps-a-let-go-epoch-it-is-told-of": [
        (
            HOLD,
            "if let Some(token) = kept.filter(|_| fresh.is_none()) {",
            f"if let Some(token) = kept.filter(|_| fresh.is_none() && !{on('keeps-a-let-go-epoch-it-is-told-of')}) {{",
        )
    ],
    "keeps-a-let-go-epoch-named-to-a-later-one": [
        (
            HOLD,
            "                        if token > Stamp::default()\n",
            f"                        if !{on('keeps-a-let-go-epoch-named-to-a-later-one')} && token > Stamp::default()\n",
        )
    ],
    "tells-a-named-holder-once": [
        (
            HOLD,
            "if pre_vote && round.held_by.get(&holder).is_none_or(|&k| highest > k) {",
            "if pre_vote\n                && round.held_by.get(&holder).is_none_or(|&k| highest > k)\n"
            f"                && !({on('tells-a-named-holder-once')} && round.held_by.contains_key(&holder))\n"
            "            {",
        )
    ],
    "asks-before-making-way": [
        (
            HOLD,
            "                            && mine > Stamp::default() =>\n                    {\n                        self.claims.insert",
            f"                            && mine > Stamp::default()\n                            && !{on('asks-before-making-way')} =>\n                    {{\n                        self.claims.insert",
        )
    ],
    "reach-forgets-a-voter-back": [
        (
            KEEP,
            "        self.unreached.remove(&voter);\n        if let State::Holding {",
            f"        if !{on('reach-forgets-a-voter-back')} || self.is_idle() {{\n            self.unreached.remove(&voter);\n        }}\n        if let State::Holding {{",
        )
    ],
    "late-no-way-counts": [
        (
            VOTES,
            "        if current.answered(voter) || current.waits.contains(&voter) {",
            f"        if !{on('late-no-way-counts')}\n            && (current.answered(voter) || current.waits.contains(&voter))\n        {{",
        ),
        (
            VOTES,
            "        if current.backed.remove(&voter) {\n            return self.ask([voter]);\n        }\n        current.lost.insert(voter);\n        self.tally(false)",
            f"        if !{on('late-no-way-counts')} && current.backed.remove(&voter) {{\n            return self.ask([voter]);\n        }}\n        current.lost.insert(voter);\n        self.tally(false)",
        ),
        (
            HOLD,
            "let answered = |v: &&WorkerId| round.answered(**v) || round.waits.contains(*v);",
            f"let answered = |v: &&WorkerId| {{\n            !{on('late-no-way-counts')} && (round.answered(**v) || round.waits.contains(*v))\n        }};",
        ),
    ],
    "tells-no-heard-member": [
        (
            ATTEMPT,
            "        match round.held_by.get(&holder) {\n            Some(&kept) => self.back_to",
            f"        match round.held_by.get(&holder).filter(|_| !{on('tells-no-heard-member')}) {{\n            Some(&kept) => self.back_to",
        )
    ],
    "tells-no-new-rank": [
        (
            ATTEMPT,
            "                match round.held_by.get(&holder) {\n                    Some(&kept) => self.back_to(&BTreeMap::from([(holder, kept)])),",
            f"                match round.held_by.get(&holder).filter(|_| !{on('tells-no-new-rank')}) {{\n                    Some(&kept) => self.back_to(&BTreeMap::from([(holder, kept)])),",
        )
    ],
    "tells-every-new-rank": [
        (
            RUNTIME + "hold/told.rs",
            "        !self.ranks.get(&member).is_some_and(made_way)",
            f"        {on('tells-every-new-rank')} || !self.ranks.get(&member).is_some_and(made_way)",
        )
    ],
    "keeps-what-it-told-across-a-reopen": [
        (
            RUNTIME + "hold/told.rs",
            "        self.ranks.remove(&member);",
            f"        if !{on('keeps-what-it-told-across-a-reopen')} {{\n            self.ranks.remove(&member);\n        }}",
        )
    ],
    "dials-no-voter": [
        (
            RUNTIME + "machines/links.rs",
            "            if !served && !self.barred.contains(&id) {",
            f"            if !served && !self.barred.contains(&id) && !{on('dials-no-voter')} {{",
        )
    ],
    "reads-its-own-via-from-membership": [
        (
            REACH,
            "        let last = self.own_via();",
            "        let last = if noxerve_replication::planted(\"reads-its-own-via-from-membership\") {\n"
            "            self.member_via(self.me)\n"
            "        } else {\n"
            "            self.own_via()\n"
            "        };",
        )
    ],
    "votes-for-an-unseen-successor": [
        (
            HOLD,
            "            Some(_) if !seen => Vote {",
            f"            Some(_) if !seen && !{on('votes-for-an-unseen-successor')} => Vote {{",
        )
    ],
    "counts-out-on-a-closed-link": [
        (
            ATTEMPT,
            "                _ => Vec::new(),\n            };\n        }\n        Vec::new()\n    }",
            "                _ => Vec::new(),\n            };\n        }\n"
            f"        if {on('counts-out-on-a-closed-link')} {{\n"
            "            self.apart.insert(member);\n"
            "            self.mark_apart();\n"
            "            return self.make_way_for_unreleased();\n"
            "        }\n        Vec::new()\n    }",
        )
    ],
    "ignores-members-apart": [
        (
            UNRELEASED,
            "        if apart == self.apart {",
            f"        if apart == self.apart || {on('ignores-members-apart')} {{",
        )
    ],
    "frees-the-naming-when-its-member-makes-way": [
        (
            WAIT,
            "    fn keep_place(&mut self, from: WorkerId, link: u64, request: &HoldRequest, reply: &HoldReply) {\n",
            "    fn keep_place(&mut self, from: WorkerId, link: u64, request: &HoldRequest, reply: &HoldReply) {\n"
            f"        if {on('frees-the-naming-when-its-member-makes-way')} {{\n            return;\n        }}\n",
        )
    ],
    "a-late-release-takes-a-newer-place": [
        (
            WAIT,
            "        let newer = self.kept_round(from).is_some_and(|r| r > round);\n",
            "        let newer = self.kept_round(from).is_some_and(|r| r > round)\n"
            f"            && !{on('a-late-release-takes-a-newer-place')};\n",
        )
    ],
    "keeps-a-voter-unreleased": [
        (
            UNRELEASED,
            "        if !names {\n            self.unreleased.remove(&voter);",
            f"        if !names && !{on('keeps-a-voter-unreleased')} {{\n            self.unreleased.remove(&voter);",
        )
    ],
    "counts-an-older-back-as-kept": [
        (
            HOLD,
            "|| (s < token && self.kept_for.is_empty())",
            f"|| (s < token && self.kept_for.is_empty() && !{on('counts-an-older-back-as-kept')})",
        )
    ],
    "keeps-for-a-lost-claim": [
        (
            ATTEMPT,
            "if self.wish != Wish::Hold {\n            return Vec::new();\n        }\n        let fresh",
            f"if self.wish != Wish::Hold || {on('keeps-for-a-lost-claim')} {{\n            return Vec::new();\n        }}\n        let fresh",
        )
    ],
    "attempt-deadline": [
        (
            KEEP,
            "            false if self.is_stalled() => self.unstall(),\n",
            "            false if self.is_stalled() => self.unstall(),\n"
            f"            false if {on('attempt-deadline')} && self.is_attempting() => self.fail_attempt(false),\n",
        )
    ],
    "asks-waiters-again": [
        (
            KEEP,
            "            false => Vec::new(),\n",
            f"            false if {on('asks-waiters-again')} && matches!(self.state, State::PreVote {{ .. }}) => {{\n"
            "                let waits = self.round_mut().map(|r| r.waits.clone()).unwrap_or_default();\n"
            "                self.ask(waits)\n"
            "            }\n"
            "            false => Vec::new(),\n",
        )
    ],
    "asks-past-a-kept-epoch": [
        (
            HOLD,
            "                if mine > 0\n                    && mine + yes >= quorum",
            f"                if mine > 0\n                    && !{on('asks-past-a-kept-epoch')}\n                    && mine + yes >= quorum",
        )
    ],
    "keeps-an-asked-epoch": [
        (
            HOLD,
            "                let last = self.release_token(token);\n                out.extend(self.start_release(last, None));",
            "                let last = self.release_token(token);\n"
            f"                if !{on('keeps-an-asked-epoch')} {{\n"
            "                    out.extend(self.start_release(last, None));\n"
            "                }",
        )
    ],
    "releases-a-claimed-epoch": [
        (
            HOLD,
            "if !claimed.is_empty()\n                    && !yields",
            f"if !claimed.is_empty()\n                    && !{on('releases-a-claimed-epoch')}\n                    && !yields",
        )
    ],
    "keeps-a-behind-waiter-silent": [
        (
            WAIT,
            "        let (w, round, _) = behind?;",
            f"        let (w, round, _) = behind.filter(|_| !{on('keeps-a-behind-waiter-silent')})?;",
        )
    ],
    "drops-a-newer-pre-vote-on-a-grant": [
        (
            WAIT,
            "                && round < request.round()",
            f"                && ({on('drops-a-newer-pre-vote-on-a-grant')} || round < request.round())",
        )
    ],
    "drops-any-pre-vote-on-a-close": [
        (
            WAIT,
            "        if self.waiting.links.get(&from) != Some(&link) {",
            f"        if !{on('drops-any-pre-vote-on-a-close')} && self.waiting.links.get(&from) != Some(&link) {{",
        )
    ],
    "retries-at-once": [
        (
            ATTEMPT,
            "        let wants = self.wish == Wish::Hold && !self.stalled && self.made_way_at.is_empty();",
            "        let wants = self.wish == Wish::Hold\n"
            "            && !self.stalled\n"
            f"            && (self.made_way_at.is_empty() || {on('retries-at-once')});",
        )
    ],
    "grants-past-a-naming": [
        (
            HOLD,
            "        if let Some(holder) = self.named_before(from)\n            && self.check(from, version).is_ok()",
            "        if let Some(holder) = self.named_before(from)\n"
            f"            && !{on('grants-past-a-naming')}\n"
            "            && self.check(from, version).is_ok()",
        )
    ],
    "confirms-past-a-naming": [
        (
            HOLD,
            "                    // over a link that closed, would hold it again.\n"
            "                    self.grant_unless_named(from, round, token, version)",
            "                    // over a link that closed, would hold it again.\n"
            f"                    if {on('confirms-past-a-naming')} {{\n"
            "                        self.grant(from, round, token, version)\n"
            "                    } else {\n"
            "                        self.grant_unless_named(from, round, token, version)\n"
            "                    }",
        )
    ],
    "answers-a-pre-vote-on-release": [
        (
            WAIT,
            "            Some((n, round, _)) if n == holder && !durable.released => {",
            f"            Some((n, round, _)) if n == holder && (!durable.released || {on('answers-a-pre-vote-on-release')}) => {{",
        )
    ],
    "keeps-a-naming-past-its-release": [
        (
            WAIT,
            "                && let Some(older) = self.kept_round(from).filter(|&r| r < round)",
            "                && let Some(older) = self.kept_round(from).filter(|&r| r < round)\n"
            f"                && !{on('keeps-a-naming-past-its-release')}",
        )
    ],
    "names-past-a-holder-alive-again": [
        (
            HOLD,
            "                if self.dead.remove(&member)\n",
            f"                if self.dead.remove(&member) && !{on('names-past-a-holder-alive-again')}\n",
        )
    ],
    "keeps-claims-after-giving-up": [
        (
            HOLD,
            "        if self.holding().is_none() {\n            self.claims.clear();",
            f"        if self.holding().is_none() && !{on('keeps-claims-after-giving-up')} {{\n            self.claims.clear();",
        )
    ],
    "releases-once-past-its-quorum": [
        (
            UNRELEASED,
            "Some((round, token)) if self.lost_releases.remove(&voter) => {",
            f"Some((round, token)) if self.lost_releases.remove(&voter) && !{on('releases-once-past-its-quorum')} => {{",
        )
    ],
    "stores-a-refused-release": [
        (
            HOLD,
            "        if successor.is_none() && token > d.highest && self.named_before(from).is_some() {",
            "        if successor.is_none()\n"
            "            && token > d.highest\n"
            "            && self.named_before(from).is_some()\n"
            f"            && !{on('stores-a-refused-release')}\n"
            "        {",
        )
    ],
    "makes-way-where-withdrawn": [
        (
            NAMED,
            "        if self.made_way_at.is_empty() || spoke {",
            f"        if self.made_way_at.is_empty() || (spoke && !{on('makes-way-where-withdrawn')}) {{",
        )
    ],
    "keeps-a-way-made-when-granted": [
        (
            HOLD,
            "        self.made_way_at.clear();\n        self.state = State::Holding {",
            f"        if !{on('keeps-a-way-made-when-granted')} {{\n            self.made_way_at.clear();\n        }}\n        self.state = State::Holding {{",
        )
    ],
    "releases-where-refused-named": [
        (
            NAMED,
            "        } = &mut self.state\n        {\n            out.retain(",
            f"        }} = &mut self.state\n            && !{on('releases-where-refused-named')}\n        {{\n            out.retain(",
        )
    ],
    "tells-a-holder-again-never": [
        (
            HOLD,
            "                round.waits.contains(v)\n                    && !round.retold.contains(v)",
            "                round.waits.contains(v)\n"
            f"                    && !{on('tells-a-holder-again-never')}\n"
            "                    && !round.retold.contains(v)",
        )
    ],
    "tells-a-holder-once": [
        (
            WAIT,
            "        if self.heard.as_ref().is_none_or(|&(h, _)| h != holder) {",
            "        if self.heard.as_ref().is_none_or(|&(h, _)| {\n"
            f"            h != holder && !({on('tells-a-holder-once')} && h.0 == holder.0)\n"
            "        }) {",
        )
    ],
    "tells-a-holder-to-the-best-alone": [
        (
            WAIT,
            "        let best = match before.is_empty() {",
            f"        let best = match before.is_empty() || {on('tells-a-holder-to-the-best-alone')} {{",
        )
    ],
    "tells-waiters-no-holder": [
        (
            WAIT,
            "        let holder = self.holding()?.worker;\n        let open: Vec<WorkerId>",
            "        let holder = self.holding()?.worker;\n"
            f"        if {on('tells-waiters-no-holder')} {{\n"
            "            return None;\n"
            "        }\n"
            "        let open: Vec<WorkerId>",
        )
    ],
    "lets-a-replaced-naming-go": [
        (
            WAIT,
            "                    Some((n, r, v)) => self.waiting.reopen(n, r, v),",
            "                    Some((n, r, v)) => {\n"
            "                        self.waiting.reopen(n, r, v);\n"
            f"                        if {on('lets-a-replaced-naming-go')} {{\n"
            "                            self.waiting.open.remove(&n);\n"
            "                            self.waiting.let_go(n, r);\n"
            "                        }\n"
            "                    }",
        )
    ],
    "withdrawn-pre-vote-waits": [
        (
            WAIT,
            "if (w.withdrawn.get(&from).into_iter())",
            f"if (w.withdrawn.get(&from).filter(|_| !{on('withdrawn-pre-vote-waits')}).into_iter())",
        )
    ],
    "keeps-a-finished-round-open": [
        (
            HOLD,
            "            return match open && !stays {",
            f"            return match open && !stays && !{on('keeps-a-finished-round-open')} {{",
        )
    ],
    "answers-no-later-claim": [
        (
            HOLD,
            "match claims && rank > self.rank {",
            f"match claims && rank > self.rank && !{on('answers-no-later-claim')} {{",
        )
    ],
    "waits-for-a-better-claim": [
        (
            HOLD,
            "if claims && rank < self.rank && mine > Stamp::default() =>",
            "if claims && rank < self.rank && mine > Stamp::default()\n"
            f"                            && !{on('waits-for-a-better-claim')} =>",
        )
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

# By name: the model that finds the bug, as the test target of
# noxerve-check whose ignored test `a_planted_bug_is_found` finds it.
MODELS = {
    "votes-for-an-unseen-successor": "waits_model",
    "keeps-a-voter-unreleased": "waits_model",
    "ignores-members-apart": "waits_model",
    "names-past-a-holder-alive-again": "waits_model",
    "keeps-waiting": "waits_model",
    "names-past-a-grant": "waits_model",
    "waits-for-a-better-claim": "waits_model",
    "drops-any-pre-vote-on-a-close": "waits_model",
    "probe-kept-waiting": "waits_model",
    "older-pre-vote-replaces": "waits_model",
    "late-no-way-counts": "waits_model",
    "withdrawn-pre-vote-waits": "waits_model",
    "tells-a-holder-once": "waits_model",
    "keeps-a-way-made-when-granted": "hold_model",
    "makes-way-where-withdrawn": "waits_model",
    "tells-waiters-no-holder": "waits_model",
    "asks-past-a-kept-epoch": "hold_model",
}

# By name: a promise of crates/noxerve-runtime/src/sim/tests/costs/promises.rs
# that the bug breaks, for a bug that costs messages and not the hold.
COSTS = {
    "counts-out-on-a-closed-link": "hold, replaced after a crash: asked after/frames",
    "attempt-deadline": "hold, replaced after a crash: asked after/frames",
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
# nothing; and a catch-up that waits no more for a listed worker that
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
            RUNTIME + "mesh/relay.rs",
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

# Depth: a module that only passes a peer call on to the mesh is a layer
# more on the hot path of a call (docs/foundations.md, "Depth and span"):
# one in no layer yet, and one of a declared layer, which takes the call
# over the limit.
PASSES_ON = (
    "\n"
    "pub(crate) mod passes_on {\n"
    "    use std::sync::Arc;\n\n"
    "    #[allow(clippy::too_many_arguments)]\n"
    "    pub(crate) async fn peer_call(\n"
    "        mesh: &Arc<crate::mesh::Mesh>,\n"
    "        target: noxerve_placement::WorkerId,\n"
    "        function: &str,\n"
    "        args: Vec<noxerve_datatype::Value>,\n"
    "        handles: Vec<crate::callables::Handle>,\n"
    "        caller: Option<&crate::credentials::Caller>,\n"
    "        pedigree: crate::pedigree::Pedigree,\n"
    "    ) -> crate::mesh::Answer {\n"
    "        mesh.peer_call(target, function, args, handles, caller, pedigree).await\n"
    "    }\n"
    "}\n"
)


def passed_on(module):
    return (
        f"crate::{module}::passes_on::peer_call(\n"
        "                &self.mesh,\n"
        "                target,\n"
        "                &function,\n"
        "                args,\n"
        "                handles,\n"
        "                self.caller.as_deref(),\n"
        "                pedigree,\n"
        "            )\n"
        "            .await\n"
    )


PLANTS |= {
    "pass-on-layer": [
        (
            RUNTIME + "callables.rs",
            "use crate::serve::Job;\n",
            "use crate::serve::Job;\n" + PASSES_ON,
        ),
        (
            RUNTIME + "host/guest.rs",
            "        let answer = self\n            .mesh\n            .peer_call(\n",
            f"        let answer = if {on('pass-on-layer')} {{\n"
            "            " + passed_on("callables") +
            f"        }} else if {on('pass-on-declared-layer')} {{\n"
            "            " + passed_on("replicas") +
            "        } else {\n"
            "            self\n            .mesh\n            .peer_call(\n",
        ),
        (
            RUNTIME + "host/guest.rs",
            "                pedigree,\n            )\n            .await;\n        self.answer(answer)\n    }\n\n    async fn call_any(",
            "                pedigree,\n            )\n            .await\n        };\n        self.answer(answer)\n    }\n\n    async fn call_any(",
        ),
    ],
    "pass-on-declared-layer": [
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
    "pass-on-layer": "cargo test --locked -p noxerve-runtime --lib "
    "sim::tests::depth::hot_paths_are_shallow -- --exact 2>&1 "
    "| grep 'call: callables.rs:[0-9]* is on the path and in no layer'",
    "pass-on-declared-layer": "cargo test --locked -p noxerve-runtime --lib "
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
    "waits-past-deadline": "! cargo test --release --locked -p noxerve-runtime --lib machines::sim::"
    "tests::a_call_that_waits_for_news_that_never_comes_ends_at_its_deadline -- --exact",
}

# By name: the test that finds the bug, a library test of
# noxerve-replication unless IN_RUNTIME names it.
TESTS = {
    "a-late-release-takes-a-newer-place": "hold::tests::place::a_late_release_leaves_a_newer_pre_vote_of_its_member_waiting",
    "reads-its-own-via-from-membership": "mesh::relay::tests::a_worker_sees_a_path_through_a_relay_its_own_via_names",
    "votes-for-an-unseen-successor": "hold::tests::a_voter_refuses_a_handover_to_a_successor_it_sees_no_path_from",
    "keeps-a-voter-unreleased": "hold::tests::a_candidate_makes_way_while_a_voter_keeps_an_unreleased_epoch",
    "counts-out-on-a-closed-link": "hold::tests::a_candidate_makes_way_for_a_holder_out_of_reach_not_for_a_closed_link",
    "frees-the-naming-when-its-member-makes-way": "hold::tests::place::a_member_that_makes_way_keeps_its_place_at_a_voter_that_took_its_release",
    "ignores-members-apart": "hold::tests::a_candidate_makes_way_for_a_holder_out_of_reach_not_for_a_closed_link",
    "counts-an-older-back-as-kept": "hold::tests::a_contender_keeps_its_epoch_for_a_handover_after_a_back_of_an_older_one",
    "keeps-for-a-lost-claim": "hold::tests::a_contender_whose_claim_found_no_way_releases_the_epoch_it_kept",
    "forgets-a-pre-vote-let-go": "hold::tests::waits::a_late_pre_vote_of_a_member_told_it_holds_waits_nowhere",
    "names-past-a-new-grant": "hold::tests::waits::a_voter_names_nobody_once_a_member_that_released_holds_again",
    "never-yield": "contention::tests::the_first_ranked_proposer_never_yields",
    "unread-handover": "hold::tests::an_attempt_takes_a_late_handover_only_if_no_newer_epoch_exists",
    "back-names-newest": "hold::tests::a_contender_names_the_epoch_that_is_kept_for_the_member_it_tells",
    "hands-to-one-behind": "hold::tests::a_holder_gives_way_to_no_claim_from_behind_its_state_version",
    "takes-superseded": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "takes-while-behind": "hold::tests::a_successor_refuses_a_handover_it_cannot_act_on",
    "releases-successors-epoch": "hold::tests::a_former_holder_never_releases_its_successors_epoch",
    "asks-a-refuser-once": "hold::tests::an_unconfirmed_holder_asks_again_also_those_that_refused",
    "heeds-older-refusal": "hold::tests::a_holder_ignores_a_refusal_of_its_own_older_confirm",
    "keeps-a-let-go-epoch-it-is-told-of": "hold::tests::waits::a_candidate_releases_again_its_own_epoch_a_voter_kept",
    "keeps-a-let-go-epoch-named-to-a-later-one": "hold::tests::waits::a_waiting_candidate_releases_again_its_epoch_named_to_a_later_one",
    "tells-a-named-holder-once": "hold::tests::waits::a_holder_named_with_a_newer_epoch_is_told_again",
    "asks-before-making-way": "hold::tests::waits::an_idle_candidate_makes_way_for_a_better_claim_before_it_asks",
    "waits-for-a-better-claim": "hold::tests::waits::a_waiting_candidate_releases_again_an_epoch_a_voter_missed",
    "keeps-a-behind-waiter-silent": "hold::tests::waits::a_better_waiter_that_is_behind_hears_so_while_the_voter_names_another",
    "drops-a-newer-pre-vote-on-a-grant": "hold::tests::waits::a_late_grant_of_an_older_attempt_leaves_a_newer_pre_vote_waiting",
    "drops-any-pre-vote-on-a-close": "hold::tests::waits::the_close_of_an_older_link_leaves_a_pre_vote_of_a_newer_one_waiting",
    "lets-a-replaced-naming-go": "hold::tests::waits::a_better_ranked_member_is_named_at_once",
    "retries-at-once": "hold::tests::told::a_candidate_refused_by_a_better_naming_asks_again_only_once_the_voter_says_more",
    "grants-past-a-naming": "hold::tests::told::a_voter_that_names_a_member_grants_only_that_one",
    "confirms-past-a-naming": "hold::tests::told::a_voter_that_names_a_member_takes_no_confirm_of_another_as_a_grant",
    "names-past-a-holder-alive-again": "hold::tests::told::a_holder_taken_for_dead_by_mistake_holds_again_for_the_waiters",
    "answers-a-pre-vote-on-release": "hold::tests::told::a_holder_that_asks_again_before_its_release_comes_stays_named",
    "keeps-a-naming-past-its-release": "hold::tests::told::a_release_ends_the_naming_of_an_older_pre_vote_of_its_member",
    "stores-a-refused-release": "hold::tests::told::a_voter_that_names_a_member_grants_only_that_one",
    "makes-way-where-withdrawn": "hold::tests::told::a_candidate_makes_no_way_at_a_voter_that_spoke_again",
    "keeps-a-way-made-when-granted": "hold::tests::told::a_candidate_granted_despite_a_naming_does_not_make_way",
    "releases-where-refused-named": "hold::tests::told::a_candidate_refused_by_a_better_naming_asks_again_only_once_the_voter_says_more",
    "tells-a-holder-again-never": "hold::tests::a_candidate_tells_a_holder_again_when_a_voter_keeps_an_epoch_it_let_go",
    "tells-a-holder-once": "hold::tests::told::a_waiter_hears_of_a_holder_again_under_each_epoch",
    "tells-a-holder-to-the-best-alone": "hold::tests::told::each_waiter_that_ranks_before_a_new_holder_hears_of_it",
    "tells-waiters-no-holder": "hold::tests::told::each_waiter_that_ranks_before_a_new_holder_hears_of_it",
    "reach-forgets-a-voter-back": "hold::tests::stall::a_voter_back_during_a_release_counts_for_the_next_attempt",
    "late-no-way-counts": "hold::tests::stall::a_voter_that_answered_counts_in_reach_after_the_attempt",
    "answers-no-later-claim": "hold::tests::waits::a_later_claim_of_a_named_holder_is_answered_once",
    "keeps-a-finished-round-open": "hold::tests::a_candidate_ignores_foreign_and_repeated_replies",
    "tells-no-heard-member": "hold::tests::stall::a_claim_lost_before_a_way_is_back_is_sent_again",
    "tells-no-new-rank": "hold::tests::waits::a_waiting_candidate_tells_its_new_rank",
    "withdrawn-pre-vote-waits": "hold::tests::waits::a_pre_vote_of_a_withdrawn_round_that_comes_late_waits_nowhere",
    "attempt-deadline": "hold::tests::votes::a_vote_counts_however_late_it_comes",
    "asks-waiters-again": "hold::tests::stall::a_waiting_candidate_sends_nothing_while_nothing_changes",
    "asks-past-a-kept-epoch": "hold::tests::votes::a_successor_behind_asks_for_the_epoch_kept_for_it_and_lets_it_go",
    "keeps-an-asked-epoch": "hold::tests::a_member_that_holds_nothing_clears_what_a_voter_keeps_for_it",
    "releases-a-claimed-epoch": "hold::tests::a_contender_keeps_its_epoch_for_the_handover_it_asks_for",
    "stops-on-a-newer-token": "hold::tests::a_rival_that_never_won_does_not_stop_the_holder",
    "tag-without-incarnation": "register::tests::a_restarted_writer_never_reuses_a_tag",
    "reply-to-earlier-start": "register::tests::a_reply_to_an_earlier_incarnation_is_ignored",
    "ignores-claims": "epoch::tests::the_operation_that_contends_for_longer_goes_first",
    "waits-for-false-claims": "epoch::tests::a_false_claim_is_not_waited_for",
    "ballot-without-operation": "epoch::tests::operations_of_one_worker_never_share_a_ballot",
    "largest-epoch-for-value": "epoch::tests::a_passed_round_does_not_swap",
    "keeps-claims-after-giving-up": "hold::tests::a_member_handed_the_hold_owes_none_a_claim_it_heard_before_it_gave_up",
    "releases-once-past-its-quorum": "hold::tests::waits::a_release_lost_after_its_quorum_goes_again_when_the_voter_is_back",
    "tells-every-new-rank": "sim::tests::costs::lost::a_crashed_holder_costs_little_until_the_voters_know",
    "keeps-what-it-told-across-a-reopen": "hold::told::tests::a_back_lost_on_a_link_that_closed_is_told_again",
    "dials-no-voter": "sim::tests::voters::a_worker_cut_off_and_back_is_handed_the_hold",
}

# The bugs that `ONCE` in tests/bus.rs has seeds for.
# The bugs whose test is a library test of noxerve-runtime.
IN_RUNTIME = {
    "reads-its-own-via-from-membership",
    "tells-every-new-rank",
    "keeps-what-it-told-across-a-reopen",
    "dials-no-voter",
}

SEEDED = [
    "ignores-claims",
    "ballot-without-operation",
    "largest-epoch-for-value",
    "keeps-an-asked-epoch",
    "asks-past-a-kept-epoch",
    "drops-any-pre-vote-on-a-close",
    "lets-a-replaced-naming-go",
    "tells-a-holder-to-the-best-alone",
    "tells-waiters-no-holder",
    "tells-a-holder-once",
    "answers-a-pre-vote-on-release",
    "names-past-a-holder-alive-again",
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
    found = TESTS.keys() | MODELS.keys() | CHECKS.keys()
    if PLANTS.keys() != found or TESTS.keys() & CHECKS.keys():
        sys.exit(f"without a test or a place: {PLANTS.keys() ^ found}")
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    what = parser.add_mutually_exclusive_group(required=True)
    what.add_argument("--plant", nargs="+", metavar="NAME", help="the bugs to plant, or all")
    what.add_argument("--tests", action="store_true", help="print each bug, its package and its test")
    what.add_argument("--seeded", action="store_true", help="print the bugs the bus has seeds for")
    what.add_argument("--checks", action="store_true", help="print each bug and the check that finds it")
    what.add_argument("--models", action="store_true", help="print each bug and its model")
    what.add_argument("--costs", action="store_true", help="print each bug and the promise it breaks")
    args = parser.parse_args()
    if args.tests:
        for name, test in TESTS.items():
            package = "noxerve-runtime" if name in IN_RUNTIME else "noxerve-replication"
            print(f"{name} {package} {test}")
        return
    if args.checks:
        print("\n".join(f"{name} {check}" for name, check in CHECKS.items()))
        return
    if args.seeded:
        print("\n".join(SEEDED))
        return
    if args.models:
        print("\n".join(f"{name} {model}" for name, model in MODELS.items()))
        return
    if args.costs:
        print("\n".join(f"{name}: {promise}" for name, promise in COSTS.items()))
        return
    names = list(PLANTS) if args.plant == ["all"] else args.plant
    unknown = [n for n in names if n not in PLANTS]
    if unknown:
        parser.error(f"no such bug: {' '.join(unknown)}")
    texts = {}
    for name, places in ((n, PLANTS[n]) for n in names):
        for file, old, new in places:
            text = texts.get(file) or (ROOT / file).read_text()
            if text.count(old) != 1:
                sys.exit(f"{name}: {file} has its place {text.count(old)} times: {old!r}")
            texts[file] = text.replace(old, new)
    for crate in (REPLICATION, MEMBERSHIP, RUNTIME, PLACEMENT):
        lib = crate + "lib.rs"
        texts[lib] = (ROOT / lib).read_text() + SWITCH
    for file, text in texts.items():
        (ROOT / file).write_text(text)


main()
