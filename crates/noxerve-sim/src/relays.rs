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
//! The other members each dial eight members too, so every member holds
//! the links it dialled and those dialled to it, and lists only those.
//!
//! The model measures what that rule promises: from members that may link
//! to anyone, one hop, the same relay for everyone, load spread over the
//! members, and, when a relay fails, the same next relay for everyone,
//! also before the targets that listed it list another. From fenced
//! members it runs attempts as the runtime library does
//! ([`fenced`]): over the links each member holds, with the marks of the
//! dials that failed, and with dials that cannot open hanging until the
//! attempt gives up. It also reports how many targets of *other* relays
//! move when a relay fails: a target that listed the failed member among
//! its three lists another in its place, and that one can outrank its
//! first relay.

use crate::report::{Limit, Report};
use crate::{Args, salt};
use noxerve_membership::Rng;
use noxerve_placement::relays::{self, Candidate, DIALS, Links, RELAY_TRIES, VIA_ALONE, VIA_COUNT};
use noxerve_placement::{View, WorkerId, place};
use std::collections::{BTreeMap, BTreeSet};

mod fenced;

const DIALLED: usize = 8;

/// What members that accept no links, and fenced ones, dial in the variant
/// where they dial more than they may list.
const WIDE: usize = VIA_ALONE + 2;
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
    /// The links each member holds: those it dialled, and those dialled to
    /// it.
    held: BTreeMap<WorkerId, BTreeSet<WorkerId>>,
    /// The links each member dialled itself.
    own: BTreeMap<WorkerId, BTreeSet<WorkerId>>,
    /// What each member lists.
    via: BTreeMap<WorkerId, Vec<WorkerId>>,
    /// Members that failed: they link to nobody, and nobody to them.
    failed: BTreeSet<WorkerId>,
}

impl Group {
    /// Whether `a` holds a link to `b`.
    fn holds(&self, a: WorkerId, b: WorkerId) -> bool {
        !self.failed.contains(&a)
            && !self.failed.contains(&b)
            && self.held.get(&a).is_some_and(|h| h.contains(&b))
    }

    /// Whether `a` can have a link to `b`: one it holds, or one it opens.
    /// A member that accepts no links holds only those it dialled, and a
    /// fenced one can open no other; the rest can open a link to anyone
    /// that accepts it.
    fn links(&self, a: WorkerId, b: WorkerId) -> bool {
        if a == b || self.failed.contains(&a) || self.failed.contains(&b) {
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

    /// The members `w` holds a direct link with.
    fn near(&self, w: WorkerId) -> Vec<WorkerId> {
        (self.held.get(&w).into_iter().flatten().copied())
            .filter(|&o| self.holds(w, o))
            .collect()
    }

    /// The top [`VIA_COUNT`] of a member's direct links, by a score keyed
    /// by its own id; all of them, up to [`VIA_ALONE`], if it accepted
    /// none of them.
    fn listed(&self, w: WorkerId) -> Vec<WorkerId> {
        let direct = self.near(w);
        let domain = [SERVICE, b"/via"].concat();
        let own = self.own.get(&w);
        let accepted = direct.iter().any(|o| own.is_none_or(|d| !d.contains(o)));
        let n = relays::via_count(direct.len(), accepted);
        place(&salt(), &View::new(0, direct), &domain, &w.to_be_bytes(), n)
    }

    /// Whether a listed path leads from fenced `s` to `d` by the lists
    /// `via`: `s` holds a link to the first relay, `d` lists the last, and
    /// the link before it is held and listed at either end.
    fn listed_path_with(
        &self,
        via: &BTreeMap<WorkerId, Vec<WorkerId>>,
        s: WorkerId,
        d: WorkerId,
    ) -> bool {
        let lists = |a: WorkerId, b: WorkerId| via[&a].contains(&b) || via[&b].contains(&a);
        let first = self.near(s);
        via[&d].iter().any(|&v| {
            self.holds(s, v)
                || first
                    .iter()
                    .any(|&x| x != d && self.holds(x, v) && lists(x, v))
        })
    }

    /// Whether a path of at most two relays over links its members hold
    /// leads from `s` to `d`.
    fn held_path(&self, s: WorkerId, d: WorkerId) -> bool {
        self.near(s).into_iter().any(|x| {
            self.holds(x, d) || self.near(x).into_iter().any(|v| v != s && self.holds(v, d))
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
    fn no_path(&self, _: WorkerId, _: WorkerId) -> bool {
        false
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

/// A group of `n` members, where the members that accept no links and the
/// fenced ones each dial `dials` members; and the members that accept
/// no links.
fn build(n: u64, rng: &mut Rng, dials: usize) -> (Group, BTreeSet<WorkerId>) {
    let hidden: BTreeSet<WorkerId> = (0..n).filter(|_| rng.chance(0.1)).collect();
    let fenced: BTreeSet<WorkerId> = (0..n)
        .filter(|w| !hidden.contains(w) && rng.chance(0.05))
        .collect();
    let open: Vec<WorkerId> = (0..n)
        .filter(|w| !hidden.contains(w) && !fenced.contains(w))
        .collect();
    let dialled: BTreeMap<WorkerId, Vec<WorkerId>> = (hidden.iter().chain(&fenced))
        .map(|&d| {
            let mut mine = BTreeSet::new();
            while mine.len() < dials.min(open.len()) {
                mine.insert(open[rng.index(open.len())]);
            }
            (d, mine.into_iter().collect())
        })
        .collect();
    let mut group = Group {
        view: View::new(0, 0..n),
        dialled,
        fenced,
        via: BTreeMap::new(),
        held: BTreeMap::new(),
        own: BTreeMap::new(),
        failed: BTreeSet::new(),
    };
    // Every member holds the links it dialled and those dialled to it.
    let mut dials = group.dialled.clone();
    for &w in &open {
        let mut mine = BTreeSet::new();
        while mine.len() < DIALLED.min(open.len() - 1) {
            let o = open[rng.index(open.len())];
            if o != w {
                mine.insert(o);
            }
        }
        dials.insert(w, mine.into_iter().collect());
    }
    for (&a, to) in &dials {
        group.own.insert(a, to.iter().copied().collect());
        for &b in to {
            group.held.entry(a).or_default().insert(b);
            group.held.entry(b).or_default().insert(a);
        }
    }
    group.via = (0..n).map(|w| (w, group.listed(w))).collect();
    (group, hidden)
}

pub fn run(args: &Args, r: &mut Report) {
    const S: &str = "relays";
    let n = args.members();
    let mut rng = Rng::new(args.seed ^ 0x7e1a);
    let (mut group, hidden) = build(n, &mut rng, DIALLED);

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
    group.failed = BTreeSet::from([busiest.0]);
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
    group.failed.clear();
    group.via = stale;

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
    fenced::measure(&mut group, &mut rng, r, "");
    // Members that dialled more than they list: a list cut at its most
    // leaves members out that may be the only ones left with a link.
    let (mut wide, _) = build(n, &mut rng, WIDE);
    fenced::measure(&mut wide, &mut rng, r, &format!("dialling {WIDE}: "));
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
            if q == d || g.links(q, d) || g.fenced.contains(&q) || g.failed.contains(&q) {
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
