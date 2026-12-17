//! Checks the hierarchy and select against `spec/vectors/select.json` (see
//! `docs/protocol.md`, sections 6.11 and 6.12).
//!
//! The vectors come from a second implementation of those sections, written
//! from the specification (`reference`): it computes the ultrametric by its
//! definition, a minimax closure over every path, and ranks, cuts and
//! samples by the formulas of the text. The crate must give the same
//! distances, balls, covers, homes and selections.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-placement --test select_vectors -- --ignored generate_vectors
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use noxerve_placement::GroupSalt;
use noxerve_placement::hierarchy::{Cost, Hierarchy};
use noxerve_placement::select::{
    Candidate, Candidates, Count, Order, Radius, Ranking, Scope, exact_size,
};
use serde_json::{Value as Json, json};

/// The specification's functions, written from `docs/protocol.md`.
mod reference {
    use std::cmp::Reverse;
    use std::collections::{BTreeMap, BTreeSet};

    /// `(W, S, id)`: larger first.
    type OrderKey = (u128, [u8; 32], u64);

    /// `∞`. Every finite cost is a 32-bit integer, so it fits below.
    pub const INF: u64 = u64::MAX;

    pub fn salt(seed: &[u8]) -> [u8; 32] {
        blake3::derive_key("noxerve 2026 cluster salt", seed)
    }

    pub fn score(salt: &[u8; 32], domain: &[u8], key: &[u8], id: u64) -> [u8; 32] {
        let mut input = Vec::new();
        input.extend_from_slice(&(domain.len() as u64).to_be_bytes());
        input.extend_from_slice(domain);
        input.extend_from_slice(&(key.len() as u64).to_be_bytes());
        input.extend_from_slice(key);
        input.extend_from_slice(&id.to_be_bytes());
        *blake3::keyed_hash(salt, &input).as_bytes()
    }

    pub fn h(score: &[u8; 32]) -> u64 {
        u64::from_be_bytes(score[..8].try_into().unwrap()) | 1
    }

    pub fn neg_log2(h: u64) -> u64 {
        let e = 63 - u64::from(h.leading_zeros());
        let mut x: u128 = (u128::from(h) << 62) >> e;
        let mut f: u64 = 0;
        for i in (0..32).rev() {
            x = (x * x) >> 62;
            if x >= 1 << 63 {
                x >>= 1;
                f |= 1 << i;
            }
        }
        ((64 - e) << 32) - f
    }

    pub fn weighted(score: &[u8; 32], weight: u64) -> u128 {
        (u128::from(weight) << 64) / u128::from(neg_log2(h(score)))
    }

    /// A cost table: the listed nodes, and `u` between every two of them.
    pub struct Ultrametric {
        pub nodes: BTreeSet<u64>,
        pub u: BTreeMap<(u64, u64), u64>,
    }

    impl Ultrametric {
        /// From entries `(a, b, cost)`: symmetric, the least entry of a
        /// pair, `∞` where none, entries of a node with itself or with an
        /// unlisted node ignored; then the minimax path cost.
        pub fn from_costs(nodes: &[u64], entries: &[(u64, u64, u64)]) -> Self {
            let nodes: BTreeSet<u64> = nodes.iter().copied().collect();
            let mut u = BTreeMap::new();
            for &a in &nodes {
                for &b in &nodes {
                    u.insert((a, b), if a == b { 0 } else { INF });
                }
            }
            for &(a, b, c) in entries {
                if a != b && nodes.contains(&a) && nodes.contains(&b) {
                    for pair in [(a, b), (b, a)] {
                        let held = u.get_mut(&pair).unwrap();
                        *held = (*held).min(c);
                    }
                }
            }
            for &k in &nodes {
                for &a in &nodes {
                    for &b in &nodes {
                        let through = u[&(a, k)].max(u[&(k, b)]);
                        let held = u.get_mut(&(a, b)).unwrap();
                        *held = (*held).min(through);
                    }
                }
            }
            Self { nodes, u }
        }

