//! Relays for members that others cannot reach directly.
//!
//! A tenth of the members accept no links: each holds direct links only to
//! the eight members it dialled itself. A twentieth are **fenced**: they
//! hold direct links only to the eight members they dialled, and can open
//! no other. As the runtime library does (`mesh/relay.rs`), each member
//! lists up to three of its direct links in its metadata, the top three by
//! a rendezvous score keyed by its own id (domain `<service>/via`), and
//! every member orders the relays it tries by
//! [`noxerve_placement::relays::order`], the one rule the runtime library
//! calls too.
//!
//! The model measures what that rule promises: from members that may link
//! to anyone, one hop, the same relay for everyone, load spread over the
//! members, and, when a relay fails, the same next relay for everyone,
//! also before the targets that listed it list another. From fenced
//! members, which can link to none of the members a target lists, a path of
//! two relays found by the first stream, at a bounded cost per attempt. It
//! also reports how many targets of *other* relays move when a relay
//! fails: a target that listed the failed member among its three lists
//! another in its place, and that one can outrank its first relay.

use crate::report::{Limit, Report};
use crate::{Args, salt};
use noxerve_membership::Rng;
use noxerve_placement::relays::{self, Candidate, DIALS, Links, RELAY_TRIES, VIA_COUNT};
use noxerve_placement::{View, WorkerId, place};
use std::collections::{BTreeMap, BTreeSet};

const DIALLED: usize = 8;
const SERVICE: &[u8] = b"org.example.sim";

/// A member that stands for every member that may open a link to anyone:
/// it is in no view, so no order leaves it out.
const ANY: WorkerId = WorkerId::MAX;

/// Who links to whom.
struct Group {
    view: View,
    /// Members that accept no links, and fenced ones: the members each
    /// dialled, its only links.
    dialled: BTreeMap<WorkerId, Vec<WorkerId>>,
    fenced: BTreeSet<WorkerId>,
    /// What each member lists.
    via: BTreeMap<WorkerId, Vec<WorkerId>>,
    /// A member that failed: it links to nobody, and nobody to it.
    failed: Option<WorkerId>,
}

impl Group {
    /// Whether `a` can have a link to `b`: one it opens, or one `b` holds.
    /// A member that accepts no links holds only those it dialled, and a
    /// fenced one can open no other; the rest can open a link to anyone
    /// that accepts it.
    fn links(&self, a: WorkerId, b: WorkerId) -> bool {
        if a == b || Some(a) == self.failed || Some(b) == self.failed {
            return false;
        }
        let dialled =
            |x: WorkerId, y: WorkerId| self.dialled.get(&x).is_some_and(|d| d.contains(&y));
        if self.dialled.contains_key(&b) {
            dialled(b, a)
        } else {
            !self.fenced.contains(&a) || dialled(a, b)
        }
    }

    /// The members `w` may hold a direct link with.
    fn near(&self, w: WorkerId) -> Vec<WorkerId> {
        match self.dialled.get(&w) {
            Some(d) => d.iter().copied().filter(|&o| self.links(w, o)).collect(),
            None => (self.view.members().iter().copied())
                .filter(|&o| self.links(w, o) && self.links(o, w))
                .collect(),
        }
    }

    /// The top [`VIA_COUNT`] of a member's direct links, by a score keyed
    /// by its own id.
    fn listed(&self, w: WorkerId) -> Vec<WorkerId> {
        let direct = self.near(w);
        let domain = [SERVICE, b"/via"].concat();
        let n = VIA_COUNT.min(direct.len());
        place(&salt(), &View::new(0, direct), &domain, &w.to_be_bytes(), n)
    }

    /// Whether a listed path leads from fenced `s` to `d`: `d` lists the
    /// last relay, and the link before it is listed at either end.
    fn listed_path(&self, s: WorkerId, d: WorkerId) -> bool {
        let lists =
            |a: WorkerId, b: WorkerId| self.via[&a].contains(&b) || self.via[&b].contains(&a);
        let first = self.near(s);
        self.via[&d].iter().any(|&v| {
            self.links(s, v)
                || first
                    .iter()
                    .any(|&x| x != d && self.links(x, v) && lists(x, v))
        })
    }

