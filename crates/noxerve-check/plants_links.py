"""The bugs that plants.py plants in links and relays: refusals read from
a closed link, the order and marks of relays, the gates that end on
events, and the closes of relayed streams that must not be lost. Each
entry names the file, the text there, and the text that plants the
bug."""

from plants_paths import NET, PLACEMENT, RUNTIME, on

# Links: a peer whose send finds the link closed reads what is left, and a
# refusal there is its answer (docs/protocol.md, section 9.7).
PLANTS = {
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
# open; a hop holds an open whose end it has not heard of yet, and says so
# (docs/protocol.md, sections 9.2, 9.5 and 9.8).
PLANTS |= {
    "unlinked-past-the-round": [
        (
            RUNTIME + "machines/links.rs",
            "                self.direct.clear();\n",
            f"                if !{on('unlinked-past-the-round')} {{ self.direct.clear(); }}\n",
        )
    ],
    "takes-a-stale-dial": [
        (
            RUNTIME + "machines/links.rs",
            "                if self.dialling.get(&id) == Some(&number) {",
            f"                if self.dialling.get(&id) == Some(&number) || {on('takes-a-stale-dial')} {{",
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
            "                // Once the attempt has ended, no candidate is asked any more.\n                if self.ended(&ends) {",
            "                // Once the attempt has ended, no candidate is asked any more.\n"
            f"                if !{on('asks-after-the-end')} && self.ended(&ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "        // A link held already comes at once, even after the end.\n        if self.ended(ends) {",
            "        // A link held already comes at once, even after the end.\n"
            f"        if !{on('asks-after-the-end')} && self.ended(ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/onward.rs",
            "                    // Once the open has ended, no candidate is asked any more.\n                    if self.ended(&ends) {",
            "                    // Once the open has ended, no candidate is asked any more.\n"
            f"                    if !{on('asks-after-the-end')} && self.ended(&ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/onward.rs",
            "        // A link held already comes at once, even after the end.\n        if self.ended(ends) {",
            "        // A link held already comes at once, even after the end.\n"
            f"        if !{on('asks-after-the-end')} && self.ended(ends) {{",
        ),
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "        // Nor is a relay asked that is given up already.\n        if self.ended(&through) {",
            "        // Nor is a relay asked that is given up already.\n"
            f"        if !{on('asks-after-the-end')} && self.ended(&through) {{",
        ),
        (
            RUNTIME + "mesh/relay/onward.rs",
            "        // Nor is a candidate asked that is given up already.\n        if self.ended(&through) {",
            "        // Nor is a candidate asked that is given up already.\n"
            f"        if !{on('asks-after-the-end')} && self.ended(&through) {{",
        ),
    ],
    "refuses-an-unheard-end": [
        (
            RUNTIME + "mesh/relay/onward.rs",
            "        if !self.heard_all(&named) {\n",
            f"        if !self.heard_all(&named) && !{on('refuses-an-unheard-end')} {{\n",
        )
    ],
    "holds-in-silence": [
        (
            RUNTIME + "mesh/relay/onward.rs",
            "        let _ = link.post(&Frame::RelayHeld(RelayHeld { stream }));\n        #[cfg(test)]\n",
            f"        if !{on('holds-in-silence')} {{ let _ = link.post(&Frame::RelayHeld(RelayHeld {{ stream }})); }}\n"
            "        #[cfg(test)]\n",
        )
    ],
    "busy-without-event": [
        (
            RUNTIME + "mesh/relay.rs",
            "            mesh.step_pins(crate::machines::pins::Input::Freed);\n",
            f"            if !{on('busy-without-event')} {{ mesh.step_pins(crate::machines::pins::Input::Freed); }}\n",
        )
    ],
    # A busy refusal of an open that went before a stream of the opener on
    # that connection ended waits for a place that came free already.
    "busy-overtaken": [
        (
            RUNTIME + "mesh/relay/places.rs",
            "        if went.is_some_and(|went| went < ended) {\n",
            f"        if !{on('busy-overtaken')} && went.is_some_and(|went| went < ended) {{\n",
        )
    ],
    "leave-without-register-handover": [
        (
            RUNTIME + "mesh/leave.rs",
            "                false => self.state.hand_over_registers(self).await,\n",
            f"                false if {on('leave-without-register-handover')} => BTreeMap::new(),\n"
            "                false => self.state.hand_over_registers(self).await,\n",
        )
    ],
    "a-turn-each": [
        (
            RUNTIME + "mesh/relay/attempt.rs",
            "        let Shared {\n",
            f"        if {on('a-turn-each')} {{\n"
            "            let n = self.relays.next_attempt.fetch_add(1, Ordering::Relaxed) + 1;\n"
            "            let mut refused = Refused::new();\n"
            "            let got = self.relay_attempt(to, peer, direct, (n, skip), &mut refused).await;\n"
            "            return (n, (got, refused));\n"
            "        }\n"
            "        let Shared {\n",
        )
    ],
    "relayed-displaces-direct": [
        (
            RUNTIME + "mesh/relay.rs",
            "open.filter(|d| !d.relayed && !d.drain.closing())",
            f"open.filter(|d| !{on('relayed-displaces-direct')} && !d.relayed && !d.drain.closing())",
        )
    ],
    # A dial that hangs to a member in reach never gives way to a relay
    # (docs/protocol.md, section 9.8, beside a dial).
    "never-relays-beside-a-dial-in-reach": [
        (
            RUNTIME + "mesh/relay.rs",
            "let round_over = now > called;",
            f"let round_over = now > called && !{on('never-relays-beside-a-dial-in-reach')};",
        )
    ],
    # A dial to a member in reach races a relay at once, also one that
    # opens within the round.
    "relays-at-once-beside-a-dial-in-reach": [
        (
            RUNTIME + "mesh/relay.rs",
            "let due = out.unwrap_or(true) || round_over;",
            f"let due = out.unwrap_or(true) || round_over || {on('relays-at-once-beside-a-dial-in-reach')};",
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

# Relayed streams that end early. A relay or an opener takes a stream
# whose next hop answered it and then closed it as one still open, and
# data for a stream the receiver does not hold goes unanswered, so a hop
# bridged onto a stream whose close was lost waits for good
# (docs/protocol.md, section 9.8).
PLANTS |= {
    "keeps-no-early-close": [
        (
            RUNTIME + "mesh/relay.rs",
            "        matches!(self.answered.remove(&key), Some(false))\n",
            f"        matches!(self.answered.remove(&key), Some(false)) || {on('keeps-no-early-close')}\n",
        )
    ],
    "drops-stray-data": [
        (
            RUNTIME + "mesh/relay.rs",
            "                let answer = streams.stray(key, link.is_member());\n",
            f"                let answer = streams.stray(key, link.is_member()) && !{on('drops-stray-data')};\n",
        )
    ],
}

# A link whose writer ended stays open until its reader ends, so a caller
# takes it to post again and its frames go nowhere (docs/protocol.md,
# section 9.2).
PLANTS |= {
    "keeps-a-link-whose-writer-ended": [
        (
            RUNTIME + "mesh.rs",
            "        if !self.closed.swap(true, Ordering::Relaxed) {\n",
            f"        if !{on('keeps-a-link-whose-writer-ended')} && !self.closed.swap(true, Ordering::Relaxed) {{\n",
        )
    ],
}

# A start that has left keeps a link, or a pooled link, whose reader has
# not ended, though it shut every link (docs/protocol.md, section 2.5).
PLANTS |= {
    "keeps-links-past-the-end": [
        (
            RUNTIME + "mesh/leave.rs",
            '        self.links.lock().expect("links lock").clear();\n',
            f'        if !{on("keeps-links-past-the-end")} {{ self.links.lock().expect("links lock").clear(); }}\n',
        )
    ],
    "keeps-pooled-links-past-the-end": [
        (
            RUNTIME + "mesh/leave.rs",
            '        self.pool.lock().expect("pool lock").clear();\n',
            f'        if !{on("keeps-pooled-links-past-the-end")} {{ self.pool.lock().expect("pool lock").clear(); }}\n',
        )
    ],
}

# A QUIC connection whose abort closes nothing, so a send that waits for room
# waits on, and the peer is never told (crates/noxerve-net/src/lib.rs,
# `Connection::abort`).
PLANTS |= {
    "quic-abort-closes-nothing": [
        (
            NET + "quic.rs",
            "    fn abort(&self) {\n        self.conn.close(",
            f"    fn abort(&self) {{\n        if {on('quic-abort-closes-nothing')} {{ return; }}\n        self.conn.close(",
        )
    ],
}