        /// From location paths: `K + 1 − common prefix` between distinct
        /// nodes, for `K` the longest path.
        pub fn from_paths(paths: &BTreeMap<u64, Vec<&str>>) -> Self {
            let longest = paths.values().map(Vec::len).max().unwrap_or(0) as u64;
            let mut entries = Vec::new();
            for (&a, pa) in paths {
                for (&b, pb) in paths {
                    let common = pa.iter().zip(pb).take_while(|(x, y)| x == y).count() as u64;
                    entries.push((a, b, longest + 1 - common));
                }
            }
            let nodes: Vec<u64> = paths.keys().copied().collect();
            Self::from_costs(&nodes, &entries)
        }

        pub fn distance(&self, a: u64, b: u64) -> u64 {
            if a == b {
                0
            } else {
                self.u.get(&(a, b)).copied().unwrap_or(INF)
            }
        }

        /// `B(p, r)` among `universe`; at `∞`, everything.
        pub fn ball(&self, p: u64, r: u64, universe: &BTreeSet<u64>) -> BTreeSet<u64> {
            universe
                .iter()
                .copied()
                .filter(|&q| r == INF || self.distance(p, q) <= r)
                .collect()
        }

        /// The largest distance inside a ball; `∞` at radius `∞`.
        pub fn height(&self, ball: &BTreeSet<u64>, r: u64) -> u64 {
            if r == INF {
                return INF;
            }
            ball.iter()
                .flat_map(|&a| ball.iter().map(move |&b| (a, b)))
                .map(|(a, b)| self.distance(a, b))
                .max()
                .unwrap_or(0)
        }

        /// `cover(k)`: the k-th smallest distance from `p` to `nodes`.
        pub fn cover(&self, p: u64, k: usize, nodes: &[u64]) -> u64 {
            if k == 0 {
                return 0;
            }
            let mut d: Vec<u64> = nodes.iter().map(|&n| self.distance(p, n)).collect();
            d.sort_unstable();
            d.get(k - 1).copied().unwrap_or(INF)
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Candidate {
        pub id: u64,
        pub node: u64,
        pub weight: u32,
    }

    /// The candidates as a set: per id, the largest weight, then the least
    /// node.
    pub fn as_set(list: &[Candidate]) -> Vec<Candidate> {
        let mut by_id: BTreeMap<u64, Candidate> = BTreeMap::new();
        for &c in list {
            let held = by_id.entry(c.id).or_insert(c);
            if c.weight > held.weight || (c.weight == held.weight && c.node < held.node) {
                *held = c;
            }
        }
        by_id.into_values().collect()
    }

    pub struct Key<'a> {
        pub salt: [u8; 32],
        pub domain: &'a [u8],
        pub key: &'a [u8],
    }

    pub enum Scope {
        Root,
        Around(u64, u64),
        Cover(u64, usize),
        Home(u64),
    }

    pub enum Count {
        N(usize),
        Exact(u64, u64, u64),
        Sampled(u64),
    }

    pub fn exact_size(p: u64, min: u64, max: u64, n: u64) -> u64 {
        let p = p.min(1_000_000);
        (p * n).div_ceil(1_000_000).max(min).min(max).min(n)
    }

    impl Key<'_> {
        fn order_key(&self, c: &Candidate) -> OrderKey {
            let s = score(&self.salt, self.domain, self.key, c.id);
            (weighted(&s, u64::from(c.weight)), s, c.id)
        }

        /// Global order, or with `local = Some(p)` nearer `p` first.
        pub fn rank(&self, cs: &[Candidate], local: Option<(u64, &Ultrametric)>) -> Vec<u64> {
            let mut keyed: Vec<(u64, Reverse<OrderKey>)> = cs
                .iter()
                .filter(|c| c.weight > 0)
                .map(|c| {
                    let near = local.map_or(0, |(p, u)| u.distance(p, c.node));
                    (near, Reverse(self.order_key(c)))
                })
                .collect();
            keyed.sort();
            keyed.into_iter().map(|(_, k)| k.0.2).collect()
        }

        /// `L(h) ≤ w × L(h_p)`, with `h_p = floor((10^6 − p) · 2^64 / 10^6)`.
        pub fn sampled(&self, c: &Candidate, p: u64) -> bool {
            if c.weight == 0 || p == 0 {
                return false;
            }
            if p >= 1_000_000 {
                return true;
            }
            let h = h(&score(&self.salt, self.domain, self.key, c.id));
            u128::from(neg_log2(h)) <= u128::from(c.weight) * u128::from(neg_log2(h_p(p)))
        }

