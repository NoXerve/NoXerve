//! Attempts from fenced members, as the runtime library makes them.
//!
//! A fenced member holds direct links only to the members it dialled, and
//! can open no other. Each attempt goes by the links its member holds, not
//! those it could open. A dial that cannot open hangs until the attempt
//! gives up, which marks the member dialled unlinked for the attempts
//! after it: no deadline of a dial or of an attempt counts here, only that
//! one ended the attempt. A relay passes the stream on as the runtime
//! library does: to the end over a link it holds, then through its
//! candidates, those it holds links to first, then by a dial to the end
//! unless it is unlinked.
//!
//! The lists are current, or stale: a fiftieth of the members failed and
//! no member lists another yet. Three attempts reach every pair, with
//! current lists and with stale ones. Where members dial eight, as many as
//! they may list, no first stream misses a listed path either, and no
//! attempt dials while a link it holds that leads to the end is untried.

use super::*;

/// Attempts one pair gets.
const ATTEMPTS: usize = 3;

/// The failed dials each member marked, as the `links` state machine marks
/// them: by the member that dialled, and the member dialled.
type Marks = BTreeSet<(WorkerId, WorkerId)>;

/// The relays that answered a member that they have no path to a member:
/// by the member, the relay, the end and the relays the path could pass
/// through, as the `links` state machine marks them.
type NoPath = BTreeSet<(WorkerId, WorkerId, WorkerId, u8)>;

/// What member `me` knows as it orders relays: the links it holds, and its
/// marks.
struct Known<'a> {
    group: &'a Group,
    via: &'a Lists,
    marks: &'a Marks,
    no_path: &'a NoPath,
    me: WorkerId,
    hops: u8,
}

impl Links for Known<'_> {
    fn via(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.via.get(&worker).cloned().unwrap_or_default()
    }
    fn linked(&self, worker: WorkerId) -> bool {
        self.group.holds(self.me, worker)
    }
    fn unlinked(&self, worker: WorkerId) -> bool {
        self.marks.contains(&(self.me, worker))
    }
    fn no_path(&self, relay: WorkerId, to: WorkerId) -> bool {
        self.no_path.contains(&(self.me, relay, to, self.hops))
    }
    fn held(&self) -> Vec<WorkerId> {
        self.group.near(self.me)
    }
    fn dialled(&self, worker: WorkerId) -> bool {
        self.via.dialled.contains(&worker)
    }
    fn listing(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.via.listing.get(&worker).cloned().unwrap_or_default()
    }
}

struct Ctx<'a> {
    group: &'a Group,
    via: &'a Lists,
    marks: Marks,
    no_path: NoPath,
    /// Dials made while a candidate that needs none was still untried.
    early: u64,
}

impl Ctx<'_> {
    /// Counts the dial of candidate `i` of `order`, which `me` made for a
    /// path to `to` of `hops` relays, if a later one needs no dial and can
    /// still lead to the end: it has not answered `me` that it has no
    /// path, and, as the last relay, it links to `to`.
    fn dials_early(&mut self, order: &[Candidate], i: usize, me: WorkerId, to: WorkerId, hops: u8) {
        let leads = |c: &Candidate| {
            !self.no_path.contains(&(me, c.worker, to, hops))
                && (hops > 1 || self.group.links(c.worker, to))
        };
        self.early += u64::from(order[i + 1..].iter().any(|c| !c.dial && leads(c)));
    }

    fn order(&self, me: WorkerId, to: WorkerId, exclude: &[WorkerId], hops: u8) -> Vec<Candidate> {
        let domain = [SERVICE, b"/relay"].concat();
        let known = Known {
            group: self.group,
            via: self.via,
            marks: &self.marks,
            no_path: &self.no_path,
            me,
            hops,
        };
        let view = &self.group.view;
        relays::order(&salt(), &domain, view, me, to, exclude, hops, &known)
    }

    /// A dial from `a` to `b`: whether it opened. One that cannot open
    /// hangs, the attempt gives up, and `b` is marked.
    fn dial(&mut self, a: WorkerId, b: WorkerId) -> bool {
        let opens = self.group.links(a, b);
        if !opens {
            self.marks.insert((a, b));
        }
        opens
    }

    /// One attempt from `s` to `d`.
    fn attempt(&mut self, s: WorkerId, d: WorkerId) -> Attempt {
        let mut a = Attempt::default();
        let order = self.order(s, d, &[], 2);
        for (i, &c) in order.iter().enumerate() {
            if a.opened == RELAY_TRIES {
                break;
            }
            if c.dial {
                if a.dials == DIALS {
                    continue;
                }
                self.dials_early(&order, i, s, d, 2);
                a.dials += 1;
                if !self.dial(s, c.worker) {
                    break;
                }
            }
            a.opened += 1;
            if self.passes(c.worker, s, d) {
                a.reached = true;
                a.first = a.opened == 1;
                break;
            }
            self.no_path.insert((s, c.worker, d, 2));
        }
        a
    }

    /// Whether relay `x` passes a stream from `s` on to `d`, with one
    /// relay left after it.
    fn passes(&mut self, x: WorkerId, s: WorkerId, d: WorkerId) -> bool {
        if self.group.holds(x, d) {
            return true;
        }
        let (mut opened, mut dials) = (0, 0);
        let order = self.order(x, d, &[s], 1);
        for (i, &c) in order.iter().enumerate() {
            if opened == RELAY_TRIES || (c.dial && dials == DIALS) {
                continue;
            }
            if c.dial {
                self.dials_early(&order, i, x, d, 1);
                dials += 1;
                if !self.dial(x, c.worker) {
                    return false;
                }
            }
            opened += 1;
            // The last relay holds a link to `d` or opens one.
            if self.group.links(c.worker, d) {
                return true;
            }
            self.no_path.insert((x, c.worker, d, 1));
        }
        // The end last, unless it is unlinked.
        !self.marks.contains(&(x, d)) && self.dial(x, d)
    }
}

