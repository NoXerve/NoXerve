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
//! to anyone, one hop, also when a relay fails and before the targets that
//! listed it list another; and, as each member draws its own order, the
//! members that need a relay to one busy target spread over the relays it
//! lists. From fenced members it runs attempts as the runtime library
//! does ([`fenced`]): over the links each member holds, with the marks of
//! the dials that failed and of the relays that answered they have no
//! path, and with dials that cannot open hanging until the attempt gives
//! up.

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

/// What the members list, as one member's records have them: the links
/// each names, by the member; the members that say they named all their
/// links themselves (`via-dialled`); and the members that name each
/// member.
#[derive(Clone, Default)]
struct Lists {
    via: BTreeMap<WorkerId, Vec<WorkerId>>,
    dialled: BTreeSet<WorkerId>,
    listing: BTreeMap<WorkerId, Vec<WorkerId>>,
}

impl Lists {
    fn new(lists: impl IntoIterator<Item = (WorkerId, Vec<WorkerId>, bool)>) -> Self {
        let mut l = Lists::default();
        for (w, via, dialled) in lists {
            for &v in &via {
                l.listing.entry(v).or_default().push(w);
            }
            if dialled {
                l.dialled.insert(w);
            }
            l.via.insert(w, via);
        }
        l
    }
}

impl std::ops::Deref for Lists {
    type Target = BTreeMap<WorkerId, Vec<WorkerId>>;
    fn deref(&self) -> &Self::Target {
        &self.via
    }
}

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
    via: Lists,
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
    /// none of them; and whether it accepted none (`via-dialled`).
    fn listed(&self, w: WorkerId) -> (WorkerId, Vec<WorkerId>, bool) {
        let direct = self.near(w);
        let domain = [SERVICE, b"/via"].concat();
        let own = self.own.get(&w);
        let accepted = direct.iter().any(|o| own.is_none_or(|d| !d.contains(o)));
        let n = relays::via_count(direct.len(), accepted);
        let dialled = !accepted;
        let via = place(&salt(), &View::new(0, direct), &domain, &w.to_be_bytes(), n);
        (w, via, dialled)
    }

    /// What every member lists now.
    fn lists(&self) -> Lists {
        Lists::new(self.view.members().iter().map(|&w| self.listed(w)))
    }

    /// Whether a listed path leads from fenced `s` to `d` by the lists
    /// `via`: `s` holds a link to the first relay, `d` lists the last, and
    /// the link before it is held and listed at either end.
    fn listed_path_with(&self, via: &Lists, s: WorkerId, d: WorkerId) -> bool {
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
    via: &'a Lists,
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
    fn held(&self) -> Vec<WorkerId> {
        (self.group.view.members().iter().copied())
            .filter(|&w| self.group.links(self.me, w))
            .collect()
    }
    fn dialled(&self, worker: WorkerId) -> bool {
        self.via.dialled.contains(&worker)
    }
    fn listing(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.via.listing.get(&worker).cloned().unwrap_or_default()
    }
}

fn order(
    g: &Group,
    via: &Lists,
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
        via: Lists::default(),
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
    group.via = group.lists();
    (group, hidden)
}