        /// The home block at radius `r`, as a set of nodes of `universe`.
        pub fn home(
            &self,
            r: u64,
            cs: &[Candidate],
            u: &Ultrametric,
            universe: &BTreeSet<u64>,
        ) -> Option<BTreeSet<u64>> {
            let mut blocks: BTreeMap<u64, (u64, BTreeSet<u64>)> = BTreeMap::new();
            for c in cs.iter().filter(|c| c.weight > 0) {
                let mut all = universe.clone();
                all.insert(c.node);
                let block = u.ball(c.node, r, &all);
                let name = if r == INF { 0 } else { *block.first().unwrap() };
                blocks.entry(name).or_insert((0, block)).0 += u64::from(c.weight);
            }
            let domain = [self.domain, b"/home"].concat();
            blocks
                .into_iter()
                .max_by_key(|(name, (weight, _))| {
                    let s = score(&self.salt, &domain, self.key, *name);
                    (weighted(&s, *weight), s, *name)
                })
                .map(|(_, (_, block))| block)
        }

        /// The selection, and the radius the scope came to.
        pub fn select(
            &self,
            cs: &[Candidate],
            u: &Ultrametric,
            scope: &Scope,
            local: Option<u64>,
            count: &Count,
        ) -> (Vec<u64>, u64) {
            let cs = as_set(cs);
            let eligible: Vec<Candidate> = cs.iter().copied().filter(|c| c.weight > 0).collect();
            let mut universe: BTreeSet<u64> = u.nodes.clone();
            universe.extend(cs.iter().map(|c| c.node));
            let (inside, radius): (Vec<Candidate>, u64) = match *scope {
                Scope::Root => (eligible.clone(), INF),
                Scope::Around(p, r) => (
                    eligible
                        .iter()
                        .copied()
                        .filter(|c| r == INF || u.distance(p, c.node) <= r)
                        .collect(),
                    r,
                ),
                Scope::Cover(p, k) => {
                    let nodes: Vec<u64> = eligible.iter().map(|c| c.node).collect();
                    let r = u.cover(p, k, &nodes);
                    (
                        eligible
                            .iter()
                            .copied()
                            .filter(|c| r == INF || u.distance(p, c.node) <= r)
                            .collect(),
                        r,
                    )
                }
                Scope::Home(r) => match self.home(r, &cs, u, &universe) {
                    Some(block) => (
                        eligible
                            .iter()
                            .copied()
                            .filter(|c| block.contains(&c.node))
                            .collect(),
                        r,
                    ),
                    None => (Vec::new(), r),
                },
            };
            let ranked = self.rank(&inside, local.map(|p| (p, u)));
            let chosen = match *count {
                Count::N(n) => ranked.into_iter().take(n).collect(),
                Count::Exact(p, min, max) => {
                    let size = exact_size(p, min, max, ranked.len() as u64) as usize;
                    ranked.into_iter().take(size).collect()
                }
                Count::Sampled(p) => {
                    let by_id: BTreeMap<u64, Candidate> =
                        inside.iter().map(|c| (c.id, *c)).collect();
                    ranked
                        .into_iter()
                        .filter(|id| self.sampled(&by_id[id], p))
                        .collect()
                }
            };
            (chosen, radius)
        }
    }

