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
}

CHECKS = {
    "tells-the-other-to-ask": FAILS + "-p noxerve-replication --test laws "
    "reconcile::what_a_gift_cannot_hold_crosses_once -- --exact",
}
