//! The law of [`order`]: when a listed path exists, the first stream goes
//! along one, within the bounds of an attempt. And a planted order, the
//! one before it, that breaks it.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::*;

const DOMAIN: &[u8] = b"org.example/relay";

fn salt() -> GroupSalt {
    GroupSalt::derive(b"relays")
}

/// Who links to whom, and what each member lists: the top [`VIA_COUNT`]
/// of its links by a score keyed by itself, as the runtime lists them.
struct Graph {
    view: View,
    edges: BTreeSet<(WorkerId, WorkerId)>,
    via: BTreeMap<WorkerId, Vec<WorkerId>>,
}

impl Graph {
    fn new(n: u64, edges: impl IntoIterator<Item = (WorkerId, WorkerId)>) -> Self {
        let edges: BTreeSet<_> = edges
            .into_iter()
            .filter(|(a, b)| a != b)
            .flat_map(|(a, b)| [(a, b), (b, a)])
            .collect();
        let view = View::new(0, 0..n);
        let via = (0..n)
            .map(|w| {
                let mine: Vec<WorkerId> = (0..n).filter(|&o| edges.contains(&(w, o))).collect();
                let k = mine.len().min(VIA_COUNT);
                let listed = place(&salt(), &View::new(0, mine), b"via", &w.to_be_bytes(), k);
                (w, listed)
            })
            .collect();
        Graph { view, edges, via }
    }

    fn linked(&self, a: WorkerId, b: WorkerId) -> bool {
        self.edges.contains(&(a, b))
    }

    /// Whether either end of the link between `a` and `b` lists the other.
    fn listed(&self, a: WorkerId, b: WorkerId) -> bool {
        self.via[&a].contains(&b) || self.via[&b].contains(&a)
    }

    /// Whether a listed path leads from `s` to `t`.
    fn listed_path(&self, s: WorkerId, t: WorkerId) -> bool {
        self.via[&t].iter().any(|&d| {
            self.linked(s, d)
                || self
                    .view
                    .members()
                    .iter()
                    .any(|&x| x != t && self.linked(s, x) && self.linked(x, d) && self.listed(x, d))
        })
    }
}

/// What worker `me` of the graph knows.
struct Seen<'a> {
    graph: &'a Graph,
    me: WorkerId,
}

impl Links for Seen<'_> {
    fn via(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.graph.via[&worker].clone()
    }
    fn linked(&self, worker: WorkerId) -> bool {
        self.graph.linked(self.me, worker)
    }
    fn unlinked(&self, _: WorkerId) -> bool {
        false
    }
}

/// An order of relays, as `order` gives it.
type Order = fn(&Graph, WorkerId, WorkerId, &[WorkerId], u8) -> Vec<Candidate>;

fn by_order(
    g: &Graph,
    me: WorkerId,
    to: WorkerId,
    exclude: &[WorkerId],
    relays: u8,
) -> Vec<Candidate> {
    let seen = Seen { graph: g, me };
    order(&salt(), DOMAIN, &g.view, me, to, exclude, relays, &seen)
}

/// Planted: the order before, the members `to` lists and then the rest,
/// whatever this worker links to, and [`RELAY_TRIES`] of them in all.
fn planted(g: &Graph, me: WorkerId, to: WorkerId, exclude: &[WorkerId], _: u8) -> Vec<Candidate> {
    let via = &g.via[&to];
    let (listed, rest): (Vec<_>, Vec<_>) = (g.view.members().iter().copied())
        .filter(|&w| w != me && w != to && !exclude.contains(&w))
        .partition(|w| via.contains(w));
    let rank = |ids: Vec<WorkerId>| {
        let n = ids.len();
        place(&salt(), &View::new(0, ids), DOMAIN, &to.to_be_bytes(), n)
    };
    let mut ranked = rank(listed);
    ranked.extend(rank(rest));
    let dial = |w| !g.linked(me, w);
    ranked
        .into_iter()
        .take(RELAY_TRIES)
        .map(|worker| Candidate {
            worker,
            dial: dial(worker),
        })
        .collect()
}