    pub fn h_p(p: u64) -> u64 {
        ((u128::from(1_000_000 - p) << 64) / 1_000_000) as u64
    }
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/select.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn cost_json(c: u64) -> Json {
    if c == reference::INF {
        json!("infinite")
    } else {
        json!(c)
    }
}

fn cost_of(j: &Json) -> Cost {
    match j.as_u64() {
        Some(c) => Cost::Finite(c as u32),
        None => {
            assert_eq!(j, "infinite");
            Cost::Infinite
        }
    }
}

fn reference_cost(j: &Json) -> u64 {
    j.as_u64().unwrap_or(reference::INF)
}

/// A node no table lists.
const UNLISTED: u64 = 99;

/// The two hierarchies of the vectors, as JSON inputs.
fn hierarchy_inputs() -> Vec<Json> {
    vec![
        json!({
            "name": "declared",
            "epoch": 5,
            "paths": [
                [1, ["asia", "taipei", "rack-3"]],
                [2, ["asia", "taipei", "rack-3"]],
                [3, ["asia", "taipei", "rack-4"]],
                [4, ["asia", "tokyo", "rack-1"]],
                [5, ["europe", "paris", "rack-1"]],
                [6, ["europe", "paris", "rack-2"]],
                [7, ["europe"]],
                [8, []],
            ],
        }),
        json!({
            "name": "measured",
            "epoch": 9,
            "nodes": [1, 2, 3, 4, 5, 6, 7],
            "costs": [
                [1, 2, 3], [2, 1, 7], [2, 3, 5], [1, 3, 12], [3, 4, 9],
                [4, 5, 2], [5, 6, 9], [1, 6, 20], [1, 1, 4], [3, UNLISTED, 1],
                [6, 7, "infinite"],
            ],
        }),
    ]
}

fn reference_hierarchy(input: &Json) -> reference::Ultrametric {
    if let Some(paths) = input.get("paths") {
        let paths: BTreeMap<u64, Vec<&str>> = paths
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let places = p[1].as_array().unwrap();
                (
                    p[0].as_u64().unwrap(),
                    places.iter().map(|s| s.as_str().unwrap()).collect(),
                )
            })
            .collect();
        reference::Ultrametric::from_paths(&paths)
    } else {
        let nodes: Vec<u64> = serde_json::from_value(input["nodes"].clone()).unwrap();
        let entries: Vec<(u64, u64, u64)> = input["costs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e[0].as_u64().unwrap(),
                    e[1].as_u64().unwrap(),
                    reference_cost(&e[2]),
                )
            })
            .collect();
        reference::Ultrametric::from_costs(&nodes, &entries)
    }
}

fn crate_hierarchy(input: &Json) -> Hierarchy {
    let epoch = input["epoch"].as_u64().unwrap();
    if let Some(paths) = input.get("paths") {
        Hierarchy::from_paths(
            epoch,
            paths.as_array().unwrap().iter().map(|p| {
                let places: Vec<String> = serde_json::from_value(p[1].clone()).unwrap();
                (p[0].as_u64().unwrap(), places)
            }),
        )
    } else {
        let nodes: Vec<u64> = serde_json::from_value(input["nodes"].clone()).unwrap();
        Hierarchy::from_costs(
            epoch,
            nodes,
            input["costs"].as_array().unwrap().iter().map(|e| {
                (
                    e[0].as_u64().unwrap(),
                    e[1].as_u64().unwrap(),
                    cost_of(&e[2]),
                )
            }),
        )
    }
}

const RADII: [u64; 9] = [0, 1, 2, 3, 4, 5, 9, 12, reference::INF];

fn universe(u: &reference::Ultrametric) -> BTreeSet<u64> {
    let mut all = u.nodes.clone();
    all.insert(UNLISTED);
    all
}

fn hierarchy_vectors() -> Vec<Json> {
    hierarchy_inputs()
        .into_iter()
        .map(|input| {
            let u = reference_hierarchy(&input);
            let all = universe(&u);
            let mut distances = Vec::new();
            for &a in &all {
                for &b in all.iter().filter(|&&b| b > a) {
                    distances.push(json!([a, b, cost_json(u.distance(a, b))]));
                }
            }
            let mut balls = Vec::new();
            for &p in &all {
                for &r in &RADII {
                    let ball = u.ball(p, r, &all);
                    balls.push(json!({
                        "centre": p,
                        "radius": cost_json(r),
                        "nodes": ball,
                        "height": cost_json(u.height(&ball, r)),
                    }));
                }
            }
            let given = [1u64, 2, 2, 4, 6, UNLISTED];
            let mut covers = Vec::new();
            for p in [1u64, 4, 7, UNLISTED] {
                for k in 0..=given.len() + 1 {
                    covers.push(json!({
                        "centre": p,
                        "k": k,
                        "radius": cost_json(u.cover(p, k, &given)),
                    }));
                }
            }
            json!({
                "input": input,
                "distances": distances,
                "balls": balls,
                "cover-nodes": given,
                "covers": covers,
            })
        })
        .collect()
}

