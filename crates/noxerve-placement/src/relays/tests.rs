//! The law of [`order`]: when a listed path exists, the first stream goes
//! along one, within the bounds of an attempt, whether a dial that cannot
//! open fails at once or hangs. And two planted orders that break it: the
//! one of three tries, and one that dials before it takes the paths it
//! holds. A relay that answered it has no path comes last, and a list
//! leaves no member out.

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
    /// The members that say their list names all their links.
    dialled: BTreeSet<WorkerId>,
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
        Graph {
            view,
            edges,
            via,
            dialled: BTreeSet::new(),
        }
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
    fn no_path(&self, _: WorkerId, _: WorkerId) -> bool {
        false
    }
    fn unlinked(&self, _: WorkerId) -> bool {
        false
    }
    fn held(&self) -> Vec<WorkerId> {
        (self.graph.view.members().iter().copied())
            .filter(|&w| self.graph.linked(self.me, w))
            .collect()
    }
    fn dialled(&self, worker: WorkerId) -> bool {
        self.graph.dialled.contains(&worker)
    }
    fn listing(&self, worker: WorkerId) -> Vec<WorkerId> {
        (self.graph.via.iter())
            .filter(|(_, v)| v.contains(&worker))
            .map(|(&w, _)| w)
            .collect()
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

/// What a dial to a member that cannot be linked to does.
#[derive(Clone, Copy, Debug)]
enum Dial {
    /// It fails at once, and the attempt goes on.
    Fails,
    /// It never ends: the attempt ends with it, whatever its deadline.
    Hangs,
}

/// The first of `candidates` that `me` can link to, within the dials left.
fn next(
    g: &Graph,
    me: WorkerId,
    candidates: &mut impl Iterator<Item = Candidate>,
    dials: &mut usize,
    dial: Dial,
) -> Option<WorkerId> {
    for c in candidates {
        if c.dial {
            if *dials == DIALS {
                continue;
            }
            *dials += 1;
            if matches!(dial, Dial::Hangs) && !g.linked(me, c.worker) {
                return None;
            }
        }
        if g.linked(me, c.worker) {
            return Some(c.worker);
        }
    }
    None
}

fn attempt(g: &Graph, order: Order, s: WorkerId, t: WorkerId, dial: Dial) -> Attempt {
    let mut a = Attempt {
        opened: 0,
        dials: 0,
        first: false,
        reached: false,
    };
    let mut candidates = order(g, s, t, &[], 2).into_iter();
    while a.opened < RELAY_TRIES {
        let Some(x) = next(g, s, &mut candidates, &mut a.dials, dial) else {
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
                let Some(d) = next(g, x, &mut second, &mut dials, dial) else {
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
/// reaches `t`, also where every dial that cannot open hangs; no attempt
/// opens more than [`RELAY_TRIES`] streams or dials more than [`DIALS`]
/// members.
fn holds(g: &Graph, order: Order) -> Result<(), String> {
    holds_with(g, order, Dial::Fails)?;
    holds_with(g, order, Dial::Hangs)
}

fn holds_with(g: &Graph, order: Order, dial: Dial) -> Result<(), String> {
    for &s in g.view.members() {
        for &t in g.view.members() {
            if s == t || g.linked(s, t) {
                continue;
            }
            let a = attempt(g, order, s, t, dial);
            if a.opened > RELAY_TRIES || a.dials > DIALS {
                return Err(format!(
                    "{s} to {t}: {} streams, {} dials",
                    a.opened, a.dials
                ));
            }
            if g.listed_path(s, t) && !a.first {
                return Err(format!(
                    "{s} to {t}: a listed path, and the first stream misses it where a dial {dial:?}"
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
    for dial in [Dial::Fails, Dial::Hangs] {
        let a = attempt(&g, by_order, s, t, dial);
        assert!(
            a.first,
            "the first stream did not reach {t} where a dial {dial:?}"
        );
    }
    holds(&g, by_order).unwrap();
}

/// The planted order: on the same graph, every try goes to a member that
/// `s` cannot link to.
#[test]
fn the_order_before_is_found() {
    let (g, s, t) = three_miss();
    assert!(!attempt(&g, planted, s, t, Dial::Fails).reached);
    let broken = holds(&g, planted).unwrap_err();
    assert!(broken.contains("misses"), "{broken}");
}

/// Planted: the members `to` lists that need a dial before the members
/// this worker holds a link to that a listed link joins to them.
fn dials_first(
    g: &Graph,
    me: WorkerId,
    to: WorkerId,
    exclude: &[WorkerId],
    relays: u8,
) -> Vec<Candidate> {
    let mut ranked = by_order(g, me, to, exclude, relays);
    let via = &g.via[&to];
    let held = ranked
        .iter()
        .take_while(|c| !c.dial && via.contains(&c.worker))
        .count();
    let (listed, rest): (Vec<_>, Vec<_>) = ranked
        .split_off(held)
        .into_iter()
        .partition(|c| c.dial && via.contains(&c.worker));
    ranked.extend(listed);
    ranked.extend(rest);
    ranked
}

/// The planted order that dials first: where dials fail at once it still
/// takes the listed path first, but a dial that hangs ends the attempt
/// before it.
#[test]
fn the_order_that_dials_first_is_found() {
    let (g, s, t) = three_miss();
    assert!(attempt(&g, dials_first, s, t, Dial::Fails).first);
    assert!(!attempt(&g, dials_first, s, t, Dial::Hangs).reached);
    let broken = holds(&g, dials_first).unwrap_err();
    assert!(broken.contains("Hangs"), "{broken}");
}

/// A member that accepted none of its links may accept none, so every path
/// to it runs through a link it holds: it lists them all, up to
/// [`VIA_ALONE`], and a path through any of them is a listed one. A member
/// that accepted a link lists [`VIA_COUNT`].
#[test]
fn a_member_that_accepted_no_link_lists_every_link_it_holds() {
    assert_eq!(via_count(VIA_ALONE + 2, false), VIA_ALONE);
    assert_eq!(via_count(VIA_ALONE + 2, true), VIA_COUNT);
    // `t` (9) dialled 1 to 8 and accepted no link; `s` (0) links to one of
    // them.
    let ends = View::new(0, 1..=8);
    let k = via_count(ends.members().len(), false);
    let listed = place(&salt(), &ends, b"via", &9u64.to_be_bytes(), k);
    for d in 1..=8 {
        let mut g = Graph::new(10, (1..=8).map(|w| (w, 9)).chain([(0, d)]));
        g.via.insert(9, listed.clone());
        g.dialled.insert(9);
        assert!(
            g.listed_path(0, 9),
            "the path through {d} is not listed: {listed:?}"
        );
    }
}

/// What a member lists is a hint: a list is cut at [`VIA_ALONE`] and may
/// be stale. A member that dialled ten lists eight, and says it dialled
/// every link it holds; when only the ninth and the tenth still link to
/// it, the last relay, which holds links to them, tries the eight on the
/// list first, and then them; one of them that lists the member, before
/// the eight. Without the flag it tries them first.
#[test]
fn the_last_relay_tries_the_members_a_full_list_leaves_out() {
    // `t` (13) dialled 1 to 10 and lists 1 to 8, which no longer link to
    // it; the relay `x` (0) links to 9 and 10, and to 11.
    let mut edges: Vec<(WorkerId, WorkerId)> = vec![(9, 13), (10, 13)];
    edges.extend([(0, 9), (0, 10), (0, 11)]);
    let mut g = Graph::new(14, edges);
    g.via.insert(13, (1..=8).collect());
    g.via.insert(9, vec![0]);
    g.via.insert(10, vec![0]);
    g.dialled.insert(13);
    let ranked = by_order(&g, 0, 13, &[], 1);
    let listed: BTreeSet<WorkerId> = ranked[..8].iter().map(|c| c.worker).collect();
    assert_eq!(listed, (1..=8).collect(), "{ranked:?}");
    assert!(ranked[..8].iter().all(|c| c.dial), "{ranked:?}");
    let held: BTreeSet<WorkerId> = ranked[8..].iter().map(|c| c.worker).collect();
    assert_eq!(held, BTreeSet::from([9, 10, 11]), "{ranked:?}");
    g.via.insert(9, vec![13]);
    let ranked = by_order(&g, 0, 13, &[], 1);
    assert_eq!(ranked[0].worker, 9, "{ranked:?}");
    assert!(ranked[1..9].iter().all(|c| c.dial), "{ranked:?}");

    g.dialled.clear();
    let ranked = by_order(&g, 0, 13, &[], 1);
    let held: BTreeSet<WorkerId> = (ranked.iter())
        .take_while(|c| !c.dial)
        .map(|c| c.worker)
        .collect();
    assert_eq!(held, BTreeSet::from([9, 10, 11]), "{ranked:?}");
    let listed: BTreeSet<WorkerId> = ranked[3..].iter().map(|c| c.worker).collect();
    assert!((1..=8).all(|d| listed.contains(&d)), "{ranked:?}");
}

/// A member that says it dialled every link it holds puts the members it
/// lists first for the last relay, dialled or not; a flag that went
/// stale, as when the member accepted a link a moment ago, leaves no link
/// of the relay out: the one it accepted is still tried, after them.
#[test]
fn a_stale_dialled_flag_still_reaches_the_member_through_a_link_it_leaves_out() {
    // `t` (9) lists 1 to 4 and says it dialled them all; none links to it
    // any more, but 5, which it accepted a link from since, does. The relay
    // `x` (0) links to 5 and 6, and to 1.
    let edges = [(5, 9), (0, 5), (0, 6), (0, 1)];
    let mut g = Graph::new(10, edges);
    g.via.insert(9, vec![1, 2, 3, 4]);
    // 5 does not list 9 yet either.
    g.via.insert(5, vec![0]);
    g.dialled.insert(9);
    let ranked: Vec<WorkerId> = by_order(&g, 0, 9, &[], 1)
        .iter()
        .map(|c| c.worker)
        .collect();
    assert_eq!(&ranked[..1], [1], "{ranked:?}");
    let mut dialled = ranked[1..4].to_vec();
    dialled.sort_unstable();
    assert_eq!(dialled, [2, 3, 4], "{ranked:?}");
    let mut rest = ranked[4..].to_vec();
    rest.sort_unstable();
    assert_eq!(rest, [5, 6], "{ranked:?}");
    // Without the flag, the links the relay holds come before the dials.
    g.dialled.clear();
    let ranked: Vec<WorkerId> = by_order(&g, 0, 9, &[], 1)
        .iter()
        .map(|c| c.worker)
        .collect();
    assert!(ranked[..3].contains(&5), "{ranked:?}");
}

/// What worker `me` knows, with the relays that answered it that they
/// have no path to a worker.
struct Marked<'a> {
    seen: Seen<'a>,
    marks: BTreeSet<(WorkerId, WorkerId)>,
}

impl Links for Marked<'_> {
    fn via(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.seen.via(worker)
    }
    fn linked(&self, worker: WorkerId) -> bool {
        self.seen.linked(worker)
    }
    fn no_path(&self, relay: WorkerId, to: WorkerId) -> bool {
        self.marks.contains(&(relay, to))
    }
    fn unlinked(&self, worker: WorkerId) -> bool {
        self.seen.unlinked(worker)
    }
    fn held(&self) -> Vec<WorkerId> {
        self.seen.held()
    }
    fn dialled(&self, worker: WorkerId) -> bool {
        self.seen.dialled(worker)
    }
    fn listing(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.seen.listing(worker)
    }
}

/// A relay that answered that it has no path to a worker comes after
/// every relay that did not, in the order to that worker only, and is
/// never left out: the path may come back.
#[test]
fn a_relay_that_answered_it_has_no_path_comes_last() {
    // `t` (9) links to 1 to 4; the relay `x` (0) links to 2 and 3.
    let mut edges: Vec<(WorkerId, WorkerId)> = (1..=4).map(|d| (d, 9)).collect();
    edges.extend([(0, 2), (0, 3), (5, 6)]);
    let g = Graph::new(10, edges);
    let ranked = |marks: &[(WorkerId, WorkerId)], to| {
        let links = Marked {
            seen: Seen { graph: &g, me: 0 },
            marks: marks.iter().copied().collect(),
        };
        let order = order(&salt(), DOMAIN, &g.view, 0, to, &[], 2, &links);
        order.into_iter().map(|c| c.worker).collect::<Vec<_>>()
    };
    let plain = ranked(&[], 9);
    let marked = ranked(&[(2, 9)], 9);
    assert_eq!(marked.last(), Some(&2), "{marked:?}");
    let without = |v: &[WorkerId]| v.iter().copied().filter(|&w| w != 2).collect::<Vec<_>>();
    assert_eq!(without(&marked), without(&plain));
    assert_eq!(ranked(&[(2, 9)], 6), ranked(&[], 6));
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