/// One attempt from `s` to `t`: the streams it opened, the members it
/// dialled, and whether the first stream reached `t`.
struct Attempt {
    opened: usize,
    dials: usize,
    first: bool,
    reached: bool,
}

/// The first of `candidates` that `me` can link to, within the dials left.
fn next(
    g: &Graph,
    me: WorkerId,
    candidates: &mut impl Iterator<Item = Candidate>,
    dials: &mut usize,
) -> Option<WorkerId> {
    for c in candidates {
        if c.dial {
            if *dials == DIALS {
                continue;
            }
            *dials += 1;
        }
        if g.linked(me, c.worker) {
            return Some(c.worker);
        }
    }
    None
}

fn attempt(g: &Graph, order: Order, s: WorkerId, t: WorkerId) -> Attempt {
    let mut a = Attempt {
        opened: 0,
        dials: 0,
        first: false,
        reached: false,
    };
    let mut candidates = order(g, s, t, &[], 2).into_iter();
    while a.opened < RELAY_TRIES {
        let Some(x) = next(g, s, &mut candidates, &mut a.dials) else {
            break;
        };
        a.opened += 1;
        let reached = g.linked(x, t) || {
            let mut dials = 0;
            let mut second = order(g, x, t, &[s], 1).into_iter();
            // The relay's first link that links to `t` too.
            let mut tries = 0;
            let mut found = false;
            while tries < RELAY_TRIES {
                let Some(d) = next(g, x, &mut second, &mut dials) else {
                    break;
                };
                tries += 1;
                if g.linked(d, t) {
                    found = true;
                    break;
                }
            }
            found
        };
        if reached {
            a.reached = true;
            a.first = a.opened == 1;
            break;
        }
    }
    a
}

/// The law: whenever a listed path leads from `s` to `t`, the first stream
/// reaches `t`; no attempt opens more than [`RELAY_TRIES`] streams or dials
/// more than [`DIALS`] members.
fn holds(g: &Graph, order: Order) -> Result<(), String> {
    for &s in g.view.members() {
        for &t in g.view.members() {
            if s == t || g.linked(s, t) {
                continue;
            }
            let a = attempt(g, order, s, t);
            if a.opened > RELAY_TRIES || a.dials > DIALS {
                return Err(format!(
                    "{s} to {t}: {} streams, {} dials",
                    a.opened, a.dials
                ));
            }
            if g.listed_path(s, t) && !a.first {
                return Err(format!(
                    "{s} to {t}: a listed path, and the first stream misses it"
                ));
            }
        }
    }
    Ok(())
}

/// The graph where the order before misses: `t` links only to 1, 2 and 3,
/// which `s` cannot link to, and `x` links to all but `t`.
fn three_miss() -> (Graph, WorkerId, WorkerId) {
    let (s, x, t) = (0, 4, 5);
    let mut edges = vec![(s, x)];
    for d in 1..=3 {
        edges.extend([(d, t), (d, x)]);
    }
    (Graph::new(6, edges), s, t)
}

#[test]
fn the_first_stream_takes_a_listed_path_where_three_tries_missed() {
    let (g, s, t) = three_miss();
    assert!(g.listed_path(s, t));
    let a = attempt(&g, by_order, s, t);
    assert!(a.first, "the first stream did not reach {t}");
    holds(&g, by_order).unwrap();
}

/// The planted order: on the same graph, every try goes to a member that
/// `s` cannot link to.
#[test]
fn the_order_before_is_found() {
    let (g, s, t) = three_miss();
    assert!(!attempt(&g, planted, s, t).reached);
    let broken = holds(&g, planted).unwrap_err();
    assert!(broken.contains("misses"), "{broken}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Random graphs, sparse and dense.
    #[test]
    fn the_first_stream_takes_a_listed_path_whenever_there_is_one(
        n in 4u64..24,
        edges in proptest::collection::vec((0u64..24, 0u64..24), 0..80),
    ) {
        let edges = edges.into_iter().filter(|&(a, b)| a < n && b < n);
        let g = Graph::new(n, edges);
        if let Err(broken) = holds(&g, by_order) {
            return Err(TestCaseError::fail(broken));
        }
    }
}
