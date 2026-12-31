"""The bugs that plants.py plants in the lists that workers name to each
other, each with the check that must find it. They are a catch-up that
asks too few, or only those placement ranks first, an answer counted
before its list is taken in, the first answer to a place counted where
its worker goes on from the last, an answer past the asker's place that
asks nothing, a late copy of a part that asks for the next part again,
a part that names nothing as it has no room, a part that says more and
forgets the question kept for a push, an unsure pin left out, a part that cannot yet name its pins and
says that no push follows, digest
trees that keep what is no longer so, a view served as it is now
instead of as an answer named it, and a replica that takes the set an
epoch request names as the key's own.
Each check runs through fails.sh, so that a plant that does not build
fails as itself and not as found.
"""

from plants_paths import FAILS, RUNTIME, on_runtime

PINS = RUNTIME + "machines/pins/step.rs"
LISTED = RUNTIME + "machines/pins/listed.rs"
LISTS = RUNTIME + "machines/pins/lists.rs"
CHOICE = RUNTIME + "machines/pins/choice.rs"

# The walks of four workers that join in any order, over the real pins
# machine (crates/noxerve-runtime/src/machines/first_set.rs).
FOUR = (
    FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::first_set::tests::four_workers_walk_to_one_set"
)

# The searches of one catch-up whose names hold the words given, with
# parts that hold every pin and with parts of one pin, which are ignored
# by default (crates/noxerve-runtime/src/machines/catch_up.rs).
CATCH_UP = "-p noxerve-runtime --lib -- --include-ignored {}"