    /// Whether any path of at most two relays leads from fenced `s` to
    /// `d`, which accepts no links.
    fn any_path(&self, s: WorkerId, d: WorkerId) -> bool {
        let last: Vec<WorkerId> = self
            .near(d)
            .into_iter()
            .filter(|&v| self.links(v, d))
            .collect();
        self.near(s)
            .into_iter()
            .any(|x| self.links(x, d) || last.iter().any(|&v| self.links(x, v)))
    }
}

/// What member `me` knows, as it orders relays; [`ANY`] links to every
/// member that may link to anyone.
struct Seen<'a> {
    group: &'a Group,
    me: WorkerId,
    /// The `via` lists it goes by, which may be older than the group's.
    via: &'a BTreeMap<WorkerId, Vec<WorkerId>>,
}

impl Links for Seen<'_> {
    fn via(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.via.get(&worker).cloned().unwrap_or_default()
    }
    fn linked(&self, worker: WorkerId) -> bool {
        self.group.links(self.me, worker)
    }
    fn unlinked(&self, _: WorkerId) -> bool {
        false
    }
}

fn order(
    g: &Group,
    via: &BTreeMap<WorkerId, Vec<WorkerId>>,
    me: WorkerId,
    to: WorkerId,
    exclude: &[WorkerId],
    hops: u8,
) -> Vec<Candidate> {
    let domain = [SERVICE, b"/relay"].concat();
    let seen = Seen { group: g, me, via };
    relays::order(&salt(), &domain, &g.view, me, to, exclude, hops, &seen)
}

/// One attempt from `s` to `d`, each relay taking candidates in its own
/// order: the streams it opened, the members it dialled, and whether the
/// first stream reached `d`.
#[derive(Default)]
struct Attempt {
    opened: usize,
    dials: usize,
    reached: bool,
    first: bool,
}

fn attempt(
    g: &Group,
    via: &BTreeMap<WorkerId, Vec<WorkerId>>,
    s: WorkerId,
    d: WorkerId,
) -> Attempt {
    let mut a = Attempt::default();
    for c in order(g, via, s, d, &[], 2) {
        if a.opened == RELAY_TRIES {
            break;
        }
        if c.dial {
            if a.dials == DIALS {
                continue;
            }
            a.dials += 1;
        }
        if !g.links(s, c.worker) {
            continue;
        }
        a.opened += 1;
        let x = c.worker;
        let passed = g.links(x, d) || {
            // The relay takes the first of its own candidates it links to.
            let mut dials = 0;
            let next = order(g, via, x, d, &[s], 1).into_iter().find(|c| {
                if c.dial {
                    dials += 1;
                }
                dials <= DIALS && g.links(x, c.worker)
            });
            next.is_some_and(|v| g.links(v.worker, d))
        };
        if passed {
            a.reached = true;
            a.first = a.opened == 1;
            break;
        }
    }
    a
}