pub fn run(args: &Args, r: &mut Report) {
    const S: &str = "relays";
    let n = args.members();
    let mut rng = Rng::new(args.seed ^ 0x7e1a);
    let (mut group, hidden) = build(n, &mut rng, DIALLED);

    // Whether the first relay of every hidden member links to it, for
    // every member that may link to anyone and needs one, and once a relay
    // has failed.
    let first = relay_choices(&group, &group.via, &hidden);
    let pairs: u64 = first.values().map(|c| c.requesters).sum();
    let one_hop: u64 = first.values().map(|c| c.one_hop).sum();

    // How the members that need a relay to one busy member spread over the
    // relays it lists.
    let spread = balance(&group, &hidden);

    // The member the most hidden members list fails. Before the targets
    // that listed it list another, the members that need a relay go by the
    // lists before.
    let mut listing: BTreeMap<WorkerId, u64> = BTreeMap::new();
    for d in &hidden {
        for &v in &group.via[d] {
            *listing.entry(v).or_default() += 1;
        }
    }
    let busiest = (listing.iter())
        .max_by_key(|&(w, l)| (l, std::cmp::Reverse(*w)))
        .map_or(0, |(&w, _)| w);
    let stale = group.via.clone();
    group.failed = BTreeSet::from([busiest]);
    let before = relay_choices(&group, &stale, &hidden);
    group.via = group.lists();
    let after = relay_choices(&group, &group.via, &hidden);
    let stranded = after.values().filter(|c| c.one_hop < c.requesters).count();
    let stranded_before = before.values().filter(|c| c.one_hop < c.requesters).count();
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
        format!(
            "one busy target: first relays its busiest listed relay carries, over the mean of its listed relays (most of {HOT} targets)"
        ),
        spread,
        "",
        if n <= 3_000 {
            Limit::AtMost(2.0)
        } else {
            Limit::Report
        },
    );
    r.add(
        S,
        "the worker the most list fails: targets left without a one-hop relay",
        stranded as f64,
        "",
        Limit::AtMost(0.0),
    );
    r.add(
        S,
        "the worker the most list fails, before its targets list another: targets left without a one-hop relay",
        stranded_before as f64,
        "",
        Limit::AtMost(0.0),
    );
    fenced::measure(&mut group, &mut rng, r, "", false);
    // Members that dialled more than they list: a list cut at its most
    // leaves members out that may be the only ones left with a link.
    let (mut wide, _) = build(n, &mut rng, WIDE);
    fenced::measure(&mut wide, &mut rng, r, &format!("dialling {WIDE}: "), true);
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
    /// Members that need a relay to the target.
    requesters: u64,
    /// Of those, members whose first relay that answers holds a direct
    /// link to it.
    one_hop: u64,
}

/// Every hidden member's relay, as each member that may link to anyone and
/// needs one orders them by the lists `via`: the first that answers. Its
/// classes are the same for all of them, and only the order within a
/// class differs from one to another, so one order, a requester skipping
/// itself, tells for each whether its first relay is one hop away.
fn relay_choices(
    g: &Group,
    via: &Lists,
    hidden: &BTreeSet<WorkerId>,
) -> BTreeMap<WorkerId, Choice> {
    let mut out = BTreeMap::new();
    for &d in hidden {
        let ranked = order(g, via, ANY, d, &[], 2);
        let answers = |q: WorkerId| {
            (ranked.iter())
                .map(|c| c.worker)
                .find(|&w| w != q && g.links(q, w))
                .expect("a relay")
        };
        let (mut requesters, mut one_hop) = (0, 0);
        for &q in g.view.members() {
            // d itself and the members it holds a link to need no relay;
            // the failed one and fenced ones are counted apart.
            if q == d || g.links(q, d) || g.fenced.contains(&q) || g.failed.contains(&q) {
                continue;
            }
            requesters += 1;
            if g.links(answers(q), d) {
                one_hop += 1;
            }
        }
        out.insert(
            d,
            Choice {
                requesters,
                one_hop,
            },
        );
    }
    out
}

/// The hidden members taken as busy targets in [`balance`].
const HOT: usize = 8;

/// For each of the first [`HOT`] hidden members as a busy target: every
/// member that may link to anyone and needs a relay to it orders the
/// relays by its own salt and takes the first that answers. The most first
/// relays one relay carries, over the mean of the relays the target lists
/// that link to it; the most of that over the targets.
fn balance(g: &Group, hidden: &BTreeSet<WorkerId>) -> f64 {
    let mut worst = 0f64;
    for &d in hidden.iter().take(HOT) {
        let listed = g.via[&d].iter().filter(|&&v| g.links(v, d)).count();
        if listed == 0 {
            continue;
        }
        let mut load: BTreeMap<WorkerId, u64> = BTreeMap::new();
        let mut requesters = 0u64;
        for &q in g.view.members() {
            if q == d || g.links(q, d) || g.fenced.contains(&q) || g.failed.contains(&q) {
                continue;
            }
            let ranked = order(g, &g.via, q, d, &[], 2);
            if let Some(relay) = ranked.iter().map(|c| c.worker).find(|&w| g.links(q, w)) {
                requesters += 1;
                *load.entry(relay).or_default() += 1;
            }
        }
        let mean = requesters as f64 / listed as f64;
        let most = load.values().max().copied().unwrap_or(0) as f64;
        worst = worst.max(most / mean.max(1.0));
    }
    worst
}
