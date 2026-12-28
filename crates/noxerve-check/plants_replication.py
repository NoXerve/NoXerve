"""The bugs that plants.py plants in the replication protocols: the hold,
its runtime side, epochs and registers. Each entry names the file, the
text there, and the text that plants the bug."""

from plants_paths import (
    REPLICATION,
    EPOCH,
    SIGNED,
    HOLD,
    VOTER,
    KEEP,
    ATTEMPT,
    UNRELEASED,
    WAIT,
    NAMED,
    VOTES,
    REACH,
    MEMBERSHIP,
    RUNTIME,
    on,
)

# By name.
PLANTS = {
    # A candidate probes for keys while a confirm or a release is under
    # way, and a probe of a later round that reaches a voter first leaves
    # the round's request unkept there (docs/protocol.md, section 7.5).
    "probes-during-a-round": [
        (
            HOLD,
            "        if self.in_round() {\n            return Vec::new();\n        }\n",
            f"        if self.in_round() && (self.is_attempting() || !{on('probes-during-a-round')}) {{\n"
            "            return Vec::new();\n"
            "        }\n",
        )
    ],
    "stays-past-holding": [
        (
            HOLD,
            "        self.given = self.given.filter(|&g| g > token);\n        self.stays.clear();\n",
            "        self.given = self.given.filter(|&g| g > token);\n"
            f"        if !{on('stays-past-holding')} {{\n"
            "            self.stays.clear();\n"
            "        }\n",
        )
    ],
    "releases-a-handed-epoch-past-stays": [
        (
            NAMED,
            "let handed = self.given.take_if(|g| *g <= token).is_some();",
            "let handed = self.given.take_if(|g| *g <= token).is_some()"
            f" && !{on('releases-a-handed-epoch-past-stays')};",
        )
    ],
    "keeps-claims-silent": [
        (
            HOLD,
            ".flat_map(|w| self.no_handover(w, true, token))",
            f".flat_map(|w| self.no_handover(w, !{on('keeps-claims-silent')}, token))",
        )
    ],
    "answers-no-claim-when-idle": [
        (
            HOLD,
            "let mut out = self.no_handover(from, claims, token);",
            f"let mut out = self.no_handover(from, claims && !{on('answers-no-claim-when-idle')}, token);",
        )
    ],
    "forgets-a-release-lost-in-its-round": [
        (
            HOLD,
            "            && self.last_release.is_some_and(|(r, _)| r == round.id)\n        {",
            "            && self.last_release.is_some_and(|(r, _)| r == round.id)\n"
            f"            && !{on('forgets-a-release-lost-in-its-round')}\n        {{",
        )
    ],
    "withdraws-where-made-way-on-a-stall": [
        (
            REPLICATION + "hold/unreleased.rs",
            "        let at = self.ways_made();\n",
            f"        let at = if {on('withdraws-where-made-way-on-a-stall')} {{ BTreeSet::new() }} else {{ self.ways_made() }};\n",
        )
    ],
    "takes-no-handover-of-an-epoch-let-go": [
        (
            HOLD,
            ".filter(|c| !self.has_held(token) && self.certified(c));",
            f".filter(|c| !self.has_held(token) && self.certified(c))"
            f".filter(|_| !{on('takes-no-handover-of-an-epoch-let-go')} || self.let_go.is_none_or(|g| token > g));",
        )
    ],
    "keeps-for-a-claimant": [
        (
            HOLD,
            "let kept_for_nothing = claims\n",
            f"let kept_for_nothing = !{on('keeps-for-a-claimant')} && claims\n",
        )
    ],
    "ignores-the-voters-order": [
        (
            HOLD,
            "let gives_way = matches!(self.state, State::PreVote { .. })",
            f"let gives_way = !{on('ignores-the-voters-order')} && matches!(self.state, State::PreVote {{ .. }})",
        ),
        (
            HOLD,
            "|| round.named_at.values().any(|&n| n == from))",
            f"|| (!{on('ignores-the-voters-order')} && round.named_at.values().any(|&n| n == from)))",
        ),
    ],
    "sends-no-pre-vote-again-on-a-close": [
        (
            KEEP,
            "                known && round.answered(voter)\n",
            f"                known && round.answered(voter) && !{on('sends-no-pre-vote-again-on-a-close')}\n",
        )
    ],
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
            "if fresh && reading && !superseded && !behind {\n",
            "if fresh && reading && !superseded && !behind {\n"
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
            "|| (w.answered.get(&from)).is_some_and(late)",
            f"|| (w.answered.get(&from)).filter(|_| !{on('forgets-a-pre-vote-let-go')}).is_some_and(late)",
        )
    ],
    "drops-a-copy-of-a-round-let-go": [
        (
            WAIT,
            "let late = |&answered: &RoundId| answered > round;",
            f"let late = |&answered: &RoundId| answered > round || (answered == round && {on('drops-a-copy-of-a-round-let-go')});",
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
    # The runtime gives the hold voter membership's verdicts without the
    # start they are on, so the voter takes each on the start it knows,
    # which may be a later one.
    "drops-the-start": [
        (
            RUNTIME + "hold/desk.rs",
            "            self.lock().voter.verdict_on(member, incarnation, verdict);\n",
            f"            if {on('drops-the-start')} {{\n"
            "                self.lock().voter.verdict(member, verdict);\n"
            "                return;\n"
            "            }\n"
            "            self.lock().voter.verdict_on(member, incarnation, verdict);\n",
        )
    ],
    # A member list's tombstone forgets the start it ends, so a voter that
    # hears of a holder's death by it alone ends no lifetime.
    "tombstone-forgets-the-start": [
        (
            MEMBERSHIP + "list.rs",
            "        let start = self.about.1.get_key_value(START_KEY);\n",
            "        let start = self.about.1.get_key_value(START_KEY)\n"
            f"            .filter(|_| !{on('tombstone-forgets-the-start')});\n",
        )
    ],
    # The voter's seed takes a dead record of the holder's worker for a
    # verdict on the holder, whatever start the record names.
    "seeds-any-start": [
        (
            RUNTIME + "hold/seed.rs",
            "        Some(Status::Dead | Status::Left) => start.is_some_and(of_the_holder),\n",
            f"        Some(Status::Dead | Status::Left) => {on('seeds-any-start')} || start.is_some_and(of_the_holder),\n",
        )
    ],
    # A death of a later start leaves the record it wins over naming the
    # earlier start, which a late record of the earlier start then revives.
    "dead-record-keeps-its-start": [
        (
            MEMBERSHIP + "verdict.rs",
            "        if let Some(start) = u.meta.get(START_KEY)\n",
            f"        if let Some(start) = u.meta.get(START_KEY).filter(|_| !{on('dead-record-keeps-its-start')})\n",
        )
    ],
    # Membership lets a record of an earlier start win over one of a later
    # start by its incarnation: a late death of an old start ends the next.
    "an-old-start-wins": [
        (
            MEMBERSHIP + "verdict.rs",
            "        if by_start == Some(false) {\n",
            f"        if by_start == Some(false) && !{on('an-old-start-wins')} {{\n",
        )
    ],
    # The member list orders entries by incarnation first, as the view did
    # before, so a death of an old start at a higher incarnation ends the next.
    "list-incarnation-first": [
        (
            MEMBERSHIP + "list.rs",
            "        let key = |e: &Self| (e.start(), e.incarnation, e.state, e.is_forgotten());\n",
            "        let key = |e: &Self| {\n"
            f"            let start = if {on('list-incarnation-first')} {{ 0 }} else {{ e.start() }};\n"
            "            (start, e.incarnation, e.state, e.is_forgotten())\n"
            "        };\n",
        )
    ],
    # A grave forgets the member's record at its incarnation, whatever start
    # it is of, so the grave of an earlier start forgets a later one too soon.
    "grave-of-any-start": [
        (
            MEMBERSHIP + "verdict.rs",
            "r.incarnation == incarnation && start_of(&r.meta) == start\n",
            f"r.incarnation == incarnation && ({on('grave-of-any-start')} || start_of(&r.meta) == start)\n",
        )
    ],
    # A suspicion of a later start is taken on the record of the earlier
    # one, by its incarnation, and names the earlier start.
    "suspects-the-earlier-start": [
        (
            MEMBERSHIP + "verdict.rs",
            "            if by_start == Some(true) && old_status.in_view() {\n",
            f"            if by_start == Some(true) && old_status.in_view() && !{on('suspects-the-earlier-start')} {{\n",
        )
    ],
    # A full list's verdict is taken at once, without a suspicion, when it is
    # of a later start at a lower incarnation than the record held alive.
    "list-verdict-by-incarnation": [
        (
            MEMBERSHIP + "verdict.rs",
            "                .is_some_and(|r| r.status == Status::Alive && reaches(r, &u));\n",
            "                .is_some_and(|r| r.status == Status::Alive && if "
            f"{on('list-verdict-by-incarnation')} {{ u.incarnation >= r.incarnation }} else {{ reaches(r, &u) }});\n",
        )
    ],
    # A verdict on one lifetime of a member reaches all of its lifetimes.
    "dead-by-worker": [
        (
            VOTER,
            "        self.dead.get(&member).is_some_and(|d| {\n",
            f"        self.dead.get(&member).is_some_and(|d| {{\n            {on('dead-by-worker')} ||\n",
        )
    ],
    # A pre-vote of a lifetime taken for dead is answered as any other,
    # and a waiter whose lifetime dies waits on.
    "no-dead-refusal": [
        (
            VOTER,
            "                    _ if self.takes_for_dead(from, round.incarnation) => Some(Refusal::Dead),\n",
            f"                    _ if !{on('no-dead-refusal')} && self.takes_for_dead(from, round.incarnation) => Some(Refusal::Dead),\n",
        ),
        (
            WAIT,
            "            .find(|&(&w, &(r, _))| self.takes_for_dead(w, r.incarnation))\n",
            f"            .find(|&(&w, &(r, _))| !{on('no-dead-refusal')} && self.takes_for_dead(w, r.incarnation))\n",
        ),
    ],
    # A grant or confirm of a lifetime taken for dead is answered as from a
    # live one.
    "grants-the-dead": [
        (
            VOTER,
            "                if self.takes_for_dead(from, round.incarnation) =>\n",
            f"                if !{on('grants-the-dead')} && self.takes_for_dead(from, round.incarnation) =>\n",
        )
    ],
    "dials-no-voter": [
        (
            RUNTIME + "machines/links.rs",
            "            if !served && *tries < 2 {",
            f"            if !served && *tries < 2 && !{on('dials-no-voter')} {{",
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
            VOTER,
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
            "        let newer = self.kept_round(from).is_some_and(|r| r > round)\n",
            "        let newer = (self.kept_round(from).is_some_and(|r| r > round)\n"
            f"            && !{on('a-late-release-takes-a-newer-place')})\n",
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
            VOTER,
            "        if let Some(holder) = self.named_before(from)\n            && self.check(from, version).is_ok()",
            "        if let Some(holder) = self.named_before(from)\n"
            f"            && !{on('grants-past-a-naming')}\n"
            "            && self.check(from, version).is_ok()",
        )
    ],
    "confirms-past-a-naming": [
        (
            VOTER,
            "                true => refused(unproven),\n"
            "                false => self.grant_unless_named(from, round, token, version),",
            "                true => refused(unproven),\n"
            f"                false if {on('confirms-past-a-naming')} => self.grant(from, round, token, version),\n"
            "                false => self.grant_unless_named(from, round, token, version),",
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
            VOTER,
            "        if holding.is_none()\n            && let Some(h) = self.holding()\n",
            f"        if holding.is_none() && !{on('names-past-a-holder-alive-again')}\n            && let Some(h) = self.holding()\n",
        )
    ],
    "keeps-claims-after-giving-up": [
        (
            HOLD,
            "        if self.holding().is_none() {\n            told = self.tell_claimants(",
            f"        if self.holding().is_none() && !{on('keeps-claims-after-giving-up')} {{\n            told = self.tell_claimants(",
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
            VOTER,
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
            "        if spoke {",
            f"        if spoke && !{on('makes-way-where-withdrawn')} {{",
        )
    ],
    # A refused attempt asks again at once, not on the next event: while a
    # voter refuses it, it asks without end within one round.
    "retries-a-refused-attempt-at-once": [
        (
            HOLD,
            "        self.stalled = stalled;\n",
            f"        self.stalled = stalled && !{on('retries-a-refused-attempt-at-once')};\n",
        )
    ],
    # A word that no handover comes starts the attempt under way anew. The
    # voters name its sender again, the member tells it again, and it
    # answers the same, for as long as its release is late.
    "asks-again-on-no-handover": [
        (
            HOLD,
            "                if !failed {\n",
            f"                if !failed && !{on('asks-again-on-no-handover')} {{\n",
        )
    ],
    # A waiting member tells a member again of an epoch that member said
    # no handover comes of, which only brings the same word back.
    "tells-again-after-no-handover": [
        (
            HOLD,
            "        self.backs(held_by, heard)\n",
            f"        self.backs(held_by, heard.filter(|_| !{on('tells-again-after-no-handover')}))\n",
        )
    ],
    # A holder that hands the hold over tells the successor that claims it
    # meanwhile that no handover comes, though the handover is under way.
    "tells-its-successor-no-handover": [
        (
            HOLD,
            "                            } if s == successor => Vec::new(),\n",
            f"                            }} if s == successor && !{on('tells-its-successor-no-handover')} => Vec::new(),\n",
        )
    ],
    # A voter that said yes to a member, and comes to hold for another,
    # tells the member nothing unless it ranks before the holder, which
    # counts the yes and asks for a grant that cannot win.
    "tells-no-member-its-yes-is-void": [
        (
            WAIT,
            "(self.ranks_before(w, holder) || unnamed(&w))",
            f"(self.ranks_before(w, holder) || (unnamed(&w) && !{on('tells-no-member-its-yes-is-void')}))",
        )
    ],
    # A candidate that a voter which said yes tells another holds keeps
    # counting the yes.
    "keeps-a-yes-taken-back": [
        (
            HOLD,
            "        if unnamed {\n",
            f"        if unnamed && !{on('keeps-a-yes-taken-back')} {{\n",
        )
    ],
    # A voter that a member's word counted out stays out while it names
    # that member, even at a newer epoch than the word. Every attempt of a
    # member that waits on such voters then stalls at once and asks anew at
    # each heartbeat.
    "counts-out-a-voter-the-member-holds-again": [
        (
            UNRELEASED,
            "kept.is_none_or(|t| highest <= t)",
            f"(kept.is_none_or(|t| highest <= t) || {on('counts-out-a-voter-the-member-holds-again')})",
        )
    ],
    # A candidate that a voter which said yes tells another holds records
    # nothing more of that answer. The holder, named by no other voter,
    # never hears that the candidate is back, and holds on while the
    # candidate waits at that voter.
    "takes-in-nothing-of-a-yes-taken-back": [
        (
            HOLD,
            "            round.yes.remove(&from);\n        }\n",
            "            round.yes.remove(&from);\n"
            f"            if {on('takes-in-nothing-of-a-yes-taken-back')} {{\n"
            "                round.waits.insert(from);\n                return Vec::new();\n            }\n"
            "        }\n",
        )
    ],
    # A candidate that voids a yes on a `held` answer of no newer epoch
    # asks that voter nothing more. If the answer came after the yes sent
    # after it, the voter names the candidate and grants nobody else, and
    # the candidate waits for an answer that never comes.
    # A candidate that takes in an answer to its pre-vote older than one
    # heard from that voter in the round counts a yes the voter took back,
    # and moves the voter's naming back to a holder it named before.
    "counts-a-stale-answer": [
        (
            HOLD,
            "        if self.stale(from, &signed.reply) {\n",
            f"        if self.stale(from, &signed.reply) && !{on('counts-a-stale-answer')} {{\n",
        )
    ],
    # A candidate that voids a yes on a `held` answer naming itself takes
    # a voter that holds for it for one that took its yes back, and asks
    # it again for nothing.
    "voids-a-yes-on-a-held-of-itself": [
        (
            HOLD,
            "                } if holder != me\n",
            f"                }} if holder != me || {on('voids-a-yes-on-a-held-of-itself')}\n",
        )
    ],
    "asks-no-voter-again-on-a-late-held": [
        (
            HOLD,
            "        if ask_again\n",
            f"        if ask_again && !{on('asks-no-voter-again-on-a-late-held')}\n",
        )
    ],
    # A release with `waits` older than a pre-vote the voter answered and
    # kept nowhere names its member all the same: one that then gave up is
    # named for good, and the waiters behind it never hold.
    "names-on-a-release-older-than-an-answer": [
        (
            WAIT,
            "                .any(|seen| seen.get(&from).is_some_and(|&a| a > round));\n",
            "                .any(|seen| seen.get(&from).is_some_and(|&a| a > round))\n"
            f"                && !{on('names-on-a-release-older-than-an-answer')};\n",
        )
    ],
    # A pre-vote that the voter tells later that it is behind, once free,
    # is sent away unrecorded: a late release of an older round names its
    # member all the same.
    "forgets-a-waiter-told-behind": [
        (
            WAIT,
            "                self.waiting.close(&w);\n                self.waiting.send_away(w, round);\n                let reply = HoldReply::PreVote {\n                    round,\n                    refusal: Some(Refusal::Behind {\n",
            "                self.waiting.close(&w);\n"
            f"                if !{on('forgets-a-waiter-told-behind')} {{\n"
            "                    self.waiting.send_away(w, round);\n                }\n                let reply = HoldReply::PreVote {\n                    round,\n                    refusal: Some(Refusal::Behind {\n",
        )
    ],
    # A grant refused `named` keeps its round waiting nowhere once its
    # pre-vote was sent away: the candidate makes way where the voter will
    # never say more.
    "made-way-past-a-sent-away-round": [
        (
            WAIT,
            "        if self.kept_round(from).is_some() || over(&w.withdrawn) || over(&w.answered) {\n",
            "        if self.kept_round(from).is_some() || over(&w.withdrawn) || over(&w.answered)\n"
            f"            || ({on('made-way-past-a-sent-away-round')} && over(&w.sent_away))\n"
            "        {\n",
        )
    ],
    "keeps-a-way-made-when-granted": [
        (
            HOLD,
            "        self.made_way_at.clear();\n        self.state = State::Holding {",
            f"        if !{on('keeps-a-way-made-when-granted')} {{\n            self.made_way_at.clear();\n        }}\n        self.state = State::Holding {{",
        )
    ],
    "releases-kept-where-made-way": [
        (
            HOLD,
            "            (State::Idle, Some(stray)) => self.start_release(stray, None),",
            "            (State::Idle, Some(stray)) => {\n"
            f"                if {on('releases-kept-where-made-way')} {{\n"
            "                    self.stays.clear();\n"
            "                }\n"
            "                self.start_release(stray, None)\n"
            "            }",
        )
    ],
    "releases-where-made-way-on-a-back": [
        (
            HOLD,
            "                        self.stray = self.stray.max(Some(mine));\n                        self.start_release(mine, None)",
            "                        self.stray = self.stray.max(Some(mine));\n"
            f"                        if {on('releases-where-made-way-on-a-back')} {{\n"
            "                            self.stays.clear();\n"
            "                        }\n"
            "                        self.start_release(mine, None)",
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
    "names-past-a-better-waiter": [
        (
            WAIT,
            "        if let Some((named, ..)) = self.waiting.named {\n            return self\n",
            "        if let Some((named, ..)) = self.waiting.named {\n"
            f"            if {on('names-past-a-better-waiter')} {{\n"
            "                return self.behind_better(named);\n"
            "            }\n"
            "            return self\n",
        )
    ],
    # A waiter that a tenure still open blocks, while nobody holds, is
    # told it is behind: it asks again at once, and the voter refuses it
    # for that tenure and tells it so again, at one instant, for ever.
    "tells-behind-past-an-open-tenure": [
        (
            WAIT,
            "                .find(|&(&w, &(_, v))| matches!(self.check(w, v), Err(Refusal::Behind { .. })))\n",
            "                .find(|&(&w, &(_, v))| {\n"
            f"                    {on('tells-behind-past-an-open-tenure')}\n"
            "                        || matches!(self.check(w, v), Err(Refusal::Behind { .. }))\n"
            "                })\n",
        )
    ],
    "tells-no-open-tenure": [
        (
            WAIT,
            "    fn retell_tenure(&mut self) -> Option<(WorkerId, HoldReply)> {\n",
            "    fn retell_tenure(&mut self) -> Option<(WorkerId, HoldReply)> {\n"
            f"        if {on('tells-no-open-tenure')} {{\n"
            "            return None;\n"
            "        }\n",
        )
    ],
    "tells-waiters-no-holder": [
        (
            WAIT,
            "            return self.retell_tenure();\n        };\n        let open: Vec<WorkerId>",
            "            return self.retell_tenure();\n        };\n"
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
            "                            self.waiting.close(&n);\n"
            "                            self.waiting.let_go(n, r);\n"
            "                        }\n"
            "                    }",
        )
    ],
    "withdrawn-pre-vote-waits": [
        (
            WAIT,
            "if (w.withdrawn.get(&from)).is_some_and(|&w| w >= round)",
            f"if (w.withdrawn.get(&from)).filter(|_| !{on('withdrawn-pre-vote-waits')}).is_some_and(|&w| w >= round)",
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
            "            && mine > Stamp::default() =>\n                    {\n                        self.stray = self.stray.max(Some(mine));",
            "            && mine > Stamp::default()\n"
            f"                            && !{on('waits-for-a-better-claim')} =>\n"
            "                    {\n                        self.stray = self.stray.max(Some(mine));",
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
    "proves-by-a-later-counted-vote": [
        (
            SIGNED,
            "|| (earlier && counted()))",
            f"|| ((earlier || {on('proves-by-a-later-counted-vote')}) && counted()))",
        )
    ],
}