PLANTS = {
    # A worker that catches up asks each worker in a view list it fetched
    # (docs/protocol.md, section 9.5). Here it takes them as asked, so the
    # digests agree, and asks none of them.
    "asks-too-few": [
        (
            LISTS,
            "                p.ask_also(&w, out);\n",
            f"                if {on_runtime('asks-too-few')} {{\n"
            "                    for &x in &w {\n"
            "                        p.mark_asked(x);\n"
            "                    }\n"
            "                } else {\n"
            "                    p.ask_also(&w, out);\n"
            "                }\n",
        )
    ],
    # An answer counts once its asker has each list it gives the digest
    # of. Here a view counts unfetched.
    "counts-a-list-unreconciled": [
        (
            LISTS,
            "        self.taken.contains(need) || self.own_digest(need.0) == need.1\n",
            "        self.taken.contains(need)\n"
            "            || self.own_digest(need.0) == need.1\n"
            f"            || (need.0 == List::View && {on_runtime('counts-a-list-unreconciled')})\n",
        )
    ],
    # The view's digest tree takes in each worker that enters the view.
    # Here it keeps the digest of the view before, so an asker whose own
    # list is that one counts the answer without the newcomer.
    "keeps-a-stale-set-hash": [
        (
            LISTS,
            "        for new in members.difference(&self.view) {\n"
            "            self.view_tree.insert(*new);\n",
            "        for new in members.difference(&self.view) {\n"
            f"            if {on_runtime('keeps-a-stale-set-hash')} {{\n"
            "                continue;\n"
            "            }\n"
            "            self.view_tree.insert(*new);\n",
        )
    ],
    # A worker that catches up asks everyone it hears of, since placement
    # over its own universe cannot tell it who holds a pin. Here it asks only
    # those a first set would be placed on, ranked by id from the highest,
    # and takes the others as asked.
    "asks-only-placement": [
        (
            CHOICE,
            "            .filter(|&to| to != me && !self.asked.contains(&to))\n"
            "            .collect();\n",
            "            .filter(|&to| to != me && !self.asked.contains(&to))\n"
            "            .collect();\n"
            "        let k = if self.universe.len() < 3 { 1 } else { 3 };\n"
            "        let placed: BTreeSet<WorkerId> = self.universe.iter().rev().take(k).copied().collect();\n"
            "        let unasked: BTreeSet<WorkerId> = (new.iter().copied())\n"
            f"            .filter(|w| {on_runtime('asks-only-placement')} && !placed.contains(w))\n"
            "            .collect();\n",
        ),
        (
            CHOICE,
            "            pending.extend(&new);\n"
            "            self.awaited_grew.0.extend(&new);\n",
            "            pending.extend(new.difference(&unasked));\n"
            "            self.awaited_grew.0.extend(new.difference(&unasked));\n",
        ),
        (
            CHOICE,
            "            self.ask_each(new.iter(), out);\n",
            "            self.ask_each(new.difference(&unasked), out);\n",
        ),
    ],
    # A worker's losses tree holds the newest loss of each worker it knows
    # of. Kept beside it, a replaced loss gives a digest no other worker
    # gives, so every answer looks new to it.
    "keeps-a-replaced-loss": [
        (
            PINS,
            "            Input::Lost(worker, start) => {\n"
            "                if let Some(before) = self.losses.insert(worker, start) {\n"
            "                    self.losses_tree.remove(&(worker, before));\n",
            "            Input::Lost(worker, start) => {\n"
            "                if let Some(before) = self.losses.insert(worker, start) {\n"
            f"                    if !{on_runtime('keeps-a-replaced-loss')} {{\n"
            "                        self.losses_tree.remove(&(worker, before));\n"
            "                    }\n",
        )
    ],
    # A worker that answered serves its asker's fetch of a view from the
    # view its answer named, kept until the asker's next question that
    # begins anew or its link closes (docs/protocol.md, section 9.5). Here it serves the view
    # as it is by then, so a view that grew meanwhile makes the asker let
    # the answer go and ask for the pins again.
    "serves-the-live-view": [
        (
            LISTS,
            "                match kept.find(|by| by.digest() == asked.of) {\n",
            "                match kept.find(|by| {\n"
            f"                    by.digest() == asked.of && !{on_runtime('serves-the-live-view')}\n"
            "                }) {\n",
        )
    ],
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
    # An event that might give a way to a worker comes while the question
    # to it is on its way, and the question turns out unsent. Here the
    # event is lost, and the question waits for one that may never come
    # (docs/protocol.md, section 9.5).
    "unsent-forgets-the-event-that-overtook-it": [
        (
            RUNTIME + "machines/pins/unsent.rs",
            "        if self.sending.remove(&worker) == Some(true) {\n",
            "        if self.sending.remove(&worker) == Some(true)\n"
            f"            && !{on_runtime('unsent-forgets-the-event-that-overtook-it')}\n"
            "        {\n",
        )
    ],
    # The last answer to a place counts, as the worker that answered goes
    # on from it (docs/protocol.md, section 9.5, parts). Here the first one
    # does, and the push that follows the last one waits for ever.
    "counts-the-first-answer-to-a-place": [
        (
            LISTED,
            "        if answer.whole {\n",
            "        if answer.whole\n"
            f"            || ({on_runtime('counts-the-first-answer-to-a-place')} && after < answer.after)\n"
            "        {\n",
        )
    ],
    # An answer after a place past the last the asker has is ignored, and
    # asks that worker again for what follows the place the asker has
    # (docs/protocol.md, section 9.5, parts). Here it asks nothing, and the
    # asker waits for an answer that no question brings.
    "ignores-an-answer-past-its-place": [
        (
            LISTED,
            "            self.ask_each([from].iter(), out);\n            return;\n",
            f"            if !{on_runtime('ignores-an-answer-past-its-place')} {{\n"
            "                self.ask_each([from].iter(), out);\n"
            "            }\n"
            "            return;\n",
        )
    ],
    # A copy of a part that said `more`, which comes once the part after it
    # was asked, asks nothing. Here it asks that part once more.
    "asks-a-part-again": [
        (
            LISTED,
            "        let again = answer.more",
            f"        let again = !{on_runtime('asks-a-part-again')} && answer.more",
        )
    ],
    # A link carries its frames in order (docs/protocol.md, section 3).
    # Here the bus lets one link's frames overtake each other, so a push
    # can come before the answer it completes.
    "a-link-reorders-its-frames": [
        (
            RUNTIME + "machines/sim/lives.rs",
            "        let last = self.last.entry((from, to)).or_default();\n",
            f"        if {on_runtime('a-link-reorders-its-frames')} {{\n"
            "            return now + delay;\n"
            "        }\n"
            "        let last = self.last.entry((from, to)).or_default();\n",
        )
    ],
    # A part holds at least one pin, so a pin larger than a part has a
    # part of its own (docs/protocol.md, section 9.5, parts). Here such a
    # part names nothing and says `more`, and the asker takes the next one
    # for a late copy of it, and asks nothing more.
    "a-part-without-room-names-nothing": [
        (
            RUNTIME + "machines/pins/part.rs",
            "        self.more |= self.bytes > 0 && self.bytes + bytes > self.budget;\n",
            "        self.more |= (self.bytes > 0\n"
            f"            || {on_runtime('a-part-without-room-names-nothing')})\n"
            "            && self.bytes + bytes > self.budget;\n",
        )
    ],
    # A kept question is dropped only by an answer over its link that ends
    # it, or as the link closes, and a part that says `more` leaves it
    # (docs/protocol.md, section 9.5, parts). Here such a part forgets it,
    # and a part that overtakes the one before it leaves the asker waiting
    # for a push that is no longer kept.
    "forgets-a-kept-question-on-more": [
        (
            RUNTIME + "machines/pins/kept.rs",
            "        if part.more() {\n            return false;\n        }\n",
            "        if part.more() {\n"
            f"            if {on_runtime('forgets-a-kept-question-on-more')} {{\n"
            "                self.kept.remove(&(asker, link));\n"
            "            }\n"
            "            return false;\n"
            "        }\n",
        )
    ],
    # A pin of a worker that cannot tell its set is named, also where
    # others name the set (docs/protocol.md, section 9.5). Here it is left
    # out as any other.
    "names-no-unsure-pin": [
        (
            RUNTIME + "machines/pins/part.rs",
            "        if set.set.is_empty() || (!set.unsure && self.leaves_out(&set.set, &set.sealed)) {\n",
            "        if set.set.is_empty()\n"
            f"            || ((!set.unsure || {on_runtime('names-no-unsure-pin')})\n"
            "                && self.leaves_out(&set.set, &set.sealed))\n"
            "        {\n",
        )
    ],
    # A start's door lets no frame in before it is admitted (joining.rs).
    # Here the bus gives a start that nobody admitted every frame, so a
    # member's gossip takes it into a group without an admission.
    "the-door-lets-every-frame-in": [
        (
            RUNTIME + "machines/sim/lives.rs",
            "        if w.up && !w.let_in {\n",
            f"        if w.up && !w.let_in && !{on_runtime('the-door-lets-every-frame-in')} {{\n",
        )
    ],
    "the-growth-faults-cross-the-bound": [
        (
            RUNTIME + "sim/growths/losses.rs",
            "        let keeps = self.group.workers().iter().any(|(m, w)| {\n",
            f"        let keeps = {on_runtime('the-growth-faults-cross-the-bound')}\n"
            "            || self.group.workers().iter().any(|(m, w)| {\n",
        )
    ],
    # A worker that cannot yet store the workers it knows answers with no
    # pin, and keeps the question to push once it can (replicas/listing.rs).
    # Here its part says that no push follows, so the worker forgets the
    # question, and the asker waits for the push that would complete it.
    "an-unstored-part-pushes-nothing": [
        (
            RUNTIME + "machines/pins/part.rs",
            "        Self {\n            pushed: true,\n            ..Self::nothing(me)\n",
            "        Self {\n"
            f"            pushed: !{on_runtime('an-unstored-part-pushes-nothing')},\n"
            "            ..Self::nothing(me)\n",
        )
    ],
}

