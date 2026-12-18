//! The ranking in one pass, the first few of it and the two draws give what
//! the whole ranking gives: each is tested against the plain definition,
//! which scores, sorts and lists every member.

use std::collections::BTreeMap;
use std::time::Duration;

use noxerve_placement::balance::{Loads, call_pair};
use noxerve_placement::draw::DrawKey;
use noxerve_placement::hierarchy::{Cost, Hierarchy};
use noxerve_placement::select::{Candidate, Candidates, Count, Order, Ranking, Scope};
use noxerve_placement::{GroupSalt, View, WorkerId, place};
use proptest::prelude::*;

const SALT: [u8; 32] = [7; 32];

/// The whole ranking by its definition (docs/protocol.md, section 6.1).
fn ranking(view: &View, domain: &[u8], key: &[u8]) -> Vec<WorkerId> {
    let score = |w: WorkerId| {
        let mut h = blake3::Hasher::new_keyed(&SALT);
        h.update(&(domain.len() as u64).to_be_bytes());
        h.update(domain);
        h.update(&(key.len() as u64).to_be_bytes());
        h.update(key);
        h.update(&w.to_be_bytes());
        *h.finalize().as_bytes()
    };
    let mut scored: Vec<([u8; 32], WorkerId)> =
        view.members().iter().map(|&w| (score(w), w)).collect();
    scored.sort_unstable_by(|a, b| b.cmp(a));
    scored.into_iter().map(|(_, w)| w).collect()
}

fn view() -> impl Strategy<Value = View> {
    prop_oneof![
        prop::collection::vec(0u64..40, 0..40),
        prop::collection::vec(any::<u64>(), 0..200),
    ]
    .prop_map(|members| View::new(1, members))
}

fn bytes(most: usize) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..most)
}

/// Calls in flight, a latency or none, and a class, by worker.
fn known() -> impl Strategy<Value = BTreeMap<u64, (u8, Option<u8>, u8)>> {
    let one = (
        0u8..6,
        prop::option::of(1u8..9),
        prop_oneof![5 => Just(0u8), 1 => 0u8..3],
    );
    prop::collection::btree_map(0u64..40, one, 0..40)
}

fn loads(known: &BTreeMap<u64, (u8, Option<u8>, u8)>) -> Loads {
    let mut loads = Loads::default();
    for (&w, &(calls, latency, _)) in known {
        if let Some(ms) = latency {
            loads.begin(w);
            loads.end(w, Duration::ZERO, Duration::from_millis(ms.into()), true);
        }
        for _ in 0..calls {
            loads.begin(w);
        }
    }
    loads
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// `place(k)` is the first `k` of the whole ranking, for every `k`.
    #[test]
    fn place_is_the_beginning_of_the_whole_ranking(
        view in view(), domain in bytes(80), key in bytes(1_200), k in 0usize..250,
    ) {
        let salt = GroupSalt::from_bytes(SALT);
        let whole = ranking(&view, &domain, &key);
        let first: Vec<WorkerId> = whole.iter().copied().take(k).collect();
        prop_assert_eq!(place(&salt, &view, &domain, &key, k), first);
    }

    /// Selecting `n` gives the first `n` of the ranking, in either order.
    #[test]
    fn selecting_n_is_the_beginning_of_the_ranking(
        members in prop::collection::btree_map(0u64..60, (0u32..4, 0u64..9), 0..60),
        key in bytes(8), n in 0u32..70, local in any::<bool>(),
    ) {
        let salt = GroupSalt::from_bytes(SALT);
        let nodes = (0..9u64).map(|n| (n, vec![format!("{}", n / 3)]));
        let hierarchy = Hierarchy::from_paths(1, nodes);
        let candidates = Candidates::new(1, members.into_iter().map(|(id, (weight, node))| {
            Candidate { id, node, weight }
        }));
        let order = if local { Order::Local(4) } else { Order::Global };
        let ranking = Ranking::new(&salt, b"same", &key);
        let mut whole = ranking.rank(&candidates, order, &hierarchy);
        whole.truncate(n as usize);
        let chosen = ranking.select(&candidates, &hierarchy, Scope::Root, order, Count::N(n));
        prop_assert_eq!(chosen.chosen, whole);
        prop_assert_eq!(chosen.radius, Cost::Infinite);
    }

    /// What the beginning of the ranking decides is what the whole ranking
    /// gives: the first worker within the load bound, then the rest in
    /// rank order, the lowest class first. The whole ranking decides
    /// always.
    #[test]
    fn the_first_few_are_those_of_the_whole_ranking(
        members in prop::collection::vec(0u64..40, 0..40), known in known(),
        key in bytes(4), without in prop::option::of(0u64..40),
        reach in 0usize..40, few in 1usize..5,
    ) {
        let view = View::new(1, members);
        let loads = loads(&known);
        let class = |w: WorkerId| known.get(&w).map_or(0, |k| k.2);
        let mut ranked = ranking(&view, b"calls", &key);
        ranked.retain(|w| Some(*w) != without);
        let mut expected = loads.bounded_order(&ranked);
        expected.sort_by_key(|&w| class(w));
        expected.truncate(few);
        let top = &ranked[..reach.min(ranked.len())];
        if let Some(order) = loads.first_few(&view, without, top, few, class) {
            prop_assert_eq!(&order, &expected);
        }
        let whole = loads.first_few(&view, without, &ranked, few, class);
        prop_assert_eq!(whole, Some(expected));
    }

    /// With nobody overloaded and everybody in the lowest class, the first
    /// few of the ranking are enough.
    #[test]
    fn an_idle_group_needs_no_more_than_the_few(
        members in prop::collection::vec(0u64..40, 0..40), key in bytes(4), few in 1usize..5,
    ) {
        let view = View::new(1, members);
        let ranked = ranking(&view, b"calls", &key);
        let top = &ranked[..few.min(ranked.len())];
        let order = Loads::default().first_few(&view, None, top, few, |_| 0u8);
        prop_assert_eq!(order.as_deref(), Some(top));
    }

    /// Two draws from the view without some are two draws from the list of
    /// the others.
    #[test]
    fn two_draws_from_the_view_are_those_from_the_list(
        members in prop::collection::vec(0u64..40, 0..40), known in known(),
        except in prop::collection::vec(0u64..40, 0..12),
        local in prop::option::of(0u64..40), request in any::<[u8; 16]>(), attempt in 0u32..3,
    ) {
        let view = View::new(1, members);
        let loads = loads(&known);
        let pair = call_pair(&DrawKey::derive(b"same"), &request, attempt);
        let list: Vec<WorkerId> =
            view.members().iter().copied().filter(|w| !except.contains(w)).collect();
        let now = Duration::from_millis(3);
        prop_assert_eq!(
            loads.choose_in(&view, &except, local, now, pair),
            loads.choose(&list, local, now, pair)
        );
    }
}
