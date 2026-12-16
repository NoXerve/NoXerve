//! Relays for members that others cannot reach directly.
//!
//! A tenth of the members accept no links: each holds direct links only to
//! the eight members it dialled itself. As the runtime library does
//! (`mesh/relay.rs`), each such member lists up to three of its direct links
//! in its metadata, the top three by a rendezvous score keyed by its own id
//! (domain `<service>/via`), and every member that must reach it ranks the
//! candidate relays alike: the listed ones first, then the rest of the
//! view, each part by a rendezvous score keyed by the target (domain
//! `<service>/relay`). The model measures what that rule promises: one hop,
//! the same relay for everyone, load spread over the members, and, when a
//! relay fails, the same next relay for everyone. It also reports how many
//! targets of *other* relays move then: a target that listed the failed
//! member among its three lists another in its place, and that one can
//! outrank its first relay.

use crate::report::{Limit, Report};
use crate::{Args, salt};
use noxerve_membership::Rng;
use noxerve_placement::{View, WorkerId, place};
use std::collections::{BTreeMap, BTreeSet};

const VIA_COUNT: usize = 3;
const DIALLED: usize = 8;
const SERVICE: &[u8] = b"org.example.sim";

pub fn run(args: &Args, r: &mut Report) {
    const S: &str = "relays";
    let n = args.members();
    let mut rng = Rng::new(args.seed ^ 0x7e1a);
    let hidden: BTreeSet<WorkerId> = (0..n).filter(|_| rng.chance(0.1)).collect();
    let open: Vec<WorkerId> = (0..n).filter(|w| !hidden.contains(w)).collect();
    // Each hidden member's direct links: members it dialled.
    let links: BTreeMap<WorkerId, Vec<WorkerId>> = hidden
        .iter()
        .map(|&d| {
            let mut dialled = BTreeSet::new();
            while dialled.len() < DIALLED.min(open.len()) {
                dialled.insert(open[rng.index(open.len())]);
            }
            (d, dialled.into_iter().collect())
        })
        .collect();
    let all: Vec<WorkerId> = (0..n).collect();

    // The first relay of every hidden member, as seen by every member that
    // needs one, and as seen once a relay has failed.
    let first = relay_choices(&all, &links, None);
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

    let after = relay_choices(&all, &links, Some(busiest.0));
    let moved_wrongly = first
        .iter()
        .filter(|(d, c)| c.relay != busiest.0 && after[d].relay != c.relay)
        .count();
    let stranded = after.values().filter(|c| c.one_hop < c.requesters).count();
    let after_disagreements: u64 = after.values().map(|c| c.disagreements).sum();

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
        "the busiest relay fails: workers that disagree on the next relay",
        after_disagreements as f64,
        "",
        Limit::AtMost(0.0),
    );
}

/// How the members that need a relay to one hidden member choose it.
struct Choice {
    /// The relay most of them chose.
    relay: WorkerId,
    /// Members that need a relay to the target.
    requesters: u64,
    /// Of those, members whose first relay holds a direct link to it.
    one_hop: u64,
    /// Of those, members whose first relay is not `relay`.
    disagreements: u64,
}

/// Every hidden member's relay, with `failed` gone from the view (and from
/// the direct links), as each member that needs a relay ranks them.
fn relay_choices(
    all: &[WorkerId],
    links: &BTreeMap<WorkerId, Vec<WorkerId>>,
    failed: Option<WorkerId>,
) -> BTreeMap<WorkerId, Choice> {
    let alive = |w: &WorkerId| Some(*w) != failed;
    let view: Vec<WorkerId> = all.iter().copied().filter(alive).collect();
    let mut out = BTreeMap::new();
    for (&d, direct) in links {
        let direct: Vec<WorkerId> = direct.iter().copied().filter(alive).collect();
        // What d lists: the top of its direct links by a score keyed by d.
        let via_domain = [SERVICE, b"/via"].concat();
        let via = place(
            &salt(),
            &View::new(0, direct.iter().copied()),
            &via_domain,
            &d.to_be_bytes(),
            VIA_COUNT.min(direct.len()),
        );
        // How a requester ranks the candidates for d: the listed ones,
        // then the rest, each part by a score keyed by d. The ranking is
        // computed once per part; a requester removes itself from it.
        let relay_domain = [SERVICE, b"/relay"].concat();
        let rank = |ids: Vec<WorkerId>| {
            let k = ids.len();
            place(
                &salt(),
                &View::new(0, ids),
                &relay_domain,
                &d.to_be_bytes(),
                k,
            )
        };
        let (listed, rest): (Vec<WorkerId>, Vec<WorkerId>) = view
            .iter()
            .copied()
            .filter(|&w| w != d)
            .partition(|w| via.contains(w));
        let mut ranked = rank(listed);
        // Only the head of the rest can matter: a requester skips at most
        // itself.
        let rest = rank(rest);
        ranked.extend(rest.into_iter().take(2));
        let mut chosen: BTreeMap<WorkerId, u64> = BTreeMap::new();
        let (mut requesters, mut one_hop) = (0, 0);
        for &q in &view {
            // d itself, and members it holds a link to, need no relay.
            if q == d || direct.contains(&q) {
                continue;
            }
            requesters += 1;
            let relay = ranked.iter().copied().find(|&w| w != q).expect("a relay");
            if direct.contains(&relay) {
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
