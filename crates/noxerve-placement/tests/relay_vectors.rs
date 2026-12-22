//! Checks the order of relays against `spec/vectors/relays.json` (see
//! `docs/protocol.md`, section 9.8, "Path choice", and
//! `docs/placement.md`, "Relays").
//!
//! This file also holds a second, independent implementation of the order
//! as the specification states it (`reference_order`), over the
//! specification's own scores. The tests check that the crate and the
//! reference both give each vector's order.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-placement --test relay_vectors -- --ignored generate_vectors
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use noxerve_placement::relays::{Candidate, Links, order};
use noxerve_placement::{GroupSalt, View, WorkerId};
use serde_json::{Value as Json, json};

/// The specification's score: BLAKE3 keyed by the salt, over the domain
/// and the key, each with its length, and the member id.
fn score(salt: &[u8; 32], domain: &[u8], key: &[u8], member: u64) -> [u8; 32] {
    let mut input = Vec::new();
    input.extend_from_slice(&(domain.len() as u64).to_be_bytes());
    input.extend_from_slice(domain);
    input.extend_from_slice(&(key.len() as u64).to_be_bytes());
    input.extend_from_slice(key);
    input.extend_from_slice(&member.to_be_bytes());
    *blake3::keyed_hash(salt, &input).as_bytes()
}

/// The salt of a seed.
fn salt(seed: &[u8]) -> [u8; 32] {
    blake3::derive_key("noxerve 2026 cluster salt", seed)
}

/// One vector's inputs: what the worker `me` knows when it orders relays
/// to `to`.
struct Case {
    name: String,
    seed: Vec<u8>,
    domain: Vec<u8>,
    members: Vec<u64>,
    me: u64,
    to: u64,
    exclude: Vec<u64>,
    relays: u8,
    via: BTreeMap<u64, Vec<u64>>,
    dialled: BTreeSet<u64>,
    held: BTreeSet<u64>,
    unlinked: BTreeSet<u64>,
    marked: BTreeSet<u64>,
}

impl Links for Case {
    fn via(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.via.get(&worker).cloned().unwrap_or_default()
    }
    fn linked(&self, worker: WorkerId) -> bool {
        self.held.contains(&worker)
    }
    fn unlinked(&self, worker: WorkerId) -> bool {
        self.unlinked.contains(&worker)
    }
    fn no_path(&self, relay: WorkerId, to: WorkerId) -> bool {
        to == self.to && self.marked.contains(&relay)
    }
    fn held(&self) -> Vec<WorkerId> {
        self.held.iter().copied().collect()
    }
    fn dialled(&self, worker: WorkerId) -> bool {
        self.dialled.contains(&worker)
    }
    fn listing(&self, worker: WorkerId) -> Vec<WorkerId> {
        (self.via.iter())
            .filter(|(_, v)| v.contains(&worker))
            .map(|(&w, _)| w)
            .collect()
    }
}

/// The crate's order.
fn crate_order(c: &Case) -> Vec<(u64, bool)> {
    let view = View::new(0, c.members.clone());
    let domain = c.domain.clone();
    let got = order(
        &GroupSalt::derive(&c.seed),
        &domain,
        &view,
        c.me,
        c.to,
        &c.exclude,
        c.relays,
        c,
    );
    got.into_iter()
        .map(|Candidate { worker, dial }| (worker, dial))
        .collect()
}

/// The order as the specification states it.
fn reference_order(c: &Case) -> Vec<(u64, bool)> {
    let members: BTreeSet<u64> = c.members.iter().copied().collect();
    let left_out =
        |w: u64| w == c.me || w == c.to || c.exclude.contains(&w) || !members.contains(&w);
    let via = |w: u64| c.via.get(&w).cloned().unwrap_or_default();
    let held = |w: &u64| c.held.contains(w);
    let listed: BTreeSet<u64> = via(c.to).into_iter().filter(|&w| !left_out(w)).collect();
    // Each class is ranked by the score of the caller's and the end's ids.
    let s = salt(&c.seed);
    let key = [c.me.to_be_bytes(), c.to.to_be_bytes()].concat();
    let rank = |mut class: Vec<u64>| {
        class.sort_by_key(|&w| std::cmp::Reverse((score(&s, &c.domain, &key, w), w)));
        class
    };
    let first: Vec<u64> = listed.iter().copied().filter(held).collect();
    let to_dial: Vec<u64> = (listed.iter().copied())
        .filter(|w| !held(w) && !c.unlinked.contains(w))
        .collect();
    let classes: Vec<Vec<u64>> = if c.relays < 2 {
        // The last relay: its links and the members the end lists.
        let mine: Vec<u64> = (c.held.iter().copied())
            .filter(|&w| !left_out(w) && !listed.contains(&w))
            .collect();
        let (lists, rest): (Vec<u64>, Vec<u64>) =
            mine.into_iter().partition(|&w| via(w).contains(&c.to));
        if c.dialled.contains(&c.to) {
            vec![first, to_dial, lists, rest]
        } else {
            vec![first, lists, rest, to_dial]
        }
    } else {
        let others: Vec<u64> = (members.iter().copied())
            .filter(|&w| !left_out(w) && !listed.contains(&w))
            .collect();
        let near: BTreeSet<u64> = listed.iter().flat_map(|&d| via(d)).collect();
        let joined = |x: &u64| near.contains(x) || via(*x).iter().any(|d| listed.contains(d));
        let (two, three): (Vec<u64>, Vec<u64>) =
            others.iter().copied().filter(held).partition(joined);
        let dial: Vec<u64> = (others.into_iter())
            .filter(|w| !held(w) && !c.unlinked.contains(w))
            .collect();
        vec![first, two, three, to_dial, dial]
    };
    let ranked: Vec<u64> = classes.into_iter().flat_map(rank).collect();
    // The relays that answered they have no path come last, in order.
    let (fresh, marked): (Vec<u64>, Vec<u64>) =
        ranked.into_iter().partition(|w| !c.marked.contains(w));
    (fresh.into_iter().chain(marked))
        .map(|w| (w, !held(&w)))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn ids(json: &Json) -> Vec<u64> {
    (json.as_array().unwrap().iter())
        .map(|v| v.as_u64().unwrap())
        .collect()
}

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/relays.json")
}