/// The candidates of every selection: two workers per node of both
/// hierarchies, weights 1 to 3, one of weight 0, one on an unlisted node,
/// and one id listed twice.
fn candidate_list() -> Vec<reference::Candidate> {
    let mut out: Vec<reference::Candidate> = (0..16u64)
        .map(|i| reference::Candidate {
            id: 101 + i,
            node: 1 + i / 2,
            weight: 1 + (i % 3) as u32,
        })
        .collect();
    out[5].weight = 0;
    out.push(reference::Candidate {
        id: 120,
        node: UNLISTED,
        weight: 2,
    });
    out.push(reference::Candidate {
        id: 101,
        node: 3,
        weight: 1,
    });
    out
}

fn scope_json(s: &reference::Scope) -> Json {
    match *s {
        reference::Scope::Root => json!({ "root": null }),
        reference::Scope::Around(p, r) => json!({ "around": p, "radius": cost_json(r) }),
        reference::Scope::Cover(p, k) => json!({ "around": p, "cover": k }),
        reference::Scope::Home(r) => json!({ "home": cost_json(r) }),
    }
}

fn count_json(c: &reference::Count) -> Json {
    match *c {
        reference::Count::N(n) => json!({ "n": n }),
        reference::Count::Exact(p, min, max) => {
            json!({ "exact": { "per-million": p, "min": min, "max": max } })
        }
        reference::Count::Sampled(p) => json!({ "sampled": { "per-million": p } }),
    }
}

fn selection_vectors() -> Vec<Json> {
    use reference::{Count as C, Scope as S};
    let inf = reference::INF;
    let cases: Vec<(S, Option<u64>, C)> = vec![
        (S::Root, None, C::N(1)),
        (S::Root, None, C::N(3)),
        (S::Root, Some(5), C::N(4)),
        (S::Root, None, C::Exact(333_333, 0, 4_294_967_295)),
        (S::Root, None, C::Exact(500_000, 2, 4)),
        (S::Root, None, C::Exact(0, 2, 4_294_967_295)),
        (S::Root, None, C::Sampled(250_000)),
        (S::Root, None, C::Sampled(750_000)),
        (S::Around(1, 0), None, C::N(3)),
        (S::Around(1, 2), None, C::N(3)),
        (S::Around(1, 3), Some(1), C::N(5)),
        (S::Around(5, 4), None, C::Exact(500_000, 0, 4_294_967_295)),
        (S::Around(5, 4), None, C::Sampled(500_000)),
        (S::Around(UNLISTED, 3), None, C::N(2)),
        (S::Around(1, inf), None, C::N(2)),
        (S::Cover(5, 3), None, C::N(3)),
        (S::Cover(8, 4), Some(8), C::N(4)),
        (S::Cover(1, 40), None, C::N(1)),
        (S::Home(2), None, C::N(2)),
        (S::Home(3), None, C::Sampled(500_000)),
        (S::Home(inf), None, C::N(2)),
    ];
    let list = candidate_list();
    let mut out = Vec::new();
    for input in hierarchy_inputs() {
        let u = reference_hierarchy(&input);
        for key in ["alpha", "beta", "13100"] {
            let k = reference::Key {
                salt: reference::salt(b"lab"),
                domain: b"task",
                key: key.as_bytes(),
            };
            for (scope, local, count) in &cases {
                let (chosen, radius) = k.select(&list, &u, scope, *local, count);
                out.push(json!({
                    "hierarchy": input["name"],
                    "key": hex(key.as_bytes()),
                    "scope": scope_json(scope),
                    "order": local.map_or(json!("global"), |p| json!({ "local": p })),
                    "count": count_json(count),
                    "chosen": chosen,
                    "radius": cost_json(radius),
                }));
            }
        }
    }
    out
}