/// One attempt: the streams it opened, the members it dialled, and
/// whether it reached the end, with its first stream or a later one.
#[derive(Default)]
struct Attempt {
    opened: usize,
    dials: usize,
    reached: bool,
    first: bool,
}

/// What the attempts of one set of lists came to.
#[derive(Default)]
struct Tally {
    pairs: u64,
    listed: u64,
    listed_missed: u64,
    first_missed: u64,
    missed: u64,
    opened: u64,
    dials: u64,
    most_opened: usize,
    most_dials: usize,
    attempts: u64,
    /// Pairs joined by a path of two relays over links its members hold,
    /// and of those, the pairs no attempt reached.
    held: u64,
    held_missed: u64,
    held_first_missed: u64,
    /// The most attempts a pair took until one reached its end.
    most_attempts: usize,
    /// Dials made while a candidate that needs none was untried.
    early: u64,
    /// The attempts that reached their end, and the streams they opened.
    reaching: u64,
    reaching_opened: u64,
}

/// Every pair from a fenced member to a member that accepts no links that
/// a path of two relays joins, with the lists `via`.
fn tally(group: &Group, via: &Lists) -> Tally {
    let mut ctx = Ctx {
        group,
        via,
        marks: Marks::new(),
        no_path: NoPath::new(),
        early: 0,
    };
    let mut t = Tally::default();
    let targets: Vec<WorkerId> = (group.dialled.keys().copied())
        .filter(|d| !group.fenced.contains(d))
        .collect();
    for &s in &group.fenced {
        for &d in &targets {
            if s == d || group.links(s, d) || !group.any_path(s, d) {
                continue;
            }
            t.pairs += 1;
            let listed = group.listed_path_with(via, s, d);
            let held = group.held_path(s, d);
            let mut reached = false;
            for i in 0..ATTEMPTS {
                let a = ctx.attempt(s, d);
                t.attempts += 1;
                t.opened += a.opened as u64;
                t.dials += a.dials as u64;
                t.most_opened = t.most_opened.max(a.opened);
                t.most_dials = t.most_dials.max(a.dials);
                if i == 0 {
                    t.first_missed += u64::from(!a.reached);
                    t.held_first_missed += u64::from(held && !a.reached);
                    if listed {
                        t.listed += 1;
                        t.listed_missed += u64::from(!a.first);
                    }
                }
                if a.reached {
                    t.reaching += 1;
                    t.reaching_opened += a.opened as u64;
                    reached = true;
                    t.most_attempts = t.most_attempts.max(i + 1);
                    break;
                }
            }
            t.missed += u64::from(!reached);
            t.held += u64::from(held);
            t.held_missed += u64::from(held && !reached);
        }
    }
    t.early = ctx.early;
    t
}

