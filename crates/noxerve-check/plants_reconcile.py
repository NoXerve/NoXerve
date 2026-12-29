"""The bugs of reconciliation (docs/foundations.md, R14) that plants.py
plants, each with the check that must find it."""

from plants_paths import FAILS, REPLICATION, on

PLANTS = {
    # A copy that can't fit in its gift what the other copy lacks tells
    # that copy to compare the span of those ranges, by a check that never
    # matches, instead of asking about them again itself. The span may hold
    # names that its own exchange still asks about, and two exchanges then
    # bring an item twice.
    "tells-the-other-to-ask": [
        (
            REPLICATION + "reconcile/machine/ask.rs",
            "        for range in again.into_iter().rev() {\n"
            "            self.ask_again(from, range);\n"
            "        }\n",
            "        let span = again.first().zip(again.last());\n"
            "        let span = span.map(|(a, b)| Range::new(a.from.clone(), b.to.clone()));\n"
            f"        if {on('tells-the-other-to-ask')}\n"
            "            && let Some(span) = span\n"
            "        {\n"
            "            let never = Digest { count: u64::MAX, ..Digest::default() };\n"
            "            checks.push((span, never));\n"
            "        } else {\n"
            "            for range in again.into_iter().rev() {\n"
            "                self.ask_again(from, range);\n"
            "            }\n"
            "        }\n",
        )
    ],
    # A copy that checks more ranges than a gift holds joins neighbours
    # into spans across the names that it still asks about, so the other
    # copy compares them while it asks.
    "joins-across-an-asked-range": [
        (
            REPLICATION + "reconcile/machine/ask.rs",
            "                        asking.within(&span).is_empty()\n",
            "                        asking.within(&span).is_empty()\n"
            f"                            || {on('joins-across-an-asked-range')}\n",
        )
    ],
    # A copy that waits to compare ranges with another joins them into
    # their span, so two checks that differ, apart around a range that the
    # other copy still asks about, start a comparison of that range too.
    "joins-the-differing-checks": [
        (
            REPLICATION + "reconcile/machine.rs",
            "                waits.insert(range.clone());\n"
            "            }\n"
            "            *known |= differs;\n",
            "                waits.insert(range.clone());\n"
            "            }\n"
            f"            if {on('joins-the-differing-checks')}\n"
            "                && let Some(span) = waits.span()\n"
            "            {\n"
            "                *waits = Ranges::of(span);\n"
            "            }\n"
            "            *known |= differs;\n",
        )
    ],
    # A copy that has as many ranges to compare with another as it keeps
    # still answers that copy by rank, and joins the ranges that its gifts
    # then check into their span, instead of holding them back.
    "spans-past-the-limit": [
        (
            REPLICATION + "reconcile/machine.rs",
            "        self.limits.kept.saturating_sub(waiting + compared)\n",
            f"        if {on('spans-past-the-limit')} {{\n"
            "            return usize::MAX;\n"
            "        }\n"
            "        self.limits.kept.saturating_sub(waiting + compared)\n",
        ),
        (
            REPLICATION + "reconcile/machine.rs",
            "                        self.wait(from, Ranges::of(range), true);\n",
            "                        self.wait(from, Ranges::of(range), true);\n"
            f"                        if {on('spans-past-the-limit')}\n"
            "                            && let Some((_, waits, _)) =\n"
            "                                self.later.iter_mut().find(|(w, ..)| *w == from)\n"
            "                            && waits.len() > self.limits.kept\n"
            "                            && let Some(span) = waits.span()\n"
            "                        {\n"
            "                            *waits = Ranges::of(span);\n"
            "                        }\n",
        ),
    ],
    # A copy takes apart every check that a gift carries, also those it
    # never lent, so a copy that sends many fills what waits beyond `kept`.
    "takes-unlent-checks": [
        (
            REPLICATION + "reconcile/machine.rs",
            "                for (range, theirs) in checks.by_ref().take(lent) {\n",
            f"                let lent = if {on('takes-unlent-checks')} {{\n"
            "                    usize::MAX\n"
            "                } else {\n"
            "                    lent\n"
            "                };\n"
            "                for (range, theirs) in checks.by_ref().take(lent) {\n",
        )
    ],
    # A copy reads the checks it never lent, hashing each range, and lets
    # the range that covers those that differ wait as known to differ, so a
    # copy that sends many makes it work for each.
    "hashes-unlent-checks": [
        (
            REPLICATION + "reconcile/machine.rs",
            "                for (range, _) in checks {\n"
            "                    beyond.insert(range);\n"
            "                }\n",
            "                let mut known = false;\n"
            "                for (range, theirs) in checks {\n"
            f"                    if {on('hashes-unlent-checks')} {{\n"
            "                        if self.check_range(&range, &BTreeSet::new()) == theirs {\n"
            "                            continue;\n"
            "                        }\n"
            "                        known = true;\n"
            "                    }\n"
            "                    beyond.insert(range);\n"
            "                }\n"
            "                if known && let Some(span) = beyond.span() {\n"
            "                    self.wait(from, Ranges::of(span), true);\n"
            "                }\n",
        )
    ],
    # A copy lets the ranges that wait for another grow past `kept` as
    # checks beyond what was lent come, instead of joining them into one.
    "skips-the-join": [
        (
            REPLICATION + "reconcile/machine.rs",
            "            && waits.len() + compared > kept\n",
            "            && waits.len() + compared > kept\n"
            f"            && !{on('skips-the-join')}\n",
        )
    ],
    # A copy drops the checks of a gift beyond what it lent, so a gift that
    # comes late, by a second link or after a leave and a return, leaves a
    # range that differs uncompared.
    "drops-checks-past-lent": [
        (
            REPLICATION + "reconcile/machine.rs",
            "                if let Some(span) = beyond.span() {\n",
            "                if let Some(span) = beyond\n"
            "                    .span()\n"
            f"                    .filter(|_| !{on('drops-checks-past-lent')})\n"
            "                {\n",
        )
    ],
    # A gift without checks, such as one for a kept answer, takes what the
    # next answer by rank lent, so the checks of the gift for that answer
    # are not taken apart.
    "kept-gift-takes-lent": [
        (
            REPLICATION + "reconcile/machine.rs",
            "                let lent = if checks.is_empty() {\n",
            "                let lent = if checks.is_empty()\n"
            f"                    && !{on('kept-gift-takes-lent')}\n"
            "                {\n",
        )
    ],
}

