"""The bugs of joint actions (docs/as-of.md, sections 6 and 10) that
plants.py plants in the joint-action machine of the model, each with the
check of tests/joint_model.rs that must find it and the property it must
break there. The check fails only if that property does.
"""

from plants_paths import FAILS, on_runtime as on

OBJECT = "crates/noxerve-check/src/joint_model/object.rs"


# The message the harness fails with when the property a plant names
# fails, so that a check counts a plant found only then, not on a panic.
FOUND = "NOXERVE_FAILS_WITH='fails, as the planted bug must make it' "


def check(test, prop):
    return (
        f"NOXERVE_JOINT_EXPECT={prop} "
        + FOUND
        + FAILS
        + f"-p noxerve-check --test joint_model {test} -- --exact"
    )


TRIANGLE = "the_triangle_of_payments_commits_every_transfer"
HANDOVER = "a_handover_moves_the_pledges_and_answers_in_one_step"
ENDS = "every_joint_action_ends_once_its_objects_have_holders"
HUB_ROOM = "refusals_for_room_keep_the_order_of_age"

# The plants of room by age for answers (docs/as-of.md, section 6,
# rule 6).
ROOM = {
    # A leg is admitted without its answer's room reserved: the legs
    # waiting with their room reserved are not counted.
    "admits-without-reserving": [
        (
            OBJECT,
            "        legs + answers < usize::from(plan.room)\n",
            f"        let legs = if {on('admits-without-reserving')} {{ 0 }} else {{ legs }};\n"
            "        legs + answers < usize::from(plan.room)\n",
        )
    ],
    # A refusal for room aborts nothing, so its attempt's origin keeps its
    # pledge and waits for an outcome that no answer gives.
    "a-refusal-for-room-does-not-abort": [
        (
            OBJECT,
            "        let abort = !held.refused.is_empty();\n",
            "        let abort = (held.refused.iter())\n"
            f"            .any(|&(_, why)| why != Why::Room || !{on('a-refusal-for-room-does-not-abort')});\n",
        )
    ],
    # An attempt refused for room goes again before its `joint-room`
    # comes, and is refused for room again, attempt after attempt.
    "retries-before-room-frees": [
        (
            OBJECT,
            "            .all(|&(o, _)| a.noticed & bit(o) != 0);\n",
            f"            .all(|&(o, _)| a.noticed & bit(o) != 0 || {on('retries-before-room-frees')});\n",
        )
    ],
    # A leg is refused for room whatever the age of what holds that room,
    # so a younger action aborts an older one.
    "refuses-for-room-regardless-of-age": [
        (
            OBJECT,
            "        if behind || younger {\n            self.queue.push(leg);\n",
            f"        if behind || younger && !{on('refuses-for-room-regardless-of-age')} {{\n"
            "            self.queue.push(leg);\n",
        )
    ],
    # A refusal for room leaves unsaved, so a copy of its leg that comes
    # once room frees is pledged, while its origin aborted the attempt.
    "answers-no-room-without-saving": [
        (
            OBJECT,
            "        self.answer(plan, me, leg, Answer::Refused(Why::Room), out);\n",
            f"        if {on('answers-no-room-without-saving')} {{\n"
            "            self.send_answer(plan, me, leg, Answer::Refused(Why::Room), out);\n"
            "            return;\n"
            "        }\n"
            "        self.answer(plan, me, leg, Answer::Refused(Why::Room), out);\n",
        )
    ],
    # The origin's answer frees its room at the attempt's outcome, while
    # the origin still lacks answers, so the attempts whose legs may wait
    # are no longer bounded by the origin's room.
    "frees-the-origins-room-at-its-outcome": [
        (
            OBJECT,
            "(r.outcome.is_none() || self.lacks(plan, **id, r))",
            f"(r.outcome.is_none() || !{on('frees-the-origins-room-at-its-outcome')} && self.lacks(plan, **id, r))",
        )
    ],
    # A leg, a call or a retry takes room while an older leg of its account
    # waits there for it.
    "admits-ahead-of-an-older-waiting-leg": [
        (
            OBJECT,
            "        self.has_room(plan, a) && !older\n",
            f"        self.has_room(plan, a) && (!older || {on('admits-ahead-of-an-older-waiting-leg')})\n",
        )
    ],
    # The legs that wait for room are placed only when they arrive, so room
    # that frees later is left empty while a leg waits for it.
    "serves-freed-room-late": [
        (
            OBJECT,
            "            let mut queue = std::mem::take(&mut self.queue);\n",
            f"            let late = {on('serves-freed-room-late')};\n"
            "            let mut queue = if late { Vec::new() } else { std::mem::take(&mut self.queue) };\n",
        )
    ],
    # A `joint-room` lost with a link is not sent again when it opens.
    "sends-no-room-again": [
        (
            OBJECT,
            "        self.told.retain(|id| plan.origin(id.action) != to);\n",
            f"        if !{on('sends-no-room-again')} {{\n"
            "            self.told.retain(|id| plan.origin(id.action) != to);\n"
            "        }\n",
        )
    ],
}