/// Measures the attempts in `group`, its metrics named after `prefix`.
/// Three attempts reach every pair, with current lists and stale ones.
/// Where members dial more than they may list (`wide`), a relay takes the
/// word of a member that says it dialled every link it holds, and dials a
/// member it lists before a link that leads to it unlisted; and a stale
/// list may cost a first stream. Those are reported there, and held to
/// nothing elsewhere.
pub(super) fn measure(group: &mut Group, rng: &mut Rng, r: &mut Report, prefix: &str, wide: bool) {
    let narrow = || {
        if wide {
            Limit::Report
        } else {
            Limit::AtMost(0.0)
        }
    };
    const S: &str = "relays";
    let n = group.view.members().len();
    let current = tally(group, &group.via);

    // The order before: the members `d` lists, then the rest, three tries;
    // the first one `s` holds a link to passes the stream on.
    let mut before = 0u64;
    let targets: Vec<WorkerId> = (group.dialled.keys().copied())
        .filter(|d| !group.fenced.contains(d))
        .collect();
    for &s in &group.fenced {
        for &d in &targets {
            if s == d || group.links(s, d) || !group.any_path(s, d) {
                continue;
            }
            let ranked = before_order(group, s, d);
            before += u64::from(!ranked.iter().take(RELAY_TRIES).any(|&w| group.holds(s, w)));
        }
    }

    // A fiftieth of the members that hold links for others fail, and every
    // member still goes by the lists before.
    let stale_via = group.via.clone();
    let open: Vec<WorkerId> = (group.view.members().iter().copied())
        .filter(|w| !group.dialled.contains_key(w))
        .collect();
    group.failed = (open.iter().copied())
        .filter(|_| rng.chance(0.02))
        .collect();
    let failed = group.failed.len();
    let stale = tally(group, &stale_via);
    group.failed.clear();

    let add = |r: &mut Report, metric: String, value: f64, limit: Limit| {
        r.add(S, format!("{prefix}{metric}"), value, "", limit);
    };
    add(
        r,
        format!(
            "{} fenced workers: pairs to workers that accept no links, joined by a path of two relays",
            group.fenced.len()
        ),
        current.pairs as f64,
        Limit::Report,
    );
    add(
        r,
        format!(
            "fenced pairs with a listed path ({}) whose first stream misses it, dials that cannot open hanging",
            current.listed
        ),
        current.listed_missed as f64,
        Limit::AtMost(0.0),
    );
    add(
        r,
        "fenced pairs whose first attempt misses".into(),
        current.first_missed as f64,
        Limit::Report,
    );
    add(
        r,
        format!(
            "fenced pairs joined by a path of two relays over links they hold ({}) that {ATTEMPTS} attempts miss",
            current.held
        ),
        current.held_missed as f64,
        Limit::AtMost(0.0),
    );
    add(
        r,
        "the same pairs whose first attempt misses".into(),
        current.held_first_missed as f64,
        Limit::Report,
    );
    add(
        r,
        format!(
            "fenced pairs that {ATTEMPTS} attempts miss, with the marks of the dials that failed"
        ),
        current.missed as f64,
        Limit::Report,
    );
    add(
        r,
        "attempts a fenced pair took, most".into(),
        current.most_attempts as f64,
        Limit::Report,
    );
    add(
        r,
        "fenced pairs that three tries of the listed members and the rest miss (the order before)"
            .into(),
        before as f64,
        Limit::Report,
    );
    add(
        r,
        format!(
            "{failed} of {n} workers failed, lists not yet changed: fenced pairs with a listed path ({}) whose first stream misses it",
            stale.listed
        ),
        stale.listed_missed as f64,
        narrow(),
    );
    add(
        r,
        format!(
            "{failed} of {n} workers failed, lists not yet changed: fenced pairs that {ATTEMPTS} attempts miss"
        ),
        stale.missed as f64,
        Limit::AtMost(0.0),
    );
    let attempts = (current.attempts + stale.attempts).max(1) as f64;
    add(
        r,
        "dials made while a held link that can still lead to the end was untried (not one that answered it has no path, and, for the last relay, one that links to the end)".into(),
        (current.early + stale.early) as f64,
        narrow(),
    );
    let alone: Vec<usize> = (group.dialled.keys())
        .map(|w| group.via.get(w).map_or(0, Vec::len))
        .collect();
    let all: usize = group.via.values().map(Vec::len).sum();
    add(
        r,
        "members listed in via by a member that accepted no link: mean".into(),
        alone.iter().sum::<usize>() as f64 / alone.len().max(1) as f64,
        Limit::Report,
    );
    add(
        r,
        format!("members listed in via: most (at most {VIA_ALONE})"),
        group.via.values().map(Vec::len).max().unwrap_or(0) as f64,
        Limit::AtMost(VIA_ALONE as f64),
    );
    add(
        r,
        "members listed in via: mean over all members".into(),
        all as f64 / group.via.len().max(1) as f64,
        Limit::Report,
    );
    add(
        r,
        "streams opened per attempt that reached its end: mean".into(),
        (current.reaching_opened + stale.reaching_opened) as f64
            / (current.reaching + stale.reaching).max(1) as f64,
        Limit::Report,
    );
    add(
        r,
        "streams opened per attempt: mean".into(),
        (current.opened + stale.opened) as f64 / attempts,
        Limit::Report,
    );
    add(
        r,
        "streams opened per attempt: most".into(),
        current.most_opened.max(stale.most_opened) as f64,
        Limit::AtMost(RELAY_TRIES as f64),
    );
    add(
        r,
        "members dialled per attempt: mean".into(),
        (current.dials + stale.dials) as f64 / attempts,
        Limit::Report,
    );
    add(
        r,
        "members dialled per attempt: most".into(),
        current.most_dials.max(stale.most_dials) as f64,
        Limit::AtMost(DIALS as f64),
    );
}