CHECKS = {
    "hashes-unlent-checks": FAILS + "-p noxerve-replication --test reconcile_ranks "
    "unlent_checks_wait_as_one_range -- --exact",
    "skips-the-join": FAILS + "-p noxerve-replication --test reconcile_ranks "
    "unlent_checks_join_what_waits_past_kept -- --exact",
    "takes-unlent-checks": FAILS + "-p noxerve-replication --test reconcile_ranks "
    "unlent_checks_wait_as_one_range -- --exact",
    "drops-checks-past-lent": FAILS + "-p noxerve-replication --test reconcile_ranks "
    "gifts_that_come_in_another_order_are_compared -- --exact",
    "kept-gift-takes-lent": FAILS + "-p noxerve-replication --test reconcile_ranks "
    "a_gift_for_a_kept_answer_takes_nothing_lent -- --exact",
    "spans-past-the-limit": FAILS + "-p noxerve-replication --test reconcile_ranks "
    "a_copy_that_names_more_ranges_than_the_limit_is_held_back -- --exact",
    "joins-the-differing-checks": FAILS + "-p noxerve-replication --test reconcile_ranks "
    "checks_that_differ_are_compared_apart -- --exact",
    "joins-across-an-asked-range": FAILS + "-p noxerve-replication --test reconcile_limits "
    "a_gift_checks_no_span_over_names_its_copy_still_asks_about -- --exact",
    "tells-the-other-to-ask": FAILS + "-p noxerve-replication --test laws "
    "reconcile::what_a_gift_cannot_hold_crosses_once -- --exact",
}