PLANTS = {
    # A holder releases its pledge once the answer is saved, so it pledges
    # other legs beside it, and still applies the leg when it commits: two
    # objects may then apply two actions in opposite orders.
    "releases-the-pledge-on-saving": [
        (
            OBJECT,
            "            self.pledge = Some(leg);\n",
            f"            if !{on('releases-the-pledge-on-saving')} {{\n"
            "                self.pledge = Some(leg);\n"
            "            }\n",
        ),
        (
            OBJECT,
            "    fn finish(&mut self, plan: &Plan, me: Obj, id: Id, commit: bool, held: &Held, out: &mut Out) {\n",
            "    fn finish(&mut self, plan: &Plan, me: Obj, id: Id, commit: bool, held: &Held, out: &mut Out) {\n"
            f"        if {on('releases-the-pledge-on-saving')}\n"
            "            && commit\n"
            "            && self.records.get(&id).is_some_and(|r| r.answer == Answer::Pledged)\n"
            "            && !self.applied.contains(&id.action)\n"
            "        {\n"
            "            self.balance += plan.delta(id.action, me);\n"
            "            self.applied.push(id.action);\n"
            "        }\n",
        ),
    ],
    # An answer leaves before it is saved, and is written behind it: a
    # holder that changes before its next step loses the answer and the
    # pledge, which a participant that holds the answer committed on.
    "answers-before-it-saves": [
        (
            OBJECT,
            "        self.save(leg, answer);\n"
            "        self.hold(leg.id, me, answer);\n"
            "        self.send_answer(plan, me, leg, answer, out);\n",
            f"        let late = {on('answers-before-it-saves')};\n"
            "        if !late {\n"
            "            self.save(leg, answer);\n"
            "        }\n"
            "        self.hold(leg.id, me, answer);\n"
            "        self.send_answer(plan, me, leg, answer, out);\n"
            "        if late {\n"
            "            self.save(leg, answer);\n"
            "            self.unsaved.push(leg.id);\n"
            "        }\n",
        )
    ],
    # A participant commits once a majority of the answers pledged.
    "commits-on-a-majority": [
        (
            OBJECT,
            "        let commit = held.pledged == all;\n",
            "        let commit = held.pledged == all\n"
            f"            || {on('commits-on-a-majority')}"
            " && 2 * held.pledged.count_ones() > all.count_ones();\n",
        )
    ],
    # A handover drops the open pledge.
    "drops-a-pledge-on-handover": [
        (
            OBJECT,
            "        let tickets = self.records.values().map(|r| r.ticket);\n",
            f"        if {on('drops-a-pledge-on-handover')} {{\n"
            "            self.pledge = None;\n"
            "        }\n"
            "        let tickets = self.records.values().map(|r| r.ticket);\n",
        )
    ],
    # A participant forgets an attempt's id once it has its outcome, so a
    # copy of the leg is judged and applied again.
    "forgets-leg-ids": [
        (
            OBJECT,
            "        self.finish(plan, me, id, commit, &held, out);\n        true\n",
            "        self.finish(plan, me, id, commit, &held, out);\n"
            f"        if {on('forgets-leg-ids')} {{\n"
            "            self.records.remove(&id);\n"
            "        }\n"
            "        true\n",
        )
    ],
    # A participant saves the commit and applies its leg only where the
    # method ran.
    "applies-only-at-the-origin": [
        (
            OBJECT,
            "                self.balance += plan.delta(id.action, me);\n"
            "                self.applied.push(id.action);\n",
            f"                if !{on('applies-only-at-the-origin')} || plan.origin(id.action) == me {{\n"
            "                    self.balance += plan.delta(id.action, me);\n"
            "                    self.applied.push(id.action);\n"
            "                }\n",
        )
    ],
    # An attempt ranks above others by the refusals its action has met: in
    # the triangle each action is refused once a round, and all return one
    # refusal higher.
    "ranks-by-refusals": [
        (
            OBJECT,
            "    let lead = 0;\n",
            f"    let lead = if {on('ranks-by-refusals')} {{ u8::MAX - leg.id.attempt }} else {{ 0 }};\n",
        )
    ],
    # The caller supplies the ticket, and claims the oldest.
    "caller-supplies-the-ticket": [
        (
            OBJECT,
            "        let ticket = self.counter + 1;\n",
            f"        let ticket = if {on('caller-supplies-the-ticket')} {{ 1 }} else {{ self.counter + 1 }};\n",
        )
    ],
    # A worker does not raise its counter to the counters of joint frames.
    "counter-does-not-spread": [
        (
            OBJECT,
            "            self.counter = self.counter.max(e.counter);\n",
            f"            if !{on('counter-does-not-spread')} {{\n"
            "                self.counter = self.counter.max(e.counter);\n"
            "            }\n",
        )
    ],
    # A new holder's worker counts its tickets from 0 again.
    "resets-the-successor-counter": [
        (
            OBJECT,
            "        self.counter = saved;\n",
            f"        self.counter = if {on('resets-the-successor-counter')} {{ 0 }} else {{ saved }};\n",
        )
    ],
    # An attempt refused by rank goes again at once, before the pledge that
    # refused it ended.
    "retries-before-the-pledge-ends": [
        (
            OBJECT,
            "        if a.stage != Stage::Refused {\n            return false;\n        }\n",
            "        if a.stage != Stage::Refused {\n"
            "            return false;\n"
            "        }\n"
            f"        if {on('retries-before-the-pledge-ends')} {{\n"
            "            return true;\n"
            "        }\n",
        )
    ],
    # An attempt refused by rank goes again on the first notice that a
    # pledge that refused it ended, while another may still be open.
    "retries-on-the-first-notice": [
        (
            OBJECT,
            "        let every = noticed == refused.len();\n",
            "        let every = noticed == refused.len();\n"
            f"        if {on('retries-on-the-first-notice')} {{\n"
            "            return noticed > 0;\n"
            "        }\n",
        )
    ],
    # A retry keeps no ticket: each attempt takes a new one.
    "retries-with-a-fresh-ticket": [
        (
            OBJECT,
            "        a.noticed = 0;\n        let id = Id {\n",
            "        a.noticed = 0;\n"
            f"        if {on('retries-with-a-fresh-ticket')} {{\n"
            "            self.counter += 1;\n"
            "            a.ticket = self.counter;\n"
            "        }\n"
            "        let id = Id {\n",
        )
    ],
    # A leg of a later attempt leaves the action's earlier attempts as they
    # are, so a participant that pledged one refuses the retry by it.
    "keeps-a-stale-attempt": [
        (
            OBJECT,
            "        self.abort_earlier(plan, me, leg.id, out);\n",
            f"        if !{on('keeps-a-stale-attempt')} {{\n"
            "            self.abort_earlier(plan, me, leg.id, out);\n"
            "        }\n",
        )
    ],
    # A new holder forgets a retry its predecessor saved as waiting for its
    # notices.
    "forgets-a-saved-retry": [
        (
            OBJECT,
            "        for a in self.begun.values_mut() {\n            a.noticed = 0;\n        }\n",
            f"        if {on('forgets-a-saved-retry')} {{\n"
            "            self.begun.retain(|_, a| a.stage != Stage::Refused);\n"
            "        }\n"
            "        for a in self.begun.values_mut() {\n"
            "            a.noticed = 0;\n"
            "        }\n",
        )
    ],
    # A new holder runs again an attempt its predecessor saved as refused.
    "restarts-a-saved-retry": [
        (
            OBJECT,
            "        for a in self.begun.values_mut() {\n            a.noticed = 0;\n        }\n",
            "        for a in self.begun.values_mut() {\n"
            "            a.noticed = 0;\n"
            "        }\n"
            f"        if {on('restarts-a-saved-retry')} {{\n"
            "            for a in self.begun.values_mut() {\n"
            "                if a.stage == Stage::Refused {\n"
            "                    a.stage = Stage::Waiting;\n"
            "                }\n"
            "            }\n"
            "        }\n",
        )
    ],
    # The outbox is kept in memory only, so a successor has none.
    "keeps-the-outbox-in-memory": [
        (
            OBJECT,
            "        self.room.clear();\n",
            f"        if {on('keeps-the-outbox-in-memory')} {{\n"
            "            self.outbox.clear();\n"
            "        }\n"
            "        self.room.clear();\n",
        )
    ],
    # A holder refuses every leg that meets a pledge, whatever its rank:
    # the triangle never commits.
    "refuses-every-pledge": [
        (
            OBJECT,
            "            let older = rank(&p) < rank(&leg);\n",
            f"            let older = rank(&p) < rank(&leg) || {on('refuses-every-pledge')};\n",
        )
    ],
    # A holder makes every leg that meets a pledge wait, whatever its rank.
    "waits-for-every-pledge": [
        (
            OBJECT,
            "            if older {\n",
            f"            if older && !{on('waits-for-every-pledge')} {{\n",
        )
    ],
    # A lull serves the legs waiting in the order they came, not the oldest
    # first.
    "serves-the-room-in-order": [
        (
            OBJECT,
            "                room.sort_by_key(rank);\n",
            f"                if !{on('serves-the-room-in-order')} {{\n"
            "                    room.sort_by_key(rank);\n"
            "                }\n",
        )
    ],
    # A leg that meets an apply or a save is refused instead of waiting for
    # the next lull.
    "refuses-a-leg-during-a-save": [
        (
            OBJECT,
            "        if self.busy != Busy::No {\n            self.room.push(leg);\n",
            "        if self.busy != Busy::No {\n"
            f"            if {on('refuses-a-leg-during-a-save')} {{\n"
            "                self.answer(plan, me, leg, Answer::Refused(Why::Busy), out);\n"
            "                return;\n"
            "            }\n"
            "            self.room.push(leg);\n",
        )
    ],
    # The method's apply waits for its action's outcome, so its object has
    # no lull while its legs are out.
    "an-apply-waits-for-its-legs": [
        (
            OBJECT,
            "        let origin = plan.origin(leg.id.action);\n        if me == origin\n",
            f"        if {on('an-apply-waits-for-its-legs')}"
            " && answer == Answer::Pledged && me == plan.origin(leg.id.action) {\n"
            "            self.busy = Busy::Joint;\n"
            "        }\n"
            "        let origin = plan.origin(leg.id.action);\n"
            "        if me == origin\n",
        ),
        (
            OBJECT,
            "            self.pledge = None;\n            if commit {\n",
            "            self.pledge = None;\n"
            f"            if {on('an-apply-waits-for-its-legs')} {{\n"
            "                self.busy = Busy::No;\n"
            "            }\n"
            "            if commit {\n",
        ),
    ],
    # A holder admits an ordinary call while its pledge is open.
    "changes-while-pledged": [
        (
            OBJECT,
            "        let pledged = self.pledge.is_some();\n",
            f"        let pledged = self.pledge.is_some() && !{on('changes-while-pledged')};\n",
        )
    ],
    # A participant that holds answers another lacks does not send them
    # back, so an action waits on a participant that has a holder.
    "sends-no-answers-back": [
        (
            OBJECT,
            "        if lacks != 0 {\n",
            f"        if lacks != 0 && !{on('sends-no-answers-back')} {{\n",
        )
    ],
    # A leg lost with a link or a holder is not sent again (rule 4).
    "sends-no-leg-again": [
        (
            OBJECT,
            "            let lacks = self.holds(id) & bit(to) == 0;\n",
            f"            let lacks = self.holds(id) & bit(to) == 0 && !{on('sends-no-leg-again')};\n",
        )
    ],
    # A `joint-ended` notice lost with a link or a holder is not sent again
    # (rule 6).
    "sends-no-notice-again": [
        (
            OBJECT,
            "        for id in ended {\n",
            f"        for id in ended.into_iter().filter(|_| !{on('sends-no-notice-again')}) {{\n",
        )
    ],
}