fn sampled_vectors() -> Vec<Json> {
    let k = reference::Key {
        salt: reference::salt(b"lab"),
        domain: b"task",
        key: b"alpha",
    };
    let mut out = Vec::new();
    for p in [0u64, 1, 10_000, 250_000, 500_000, 999_999, 1_000_000] {
        for (id, weight) in [(101u64, 1u32), (102, 2), (103, 3), (104, 0)] {
            let c = reference::Candidate {
                id,
                node: 1,
                weight,
            };
            let h = reference::h(&reference::score(&k.salt, k.domain, k.key, id));
            let mut entry = json!({
                "id": id,
                "weight": weight,
                "per-million": p,
                "h": format!("{h:016x}"),
                "selected": k.sampled(&c, p),
            });
            if p > 0 && p < 1_000_000 {
                let hp = reference::h_p(p);
                entry["h-p"] = json!(format!("{hp:016x}"));
                entry["neg-log2-h-p"] = json!(reference::neg_log2(hp));
            }
            out.push(entry);
        }
    }
    out
}

fn exact_size_vectors() -> Vec<Json> {
    let mut out = Vec::new();
    for (p, min, max) in [
        (0u64, 0u64, 4_294_967_295u64),
        (1, 0, 4_294_967_295),
        (333_333, 0, 4_294_967_295),
        (500_000, 2, 4),
        (1_000_000, 0, 3),
        (2_000_000, 0, 4_294_967_295),
        (500_000, 4, 2),
    ] {
        for n in [0u64, 1, 3, 7, 10] {
            out.push(json!({
                "per-million": p, "min": min, "max": max, "n": n,
                "size": reference::exact_size(p, min, max, n),
            }));
        }
    }
    out
}

fn generate() -> Json {
    let candidates: Vec<Json> = candidate_list()
        .iter()
        .map(|c| json!([c.id, c.node, c.weight]))
        .collect();
    json!({
        "about": "The hierarchy and select (docs/protocol.md, sections 6.11 and 6.12). Costs are integers, or the text \"infinite\". hierarchies: each input is declared location paths [node, [places]] or a node list with cost entries [a, b, cost]; distances lists u(a, b) for every two nodes, node 99 being listed nowhere; balls lists B(centre, radius) with its nodes among the listed ones and node 99, and its height; covers lists cover(k) around a centre over the nodes cover-nodes, one entry per candidate. selections: seed \"lab\" and domain \"task\" (hex below), the candidates [id, node, weight] of candidates at the view epoch view-epoch (id 101 is listed twice, and the entry of larger weight counts), the hierarchy by name, the key in hex, the scope (root; around a node with a radius or cover k; or the key's home at a radius), the order (global, or local from a node), the count (n, an exact share with per-million, min and max, or a sampled share), the chosen ids in ranking order and the radius the scope came to. sampled: candidates of the key \"alpha\" with their weight, the share, h, h_p and L(h_p) where defined, and whether each is selected. exact-sizes: the size of an exact share of n.",
        "seed": hex(b"lab"),
        "domain": hex(b"task"),
        "view-epoch": 17,
        "candidates": candidates,
        "hierarchies": hierarchy_vectors(),
        "selections": selection_vectors(),
        "sampled": sampled_vectors(),
        "exact-sizes": exact_size_vectors(),
    })
}

#[test]
#[ignore = "writes spec/vectors/select.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generate()).unwrap() + "\n";
    std::fs::write(path(), text).unwrap();
}

fn load() -> Json {
    serde_json::from_str(&std::fs::read_to_string(path()).unwrap()).unwrap()
}

#[test]
fn the_reference_gives_the_file() {
    assert_eq!(load(), generate(), "the reference no longer gives the file");
}

#[test]
fn the_crate_matches_the_hierarchies() {
    let file = load();
    for h in file["hierarchies"].as_array().unwrap() {
        let hierarchy = crate_hierarchy(&h["input"]);
        assert_eq!(hierarchy.epoch(), h["input"]["epoch"].as_u64().unwrap());
        for d in h["distances"].as_array().unwrap() {
            let (a, b) = (d[0].as_u64().unwrap(), d[1].as_u64().unwrap());
            assert_eq!(hierarchy.distance(a, b), cost_of(&d[2]), "{d}");
            assert_eq!(hierarchy.distance(b, a), cost_of(&d[2]), "{d}");
        }
        let listed: Vec<u64> = hierarchy
            .nodes()
            .iter()
            .copied()
            .chain([UNLISTED])
            .collect();
        for b in h["balls"].as_array().unwrap() {
            let ball = hierarchy.ball(b["centre"].as_u64().unwrap(), cost_of(&b["radius"]));
            let nodes: Vec<u64> = listed
                .iter()
                .copied()
                .filter(|&n| ball.contains(n))
                .collect();
            assert_eq!(json!(nodes), b["nodes"], "{b}");
            assert_eq!(ball.height(), cost_of(&b["height"]), "{b}");
        }
        let given: Vec<u64> = serde_json::from_value(h["cover-nodes"].clone()).unwrap();
        for c in h["covers"].as_array().unwrap() {
            let r = hierarchy.cover(
                c["centre"].as_u64().unwrap(),
                c["k"].as_u64().unwrap() as usize,
                given.iter().copied(),
            );
            assert_eq!(r, cost_of(&c["radius"]), "{c}");
        }
    }
}

