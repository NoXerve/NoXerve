//! The search through every order of events: the states seen, by a hash
//! of each, and the settings swept.

use super::*;

/// A fast hash of 128 bits.
pub(super) struct Fingerprint(pub(super) u64, pub(super) u64);

impl Hasher for Fingerprint {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0 ^ word)
            .wrapping_mul(0xFF51_AFD7_ED55_8CCD)
            .rotate_left(31);
        self.1 = (self.1.rotate_left(27) ^ word).wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        self.1 ^= self.1 >> 29;
    }

    fn write_u8(&mut self, n: u8) {
        self.write_u64(n.into());
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(n.into());
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    fn finish(&self) -> u64 {
        self.1
    }
}

impl World {
    /// Calls `f` with every report in the world.
    fn reports(&mut self, mut f: impl FnMut(&mut Report)) {
        for w in &mut self.workers {
            if let Worker::Joining(join) | Worker::Admitted(join, ..) = w {
                f(&mut join.report);
                let asked = join.askers.values_mut();
                let asks = join.addresses.iter_mut().filter_map(|a| match &mut a.at {
                    At::Waiting(_, reports) => Some(reports),
                    _ => None,
                });
                asked
                    .chain(asks)
                    .flat_map(Reports::values_mut)
                    .for_each(&mut f);
            }
        }
        for link in self.links.values_mut() {
            if let Link::Open(frames) = link {
                let reports = frames.iter_mut().flat_map(|(_, reports)| reports);
                reports.for_each(&mut f);
            }
        }
    }

    /// Numbers the reports of each start from 1 on. Only their order
    /// counts, so that worlds that differ in the numbers are one.
    pub(super) fn renumber(&mut self) {
        let mut numbers: Vec<(Start, u64)> = Vec::new();
        self.reports(|r| numbers.push((r.of, r.number)));
        numbers.sort_unstable();
        numbers.dedup();
        self.reports(|r| {
            let first = numbers.partition_point(|n| n.0 < r.of);
            let at = numbers.binary_search(&(r.of, r.number)).expect("a number");
            r.number = (at - first) as u64 + 1;
        });
    }

    pub(super) fn fingerprint(&self) -> u128 {
        let mut h = Fingerprint(0x9E37_79B9_7F4A_7C15, 0xC2B2_AE3D_27D4_EB4F);
        self.hash(&mut h);
        u128::from(h.0) << 64 | u128::from(h.finish())
    }
}

/// Runs `s` through every order of events: the states, or the first law
/// that broke, with the events that led there.
pub(super) fn explore(s: &Setting) -> Result<usize, String> {
    walk(s, false).map_err(|_| walk(s, true).expect_err("the same order of events"))
}

/// Walks the states of `s`, with the events that led to each if `paths`.
fn walk(s: &Setting, paths: bool) -> Result<usize, String> {
    let first = s.world();
    let mut seen = HashSet::from([first.fingerprint()]);
    let mut todo = vec![(first, Vec::new())];
    while let Some((world, path)) = todo.pop() {
        let events = world.events(s);
        if events.is_empty() {
            world
                .settled(s)
                .map_err(|e| format!("{e}\n{s:?}\n{path:?}"))?;
        }
        for event in events {
            let mut next = world.clone();
            let mut path = path.clone();
            if paths {
                path.push(event);
            }
            next.take(s, event)
                .and_then(|()| next.agree(s))
                .map_err(|e| format!("{e}\n{s:?}\n{path:?}"))?;
            next.renumber();
            if seen.insert(next.fingerprint()) {
                todo.push((next, path));
            }
        }
    }
    Ok(seen.len())
}

/// Every way to give each of `n` workers but the members up to `most` of
/// the others' addresses.
pub(super) fn graphs(founding: &[Option<Founding>], most: usize) -> Vec<Vec<BTreeSet<usize>>> {
    let n = founding.len();
    let mut graphs = vec![Vec::new()];
    for (i, f) in founding.iter().enumerate() {
        let sets: Vec<BTreeSet<usize>> = (0..1usize << n)
            .map(|bits| (0..n).filter(|j| bits >> j & 1 == 1).collect())
            .filter(|set: &BTreeSet<usize>| {
                !set.contains(&i) && set.len() <= most && (f.is_some() || set.is_empty())
            })
            .collect();
        graphs = graphs
            .into_iter()
            .flat_map(|g| {
                sets.iter().map(move |set| {
                    let mut g = g.clone();
                    g.push(set.clone());
                    g
                })
            })
            .collect();
    }
    graphs
}

/// Whether `g` comes first among the graphs that differ from it only in
/// which of the workers with one setting is which.
pub(super) fn is_canonical(g: &[BTreeSet<usize>], founding: &[Option<Founding>]) -> bool {
    let n = g.len();
    let mut orders: Vec<Vec<usize>> = vec![Vec::new()];
    for i in 0..n {
        orders = orders
            .into_iter()
            .flat_map(|o| {
                (0..n)
                    .filter(|&j| !o.contains(&j) && founding[i] == founding[j])
                    .map(|j| [o.clone(), vec![j]].concat())
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    orders.iter().all(|order| {
        let mut renamed = vec![BTreeSet::new(); n];
        for (i, set) in g.iter().enumerate() {
            renamed[order[i]] = set.iter().map(|&j| order[j]).collect();
        }
        g <= &renamed[..]
    })
}

/// What a sweep found.
#[derive(Debug, Default)]
pub(super) struct Swept {
    pub(super) settings: usize,
    pub(super) states: usize,
    pub(super) broken: Vec<(Setting, String)>,
}

/// Explores each of `settings`, side by side, and prints how many states
/// it took, and how long. The time is only printed: it decides nothing.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub(super) fn run(settings: &[Setting], label: &str) -> Swept {
    let began = std::time::Instant::now();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let swept = std::sync::Mutex::new(Swept {
        settings: settings.len(),
        ..Swept::default()
    });
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(s) =
                    settings.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let result = explore(s);
                    let mut swept = swept.lock().unwrap();
                    match result {
                        Ok(states) => swept.states += states,
                        Err(e) => swept.broken.push((s.clone(), e)),
                    }
                }
            });
        }
    });
    let swept = swept.into_inner().unwrap();
    eprintln!(
        "{label}: {} settings, {} states, {} broken, {:.1} s",
        swept.settings,
        swept.states,
        swept.broken.len(),
        began.elapsed().as_secs_f64()
    );
    swept
}

pub(super) fn holds(swept: &Swept) {
    if let Some((_, e)) = swept.broken.iter().min_by_key(|(_, e)| e.len()) {
        panic!("{} settings break the laws; {e}", swept.broken.len());
    }
}

/// Whether the sweeps of the nightly run are asked for.
pub(super) fn full() -> bool {
    std::env::var("NOXERVE_JOIN_SWEEP").is_ok_and(|v| v == "full")
}