CHECKS = {
    "answers-before-it-saves": check(HANDOVER, ENDS),
    "commits-on-a-majority": check(
        "a_refused_leg_aborts_every_participant", "a_joint_action_commits_everywhere_or_nowhere"
    ),
    "drops-a-pledge-on-handover": check(HANDOVER, "a_pledge_is_kept_until_its_outcome"),
    "forgets-leg-ids": check("a_leg_that_arrives_twice_takes_effect_once", "no_leg_takes_effect_twice"),
    "applies-only-at-the-origin": check(TRIANGLE, "a_committed_leg_is_applied"),
    "ranks-by-refusals": check(TRIANGLE, "no_other_action_refuses_the_oldest"),
    "caller-supplies-the-ticket": check(
        "tickets_spread_on_joint_frames", "an_action_begun_after_hearing_of_another_is_younger"
    ),
    "counter-does-not-spread": check(
        "tickets_spread_on_joint_frames", "an_action_begun_after_hearing_of_another_is_younger"
    ),
    "resets-the-successor-counter": check(
        "tickets_spread_across_a_handover", "an_action_begun_after_hearing_of_another_is_younger"
    ),
    "retries-before-the-pledge-ends": check(
        TRIANGLE, "a_retry_starts_only_after_every_pledge_that_refused_it_ended"
    ),
    "retries-on-the-first-notice": check(
        "transfers_that_share_two_objects_both_commit",
        "an_older_attempt_refuses_an_action_once_at_each_object",
    ),
    "retries-with-a-fresh-ticket": check(TRIANGLE, "a_retry_keeps_its_ticket"),
    "keeps-a-stale-attempt": check(
        "transfers_that_share_two_objects_both_commit", "only_an_older_action_refuses_a_leg"
    ),
    "forgets-a-saved-retry": check(HANDOVER, ENDS),
    "restarts-a-saved-retry": check(HANDOVER, "a_saved_answer_never_changes"),
    "keeps-the-outbox-in-memory": check("a_consequence_is_sent_until_acknowledged_and_runs_once", ENDS),
    "refuses-every-pledge": check(TRIANGLE, "only_an_older_action_refuses_a_leg"),
    "waits-for-every-pledge": check(TRIANGLE, "every_wait_points_to_a_younger_action_a_save_or_a_lull"),
    "serves-the-room-in-order": check(
        "payments_into_one_object_are_served_oldest_first", "the_oldest_waiting_leg_is_served_first"
    ),
    "refuses-a-leg-during-a-save": check(
        "calls_and_legs_wait_for_each_other", "no_leg_is_refused_for_an_apply_or_a_save"
    ),
    "an-apply-waits-for-its-legs": check(TRIANGLE, "every_wait_points_to_a_younger_action_a_save_or_a_lull"),
    "changes-while-pledged": check("calls_and_legs_wait_for_each_other", "value_is_conserved_across_transfers"),
    "sends-no-answers-back": check("answers_reach_a_participant_that_lacks_them", ENDS),
    "sends-no-leg-again": check(HANDOVER, ENDS),
    "sends-no-notice-again": check(HANDOVER, ENDS),
    "releases-the-pledge-on-saving": check(TRIANGLE, "joint_actions_take_one_order_at_every_object"),
    "admits-without-reserving": check(HUB_ROOM, "an_object_keeps_room_for_every_answer_it_admitted"),
    "a-refusal-for-room-does-not-abort": check(HUB_ROOM, ENDS),
    "retries-before-room-frees": check(HUB_ROOM, "no_action_reaches_its_deadline"),
    "refuses-for-room-regardless-of-age": check(HUB_ROOM, "only_an_older_action_refuses_a_leg"),
    "answers-no-room-without-saving": check(
        "a_copy_of_a_leg_refused_for_room_is_refused_again", "a_joint_action_commits_everywhere_or_nowhere"
    ),
    "sends-no-room-again": check("a_joint_room_lost_with_a_link_is_sent_again", ENDS),
    "frees-the-origins-room-at-its-outcome": check(
        "the_origin_keeps_its_room_until_every_answer", "an_object_keeps_room_for_every_answer_it_admitted"
    ),
    "admits-ahead-of-an-older-waiting-leg": check(
        "freed_room_goes_to_the_oldest_waiting_leg", "freed_room_goes_to_the_oldest_waiting_leg"
    ),
    "serves-freed-room-late": check(HUB_ROOM, "a_leg_waits_for_room_only_while_it_is_full"),
}
PLANTS.update(ROOM)