fn crate_scope(j: &Json) -> Scope {
    if j.get("root").is_some() {
        Scope::Root
    } else if let Some(r) = j.get("home") {
        Scope::Home { radius: cost_of(r) }
    } else {
        let node = j["around"].as_u64().unwrap();
        let radius = match j.get("cover") {
            Some(k) => Radius::Cover(k.as_u64().unwrap() as u32),
            None => Radius::Cost(cost_of(&j["radius"])),
        };
        Scope::Around { node, radius }
    }
}

fn crate_count(j: &Json) -> Count {
    if let Some(n) = j.get("n") {
        Count::N(n.as_u64().unwrap() as u32)
    } else if let Some(e) = j.get("exact") {
        Count::Exact {
            per_million: e["per-million"].as_u64().unwrap() as u32,
            min: e["min"].as_u64().unwrap() as u32,
            max: e["max"].as_u64().unwrap() as u32,
        }
    } else {
        Count::Sampled {
            per_million: j["sampled"]["per-million"].as_u64().unwrap() as u32,
        }
    }
}

#[test]
fn the_crate_matches_the_selections() {
    let file = load();
    let salt = GroupSalt::derive(&unhex(file["seed"].as_str().unwrap()));
    let domain = unhex(file["domain"].as_str().unwrap());
    let epoch = file["view-epoch"].as_u64().unwrap();
    let candidates = Candidates::new(
        epoch,
        file["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| Candidate {
                id: c[0].as_u64().unwrap(),
                node: c[1].as_u64().unwrap(),
                weight: c[2].as_u64().unwrap() as u32,
            }),
    );
    let hierarchies: BTreeMap<String, Hierarchy> = file["hierarchies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["input"]["name"].as_str().unwrap().to_string(),
                crate_hierarchy(&h["input"]),
            )
        })
        .collect();
    for s in file["selections"].as_array().unwrap() {
        let hierarchy = &hierarchies[s["hierarchy"].as_str().unwrap()];
        let key = unhex(s["key"].as_str().unwrap());
        let order = match s["order"].get("local") {
            Some(p) => Order::Local(p.as_u64().unwrap()),
            None => Order::Global,
        };
        let got = Ranking::new(&salt, &domain, &key).select(
            &candidates,
            hierarchy,
            crate_scope(&s["scope"]),
            order,
            crate_count(&s["count"]),
        );
        assert_eq!(json!(got.chosen), s["chosen"], "{s}");
        assert_eq!(got.radius, cost_of(&s["radius"]), "{s}");
        assert_eq!(got.at.view, epoch);
        assert_eq!(got.at.hierarchy, hierarchy.epoch());
    }
    for c in file["sampled"].as_array().unwrap() {
        let candidate = Candidate {
            id: c["id"].as_u64().unwrap(),
            node: 1,
            weight: c["weight"].as_u64().unwrap() as u32,
        };
        let p = c["per-million"].as_u64().unwrap() as u32;
        assert_eq!(
            Ranking::new(&salt, &domain, b"alpha").sampled(&candidate, p),
            c["selected"].as_bool().unwrap(),
            "{c}"
        );
    }
    for e in file["exact-sizes"].as_array().unwrap() {
        let field = |name: &str| e[name].as_u64().unwrap();
        assert_eq!(
            exact_size(
                field("per-million") as u32,
                field("min") as u32,
                field("max") as u32,
                field("n") as usize
            ) as u64,
            field("size"),
            "{e}"
        );
    }
}