fn case_from(json: &Json) -> Case {
    let via = (json["via"].as_object().unwrap().iter())
        .map(|(w, v)| (w.parse().unwrap(), ids(v)))
        .collect();
    let set = |k: &str| ids(&json[k]).into_iter().collect();
    Case {
        name: json["name"].as_str().unwrap().into(),
        seed: unhex(json["seed"].as_str().unwrap()),
        domain: unhex(json["domain"].as_str().unwrap()),
        members: ids(&json["members"]),
        me: json["me"].as_u64().unwrap(),
        to: json["to"].as_u64().unwrap(),
        exclude: ids(&json["exclude"]),
        relays: json["relays"].as_u64().unwrap() as u8,
        via,
        dialled: set("dialled"),
        held: set("held"),
        unlinked: set("unlinked"),
        marked: set("marked"),
    }
}

fn case_json(c: &Case, got: &[(u64, bool)]) -> Json {
    let via: serde_json::Map<String, Json> = (c.via.iter())
        .map(|(w, v)| (w.to_string(), json!(v)))
        .collect();
    json!({
        "name": c.name,
        "seed": hex(&c.seed),
        "domain": hex(&c.domain),
        "members": c.members,
        "me": c.me,
        "to": c.to,
        "exclude": c.exclude,
        "relays": c.relays,
        "via": via,
        "dialled": c.dialled,
        "held": c.held,
        "unlinked": c.unlinked,
        "marked": c.marked,
        "order": got.iter().map(|&(w, dial)| json!({ "worker": w, "dial": dial })).collect::<Vec<_>>(),
    })
}

#[test]
fn the_order_matches() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/relays.json");
    let vectors: Json = serde_json::from_str(&text).expect("valid JSON");
    let cases = vectors["orders"].as_array().unwrap();
    assert!(!cases.is_empty());
    for json in cases {
        let c = case_from(json);
        let expected: Vec<(u64, bool)> = (json["order"].as_array().unwrap().iter())
            .map(|o| (o["worker"].as_u64().unwrap(), o["dial"].as_bool().unwrap()))
            .collect();
        assert_eq!(crate_order(&c), expected, "{}: the crate", c.name);
        assert_eq!(reference_order(&c), expected, "{}: the reference", c.name);
    }
}

/// The cases: worker 0 orders relays to worker 11 in a view of 0 to 12.
fn cases() -> Vec<Case> {
    let via: BTreeMap<u64, Vec<u64>> = BTreeMap::from([
        (11, vec![1, 2, 3]),
        (1, vec![11, 7]),
        (4, vec![2, 8]),
        (5, vec![11, 9]),
        (6, vec![10]),
        (8, vec![12]),
    ]);
    let base = |name: &str, relays: u8| Case {
        name: name.into(),
        seed: b"lab".to_vec(),
        domain: b"org.example/relay".to_vec(),
        members: (0..=12).collect(),
        me: 0,
        to: 11,
        exclude: Vec::new(),
        relays,
        via: via.clone(),
        dialled: BTreeSet::new(),
        held: BTreeSet::from([1, 4, 5, 6, 8]),
        unlinked: BTreeSet::from([7]),
        marked: BTreeSet::new(),
    };
    let mut dialled = base(
        "the last relay, with via-dialled: the list right after its links on it, held or dialled",
        1,
    );
    dialled.dialled.insert(11);
    let mut marked = base("a relay that answered it has no path comes last", 2);
    marked.marked.insert(1);
    let mut stale = base(
        "a list that names members outside the view, and an excluded member",
        2,
    );
    stale.via.insert(11, vec![1, 2, 3, 99]);
    stale.exclude.push(4);
    vec![
        base("the first relay: five classes", 2),
        base(
            "the last relay: links that list the end first, then its other links, then the list",
            1,
        ),
        dialled,
        marked,
        stale,
    ]
}

/// Writes `spec/vectors/relays.json` from the current code.
#[test]
#[ignore = "generates spec/vectors/relays.json"]
fn generate_vectors() {
    let orders: Vec<Json> = cases()
        .iter()
        .map(|c| {
            let got = crate_order(c);
            assert_eq!(reference_order(c), got, "{}", c.name);
            case_json(c, &got)
        })
        .collect();
    let vectors = json!({
        "about": "The order of relays (docs/protocol.md, section 9.8, \"Path choice\"). The worker `me` orders the candidate relays to `to` for a path of `relays` relays, its own place included, leaving out `exclude`. `seed` gives the group salt; `domain` is `service_id || \"/relay\"`; byte strings are hex. `via` is what each member lists, `dialled` the members that set `via-dialled`, `held` the members `me` holds a direct link to, `unlinked` those it does not dial, and `marked` the relays that answered it that they have no path to `to`. `order` lists the candidates best first, each with whether trying it needs a dial.",
        "orders": orders,
    });
    let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