pub fn run(args: &Args, r: &mut Report) {
    const S: &str = "relays";
    let n = args.members();
    let mut rng = Rng::new(args.seed ^ 0x7e1a);
    let hidden: BTreeSet<WorkerId> = (0..n).filter(|_| rng.chance(0.1)).collect();
    let fenced: BTreeSet<WorkerId> = (0..n)
        .filter(|w| !hidden.contains(w) && rng.chance(0.05))
        .collect();
    let open: Vec<WorkerId> = (0..n)
        .filter(|w| !hidden.contains(w) && !fenced.contains(w))
        .collect();
    let dialled: BTreeMap<WorkerId, Vec<WorkerId>> = (hidden.iter().chain(&fenced))
        .map(|&d| {
            let mut dialled = BTreeSet::new();
            while dialled.len() < DIALLED.min(open.len()) {
                dialled.insert(open[rng.index(open.len())]);
            }
            (d, dialled.into_iter().collect())
        })
        .collect();
    let mut group = Group {
        view: View::new(0, 0..n),
        dialled,
        fenced,
        via: BTreeMap::new(),
        failed: None,
    };
    group.via = (0..n).map(|w| (w, group.listed(w))).collect();

    // The first relay of every hidden member, as seen by every member that
    // may link to anyone and needs one, and as seen once a relay has failed.
    let first = relay_choices(&group, &group.via, &hidden);
    let disagreements: u64 = first.values().map(|c| c.disagreements).sum();
    let pairs: u64 = first.values().map(|c| c.requesters).sum();
    let one_hop: u64 = first.values().map(|c| c.one_hop).sum();
    let mut load: BTreeMap<WorkerId, u64> = BTreeMap::new();
    for c in first.values() {
        *load.entry(c.relay).or_default() += 1;
    }
    let busiest = load
        .iter()
        .max_by_key(|&(w, l)| (l, std::cmp::Reverse(*w)))
        .map(|(&w, &l)| (w, l))
        .unwrap_or((0, 0));
    let relaying = load.len().max(1) as f64;

    // The busiest relay fails. Before the targets that listed it list
    // another, the members that need a relay go by the lists before.
    let stale = group.via.clone();
    group.failed = Some(busiest.0);
    let before = relay_choices(&group, &stale, &hidden);
    group.via = (0..n).map(|w| (w, group.listed(w))).collect();
    let after = relay_choices(&group, &group.via, &hidden);
    let moved_wrongly = first
        .iter()
        .filter(|(d, c)| c.relay != busiest.0 && after[d].relay != c.relay)
        .count();
    let stranded = after.values().filter(|c| c.one_hop < c.requesters).count();
    let stranded_before = before.values().filter(|c| c.one_hop < c.requesters).count();
    let after_disagreements: u64 = after.values().map(|c| c.disagreements).sum();
    group.failed = None;
    group.via = stale;

    // From fenced members to the members others cannot reach.
    let targets: Vec<WorkerId> = group.dialled.keys().copied().collect();
    let (mut fenced_pairs, mut missed, mut listed, mut listed_missed) = (0u64, 0u64, 0u64, 0u64);
    let (mut opened, mut dials, mut most_opened, mut most_dials) = (0u64, 0u64, 0usize, 0usize);
    let mut before_rule = 0u64;
    for &s in &group.fenced {
        for &d in &targets {
            if s == d || group.links(s, d) || !group.any_path(s, d) {
                continue;
            }
            fenced_pairs += 1;
            let a = attempt(&group, &group.via, s, d);
            missed += u64::from(!a.reached);
            if group.listed_path(s, d) {
                listed += 1;
                listed_missed += u64::from(!a.first);
            }
            opened += a.opened as u64;
            dials += a.dials as u64;
            most_opened = most_opened.max(a.opened);
            most_dials = most_dials.max(a.dials);
            // The order before: the members `d` lists, then the rest, three
            // tries in all; the first one `s` links to passes the stream on.
            let ranked = before_order(&group, s, d);
            before_rule += u64::from(!ranked.iter().take(RELAY_TRIES).any(|&w| group.links(s, w)));
        }
    }
    let pairs_f = fenced_pairs.max(1) as f64;

    r.add(
        S,
        format!(
            "{} of {n} workers reachable only through relays: pairs that need one",
            hidden.len()
        ),
        pairs as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "pairs whose first relay links to the target (one hop)",
        one_hop as f64 / pairs.max(1) as f64,
        "",
        Limit::AtLeast(1.0),
    );
    r.add(
        S,
        "workers that rank another first relay than the rest",
        disagreements as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "hidden workers per relaying worker: busiest",
        busiest.1 as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "hidden workers per relaying worker: mean",
        hidden.len() as f64 / relaying,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "the busiest relay fails: targets of other relays that moved",
        moved_wrongly as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "the busiest relay fails: targets left without a one-hop relay",
        stranded as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "the busiest relay fails, before its targets list another: targets left without a one-hop relay",
        stranded_before as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "the busiest relay fails: workers that disagree on the next relay",
        after_disagreements as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        format!(
            "{} fenced workers: pairs to workers reachable only through relays",
            group.fenced.len()
        ),
        fenced_pairs as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "fenced pairs with a path of two relays that an attempt misses",
        missed as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        format!("fenced pairs with a listed path ({listed}) whose first stream misses it"),
        listed_missed as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "fenced pairs that three tries of the listed members and the rest miss (the order before)",
        before_rule as f64,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "streams opened per attempt: mean",
        opened as f64 / pairs_f,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "streams opened per attempt: most",
        most_opened as f64,
        "",
        Limit::AtMost(RELAY_TRIES as f64),
    );
    r.add(
        S,
        "members dialled per attempt: mean",
        dials as f64 / pairs_f,
        "",
        Limit::Report,
    );
    r.add(
        S,
        "members dialled per attempt: most",
        most_dials as f64,
        "",
        Limit::AtMost(DIALS as f64),
    );
}

