"""Adds seeded walks to the waits model of an older commit, with runs cut
at 2,000 messages, to see whether its failures are older than the walks."""
import re

SRC = "crates/noxerve-check/src/waits_model.rs"
TEST = "crates/noxerve-check/tests/waits_model.rs"

s = open(SRC).read()
assert s.count("w.sent <= BOUND + 1") == 1, "the cut"
s = s.replace("w.sent <= BOUND + 1", "w.sent <= 2000")
open(SRC, "w").write(s)

t = open(TEST).read()
t = t.replace("use stateright::{", "use stateright::{UniformChooser, ", 1)
t += '''
#[test]
fn old_walks() {
    let mut models = vec![("late", late(), 1u64), ("missed", missed(), 5)];
    for r in [0u8, 1] {
        let mut m = WaitsModel::pattern(TWO_MAKE_WAY);
        m.reranks = r;
        models.push(("within_bound", m, 3 + r as u64));
    }
    models.push(("pattern 59", WaitsModel::pattern(59), 59));
    for (name, m, seed) in models {
        for s in 0..3u64 {
            let seed = seed + 1000 * s;
            let most = Arc::new(AtomicU32::new(0));
            let seen = most.clone();
            let c = (m.clone().checker().threads(threads()))
                .visitor(move |p: Path<World, _>| {
                    seen.fetch_max(p.last_state().sent, Ordering::Relaxed);
                })
                .target_state_count(2_000_000)
                .target_max_depth(20_000)
                .spawn_simulation(seed, UniformChooser)
                .join();
            let found: Vec<_> = [HOLDER, BOUNDED, ONE, NAMING, ASKED, NEWEST]
                .into_iter()
                .filter(|n| c.discovery(n).is_some())
                .collect();
            eprintln!(
                "OLD {name} seed {seed}: {} states, at most {} messages, failed: {found:?}",
                c.state_count(),
                most.load(Ordering::Relaxed)
            );
        }
    }
}
'''
open(TEST, "w").write(t)
