"""The bug that plants.py plants in the judge of the costs (docs/benchmarks.md,
How CI decides), with the check that must find it. It drops the item of what a
cost counts from its tolerance, so that a count of none at 30 workers allows
none at 300, and a few lists or their bytes there break a growth."""

from plants_paths import BENCH, FAILS, on

PLANTS = {
    "growth-without-its-item": [
        (
            BENCH + "drift.rs",
            "        least: item(counts, declared, n),\n",
            f"        least: if {on('growth-without-its-item')} {{ 0.0 }} else {{ item(counts, declared, n) }},\n",
        )
    ],
}

CHECKS = {
    "growth-without-its-item": FAILS + "-p noxerve-bench --lib "
    "drift::tests::a_few_items_after_none_keep_a_growth_and_a_square_does_not -- --exact",
}
