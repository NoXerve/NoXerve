//! Runs of more workers in random orders of events, with the frames of each
//! link kept apart, several crashes, and workers that are admitted but not in
//! the group yet.

use super::*;

/// A run of events in a random order.
fn random_run(seed: u64) -> Result<(Setting, World), String> {
    let mut x = seed;
    let mut below = move |n: usize| {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    };
    let n = 3 + below(4);
    let crashes = below(3) as u32;
    let raises = below(3) as u32;
    let (falls, lates) = (below(3) as u32, below(3) as u32);
    let founding: Vec<Option<Founding>> = (0..n)
        .map(|i| match (i, below(6)) {
            (0, _) => FOUND,
            (_, 0) => MEMBER,
            (_, 1) if crashes == 0 => FOUND,
            (_, 1..=3) => FAIL,
            _ => WAIT,
        })
        .collect();
    let many = 1 + below(3);
    let addresses: Vec<BTreeSet<usize>> = (0..n)
        .map(|i| {
            if founding[i].is_none() {
                return BTreeSet::new();
            }
            (0..many).map(|_| below(n)).filter(|&j| j != i).collect()
        })
        .collect();
    let cut = (0..below(3)).map(|_| (below(n), below(n))).collect();
    let s = Setting {
        addresses,
        cut,
        founding,
        rule: Rule::Closed,
        attempts: ATTEMPTS,
        crashes,
        raises,
        falls,
        lates,
        limbo: true,
        rising: None,
        amnesia: false,
        frames: true,
        losses: 0,
        downs: 0,
        one: false,
        remembered: Vec::new(),
        lost: None,
        recorded: Vec::new(),
        bound: None,
        whole: false,
    };
    let mut world = s.world();
    let mut path = Vec::new();
    loop {
        let events = world.events(&s);
        if events.is_empty() {
            break;
        }
        let event = events[below(events.len())];
        path.push(event);
        assert!(path.len() < 100_000, "seed {seed} does not end: {s:?}");
        world
            .take(&s, event)
            .and_then(|()| world.agree(&s))
            .map_err(|e| format!("seed {seed}: {e}\n{s:?}\n{path:?}"))?;
    }
    world
        .settled(&s)
        .map_err(|e| format!("seed {seed}: {e}\n{s:?}\n{path:?}"))?;
    Ok((s, world))
}

#[test]
fn random_orders_of_events_hold_the_laws() {
    let runs = if full() { 1_000_000 } else { 5_000 };
    for seed in 0..runs {
        let (s, world) = random_run(seed).unwrap_or_else(|e| panic!("{e}"));
        if seed % 50 == 0 {
            law::determinism(|| s.join(0, 1, None), &world.taken).unwrap();
            law::whole_state(s.join(0, 1, None), &world.taken).unwrap();
        }
    }
}