/// The order before [`relays::order`]: the members `d` lists, then the
/// rest of the view, each by a score keyed by `d`.
fn before_order(g: &Group, s: WorkerId, d: WorkerId) -> Vec<WorkerId> {
    let domain = [SERVICE, b"/relay"].concat();
    let via = &g.via[&d];
    let (listed, rest): (Vec<WorkerId>, Vec<WorkerId>) = (g.view.members().iter().copied())
        .filter(|&w| w != s && w != d)
        .partition(|w| via.contains(w));
    let rank = |ids: Vec<WorkerId>, k: usize| {
        place(&salt(), &View::new(0, ids), &domain, &d.to_be_bytes(), k)
    };
    let mut ranked = rank(listed, VIA_COUNT);
    ranked.extend(rank(rest, RELAY_TRIES));
    ranked
}

/// How the members that need a relay to one hidden member choose it.
struct Choice {
    /// The relay most of them chose.
    relay: WorkerId,
    /// Members that need a relay to the target.
    requesters: u64,
    /// Of those, members whose first relay that answers holds a direct
    /// link to it.
    one_hop: u64,
    /// Of those, members whose first relay is not `relay`.
    disagreements: u64,
}

/// Every hidden member's relay, as each member that may link to anyone and
/// needs one orders them by the lists `via`: the first that answers.
fn relay_choices(
    g: &Group,
    via: &BTreeMap<WorkerId, Vec<WorkerId>>,
    hidden: &BTreeSet<WorkerId>,
) -> BTreeMap<WorkerId, Choice> {
    let mut out = BTreeMap::new();
    for &d in hidden {
        // Every such member knows the same: the order is computed once,
        // and a requester skips itself.
        let ranked = order(g, via, ANY, d, &[], 2);
        let answers = |q: WorkerId| {
            (ranked.iter())
                .map(|c| c.worker)
                .find(|&w| w != q && g.links(q, w))
                .expect("a relay")
        };
        let mut chosen: BTreeMap<WorkerId, u64> = BTreeMap::new();
        let (mut requesters, mut one_hop) = (0, 0);
        for &q in g.view.members() {
            // d itself and the members it holds a link to need no relay;
            // the failed one and fenced ones are counted apart.
            if q == d || g.links(q, d) || g.fenced.contains(&q) || Some(q) == g.failed {
                continue;
            }
            requesters += 1;
            let relay = answers(q);
            if g.links(relay, d) {
                one_hop += 1;
            }
            *chosen.entry(relay).or_default() += 1;
        }
        let (&relay, &most) = chosen
            .iter()
            .max_by_key(|&(w, c)| (c, std::cmp::Reverse(*w)))
            .expect("requesters");
        out.insert(
            d,
            Choice {
                relay,
                requesters,
                one_hop,
                disagreements: requesters - most,
            },
        );
    }
    out
}