CHECKS = {
    "an-unstored-part-pushes-nothing": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::tests::first_sets::a_worker_that_cannot_store_whom_it_knows_accepts_no_first_set",
    "a-link-reorders-its-frames": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::sim::lives::the_frames_of_one_link_arrive_in_the_order_they_went",
    "the-door-lets-every-frame-in": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::sim::growth::join::a_start_nobody_admitted_takes_no_gossip_in",
    "the-growth-faults-cross-the-bound": FAILS + "-p noxerve-runtime --lib -- --exact "
    "sim::growths::losses::a_fault_that_would_leave_no_member_is_refused",
    "unsent-forgets-the-event-that-overtook-it": FAILS
    + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::unsent::an_event_that_overtook_an_unsent_question_asks_it_again",
    "counts-the-first-answer-to-a-place": FAILS
    + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::push::the_last_answer_to_a_place_counts_as_its_worker_goes_on_from_it",
    # Both the scripted run and the model find it.
    "ignores-an-answer-past-its-place": FAILS
    + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::push::an_answer_past_the_place_this_worker_has_asks_again_from_it"
    + " && "
    + FAILS
    + CATCH_UP.format("ends_once_nothing_is_on_its_way"),
    "a-part-without-room-names-nothing": FAILS + CATCH_UP.format("ends_once_nothing_is_on_its_way"),
    "forgets-a-kept-question-on-more": FAILS + CATCH_UP.format("ends_with_answers_out_of_order"),
    "names-no-unsure-pin": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::part::tests::an_unsure_pin_is_named_where_others_name_its_set",
    "asks-a-part-again": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::push::a_late_copy_of_a_part_asks_nothing_more",
    "asks-too-few": FOUR,
    "counts-a-list-unreconciled": FOUR,
    "keeps-a-stale-set-hash": FOUR,
    "asks-only-placement": FOUR,
    "keeps-a-replaced-loss": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::lists::each_list_digest_is_that_of_its_workers",
    "serves-the-live-view": FAILS + "-p noxerve-runtime --lib -- --exact "
    "machines::pins::tests::lists::"
    "a_fetch_after_the_answerer_s_view_grew_takes_the_view_answered_by",
    "adopts-the-asked-set": FAILS + "-p noxerve-runtime --lib -- --exact "
    "replicas::epoch_set_tests::the_set_an_epoch_request_names_changes_no_replica",
}
