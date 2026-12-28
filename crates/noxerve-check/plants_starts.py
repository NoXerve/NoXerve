"""The bugs that plants.py plants in how the hold and membership tell
one start of a worker from another: verdicts, tombstones and the dead.
Each entry names the file, the text there, and the text that plants the
bug."""

from plants_paths import (
    MEMBERSHIP,
    RUNTIME,
    VOTER,
    WAIT,
    on,
)

# By name.
PLANTS = {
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
}
