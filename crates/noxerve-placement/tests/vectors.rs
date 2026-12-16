//! Checks placement against `spec/vectors/placement.json` (see
//! `docs/protocol.md`, section 6).
//!
//! This file also holds a second, independent implementation of the
//! specification's score functions (`reference`). The vectors' scores come
//! from it, and the tests check that the crate ranks exactly as those scores
//! say, so the crate and the specification cannot drift apart.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-placement --test vectors -- --ignored generate_vectors
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use noxerve_placement::{
    GroupSalt, Needs, Profile, View, WorkerId, place, place_on, prefer_cluster,
};
use serde_json::{Value as Json, json};

/// The specification's functions, written from `docs/protocol.md`.
mod reference {
    /// The BLAKE3 key-derivation context of the salt.
    pub const SALT_CONTEXT: &str = "noxerve 2026 cluster salt";

    pub fn salt(seed: &[u8]) -> [u8; 32] {
        blake3::derive_key(SALT_CONTEXT, seed)
    }

    pub fn score(salt: &[u8; 32], domain: &[u8], key: &[u8], member: u64) -> [u8; 32] {
        let mut input = Vec::new();
        input.extend_from_slice(&(domain.len() as u64).to_be_bytes());
        input.extend_from_slice(domain);
        input.extend_from_slice(&(key.len() as u64).to_be_bytes());
        input.extend_from_slice(key);
        input.extend_from_slice(&member.to_be_bytes());
        *blake3::keyed_hash(salt, &input).as_bytes()
    }

    /// The first eight bytes of a score, big-endian, with the lowest bit set.
    pub fn h(score: &[u8; 32]) -> u64 {
        u64::from_be_bytes(score[..8].try_into().unwrap()) | 1
    }

    /// `-log2(h / 2^64)` in 32.32 fixed point.
    pub fn neg_log2(h: u64) -> u64 {
        assert!(h > 0);
        let e = 63 - u64::from(h.leading_zeros());
        let one: u128 = 1 << 62;
        let mut x: u128 = (u128::from(h) << 62) >> e;
        let mut f: u64 = 0;
        for i in (0..32).rev() {
            x = (x * x) >> 62;
            if x >= 2 * one {
                x >>= 1;
                f |= 1 << i;
            }
        }
        ((64 - e) << 32) - f
    }

    pub fn weighted(score: &[u8; 32], weight: u32) -> u128 {
        (u128::from(weight) << 64) / u128::from(neg_log2(h(score)))
    }
}

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/placement.json")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

fn bytes32(s: &str) -> [u8; 32] {
    unhex(s).try_into().expect("32 bytes")
}

fn ids(json: &Json) -> Vec<WorkerId> {
    json.as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect()
}

fn profile_from(json: &Json) -> Profile {
    Profile {
        weight: json["weight"].as_u64().unwrap() as u32,
        cluster: json["site"].as_str().map(str::to_owned),
        features: json["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_str().unwrap().to_owned())
            .collect(),
        amounts: json["amounts"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_u64().unwrap()))
            .collect(),
    }
}

fn needs_from(json: &Json) -> Needs {
    Needs {
        features: json["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_str().unwrap().to_owned())
            .collect(),
        at_least: json["at_least"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_u64().unwrap()))
            .collect(),
    }
}

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/placement.json");
    serde_json::from_str(&text).expect("valid JSON")
}

/// The ranking the specification defines for `place`.
fn reference_place(
    salt: &[u8; 32],
    members: &[u64],
    domain: &[u8],
    key: &[u8],
    k: usize,
) -> Vec<u64> {
    let set: BTreeSet<u64> = members.iter().copied().collect();
    let mut scored: Vec<_> = set
        .into_iter()
        .map(|m| (reference::score(salt, domain, key, m), m))
        .collect();
    scored.sort_by(|a, b| b.cmp(a));
    scored.into_iter().take(k).map(|(_, m)| m).collect()
}

/// The ranking the specification defines for `place_on`.
fn reference_place_on(
    salt: &[u8; 32],
    nodes: &[(u64, Profile)],
    needs: &Needs,
    domain: &[u8],
    key: &[u8],
    k: usize,
) -> Vec<u64> {
    let mut scored: Vec<_> = nodes
        .iter()
        .filter(|(_, p)| needs.met_by(p))
        .map(|(id, p)| {
            let s = reference::score(salt, domain, key, *id);
            (reference::weighted(&s, p.weight), s, *id)
        })
        .collect();
    scored.sort_by(|a, b| b.cmp(a));
    // A node named twice counts once, by its first entry in this order.
    let mut seen = BTreeSet::new();
    scored
        .into_iter()
        .filter(|(_, _, id)| seen.insert(*id))
        .take(k)
        .map(|(_, _, id)| id)
        .collect()
}

#[test]
fn salts_match() {
    let vectors = load();
    assert_eq!(vectors["salt_context"], reference::SALT_CONTEXT);
    for case in vectors["salts"].as_array().unwrap() {
        let seed = unhex(case["seed"].as_str().unwrap());
        let salt = bytes32(case["salt"].as_str().unwrap());
        assert_eq!(reference::salt(&seed), salt);
        assert!(GroupSalt::derive(&seed) == GroupSalt::from_bytes(salt));
    }
}

#[test]
fn scores_match() {
    let vectors = load();
    for case in vectors["scores"].as_array().unwrap() {
        let salt = bytes32(case["salt"].as_str().unwrap());
        let domain = unhex(case["domain"].as_str().unwrap());
        let key = unhex(case["key"].as_str().unwrap());
        let member = case["member"].as_u64().unwrap();
        let score = reference::score(&salt, &domain, &key, member);
        assert_eq!(hex(&score), case["score"].as_str().unwrap());
        let h = reference::h(&score);
        assert_eq!(format!("{h:016x}"), case["h"].as_str().unwrap());
        assert_eq!(reference::neg_log2(h), case["neg_log2"].as_u64().unwrap());
        for w in case["weighted"].as_array().unwrap() {
            let weight = w["weight"].as_u64().unwrap() as u32;
            assert_eq!(
                format!("{:032x}", reference::weighted(&score, weight)),
                w["score"].as_str().unwrap()
            );
        }
    }
    for case in vectors["neg_log2"].as_array().unwrap() {
        let h = u64::from_str_radix(case["h"].as_str().unwrap(), 16).unwrap();
        assert_eq!(reference::neg_log2(h), case["neg_log2"].as_u64().unwrap());
    }
}

#[test]
fn place_matches() {
    let vectors = load();
    for case in vectors["place"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let salt = bytes32(case["salt"].as_str().unwrap());
        let members = ids(&case["members"]);
        let view = View::new(case["epoch"].as_u64().unwrap(), members.clone());
        let domain = unhex(case["domain"].as_str().unwrap());
        let key = unhex(case["key"].as_str().unwrap());
        let k = case["k"].as_u64().unwrap() as usize;
        let expected = ids(&case["result"]);
        let got = place(&GroupSalt::from_bytes(salt), &view, &domain, &key, k);
        assert_eq!(got, expected, "{name}: the crate");
        let spec = reference_place(&salt, &members, &domain, &key, k);
        assert_eq!(spec, expected, "{name}: the reference");
    }
}

#[test]
fn place_on_matches() {
    let vectors = load();
    for case in vectors["place_on"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let salt = bytes32(case["salt"].as_str().unwrap());
        let nodes: Vec<(u64, Profile)> = case["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["id"].as_u64().unwrap(), profile_from(&n["profile"])))
            .collect();
        let needs = needs_from(&case["needs"]);
        let domain = unhex(case["domain"].as_str().unwrap());
        let key = unhex(case["key"].as_str().unwrap());
        let k = case["k"].as_u64().unwrap() as usize;
        let expected = ids(&case["result"]);
        let got = place_on(
            &GroupSalt::from_bytes(salt),
            nodes.iter().map(|(id, p)| (*id, p)),
            &needs,
            &domain,
            &key,
            k,
        );
        assert_eq!(got, expected, "{name}: the crate");
        let spec = reference_place_on(&salt, &nodes, &needs, &domain, &key, k);
        assert_eq!(spec, expected, "{name}: the reference");
    }
}

#[test]
fn needs_match() {
    let vectors = load();
    for case in vectors["needs"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let met = needs_from(&case["needs"]).met_by(&profile_from(&case["profile"]));
        assert_eq!(met, case["met"].as_bool().unwrap(), "{name}");
    }
}

#[test]
fn prefer_cluster_matches() {
    let vectors = load();
    for case in vectors["prefer_site"].as_array().unwrap() {
        let clusters: BTreeMap<u64, Option<String>> = case["sites"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(id, s)| (id.parse().unwrap(), s.as_str().map(str::to_owned)))
            .collect();
        let got = prefer_cluster(ids(&case["ranked"]), case["site"].as_str().unwrap(), |id| {
            clusters.get(&id).cloned().flatten()
        });
        assert_eq!(got, ids(&case["result"]), "{}", case["name"]);
    }
}

fn profile_json(p: &Profile) -> Json {
    json!({
        "weight": p.weight,
        "site": p.cluster,
        "features": p.features,
        "amounts": p.amounts,
    })
}

fn needs_json(n: &Needs) -> Json {
    json!({ "features": n.features, "at_least": n.at_least })
}

fn profile(
    weight: u32,
    cluster: Option<&str>,
    features: &[&str],
    amounts: &[(&str, u64)],
) -> Profile {
    Profile {
        weight,
        cluster: cluster.map(str::to_owned),
        features: features.iter().map(|f| f.to_string()).collect(),
        amounts: amounts.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
    }
}

fn needs(features: &[&str], at_least: &[(&str, u64)]) -> Needs {
    Needs {
        features: features.iter().map(|f| f.to_string()).collect(),
        at_least: at_least.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
    }
}

/// Salt, domain, key, member.
type ScoreInput = ([u8; 32], &'static [u8], &'static [u8], u64);
/// Name, salt, epoch, members, domain, key, k.
type PlaceInput = (
    &'static str,
    [u8; 32],
    u64,
    Vec<u64>,
    &'static [u8],
    &'static [u8],
    usize,
);
/// Name, nodes, needs, domain, key, k.
type PlaceOnInput = (String, Vec<(u64, Profile)>, Needs, Vec<u8>, Vec<u8>, usize);

/// Writes `spec/vectors/placement.json` from the current code.
#[test]
#[ignore = "generates spec/vectors/placement.json"]
fn generate_vectors() {
    let seeds: [&[u8]; 4] = [b"", b"lab", b"test deployment", &[0u8, 1, 2, 3, 255]];
    let salts: Vec<Json> = seeds
        .iter()
        .map(|seed| json!({ "seed": hex(seed), "salt": hex(&reference::salt(seed)) }))
        .collect();
    let lab = reference::salt(b"lab");
    let zero = [0u8; 32];

    let weights = [1u32, 2, 3, 100, u32::MAX];
    let score_inputs: Vec<ScoreInput> = vec![
        (lab, b"task", b"13100", 1),
        (lab, b"task", b"13100", 4),
        (lab, b"", b"", 0),
        (lab, b"service", b"org.example.transcribe", 3),
        (zero, b"task", b"13100", 0x0001_0203_0405_0607),
        // The length prefixes keep these two apart.
        (lab, b"ab", b"c", 7),
        (lab, b"a", b"bc", 7),
    ];
    let scores: Vec<Json> = score_inputs
        .iter()
        .map(|(salt, domain, key, member)| {
            let s = reference::score(salt, domain, key, *member);
            let h = reference::h(&s);
            json!({
                "salt": hex(salt),
                "domain": hex(domain),
                "key": hex(key),
                "member": member,
                "score": hex(&s),
                "h": format!("{h:016x}"),
                "neg_log2": reference::neg_log2(h),
                "weighted": weights.iter().map(|&w| json!({
                    "weight": w,
                    "score": format!("{:032x}", reference::weighted(&s, w)),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();

    let hs: [u64; 9] = [
        1,
        3,
        1 << 32,
        1 << 62,
        3 << 62,
        1 << 63,
        (1 << 63) | 1,
        u64::MAX,
        0x9e37_79b9_7f4a_7c15,
    ];
    let neg_log2: Vec<Json> = hs
        .iter()
        .map(|&h| json!({ "h": format!("{h:016x}"), "neg_log2": reference::neg_log2(h) }))
        .collect();

    let place_inputs: Vec<PlaceInput> = vec![
        ("4 of 10", lab, 7, (1..=10).collect(), b"task", b"13100", 4),
        (
            "all of 10",
            lab,
            7,
            (1..=10).collect(),
            b"task",
            b"13100",
            10,
        ),
        (
            "unsorted members with duplicates",
            lab,
            3,
            vec![9, 3, 4, 9, 8, 6, 3],
            b"task",
            b"13100",
            5,
        ),
        ("k larger than the view", lab, 1, vec![7, 3], b"d", b"k", 5),
        ("k = 0", lab, 1, vec![1, 2, 3], b"d", b"k", 0),
        ("empty view", lab, 1, vec![], b"d", b"k", 3),
        (
            "large member ids",
            zero,
            2,
            vec![0, 1, 0x0001_0203_0405_0607, 1 << 52, (1 << 53) - 1],
            b"replicas",
            b"room-42",
            5,
        ),
        (
            "empty domain and key",
            lab,
            9,
            (1..=6).collect(),
            b"",
            b"",
            6,
        ),
    ];
    let place_cases: Vec<Json> = place_inputs
        .iter()
        .map(|(name, salt, epoch, members, domain, key, k)| {
            let view = View::new(*epoch, members.clone());
            let result = place(&GroupSalt::from_bytes(*salt), &view, domain, key, *k);
            json!({
                "name": name,
                "salt": hex(salt),
                "epoch": epoch,
                "members": members,
                "domain": hex(domain),
                "key": hex(key),
                "k": k,
                "result": result,
            })
        })
        .collect();

    let gpu_box = profile(2, Some("home"), &["gpu"], &[("ram-mb", 32_000)]);
    let laptop = profile(1, Some("home"), &[], &[("ram-mb", 8_000)]);
    let rented = profile(1, Some("cloud"), &["gpu"], &[("ram-mb", 64_000)]);
    let off = profile(0, Some("cloud"), &["gpu"], &[("ram-mb", 64_000)]);
    let heavy = profile(3, None, &[], &[]);
    let light = profile(1, None, &[], &[]);
    let huge = profile(u32::MAX, None, &[], &[]);
    let docs_nodes = vec![
        (1, gpu_box.clone()),
        (2, laptop.clone()),
        (3, rented.clone()),
    ];
    let gpu_needs = needs(&["gpu"], &[("ram-mb", 16_000)]);
    let mut place_on_inputs: Vec<PlaceOnInput> = vec![
        (
            "the placement guide's example".into(),
            docs_nodes.clone(),
            gpu_needs.clone(),
            b"service".to_vec(),
            b"org.example.transcribe".to_vec(),
            2,
        ),
        (
            "no needs, every node".into(),
            docs_nodes.clone(),
            Needs::default(),
            b"service".to_vec(),
            b"org.example.transcribe".to_vec(),
            3,
        ),
        (
            "weight 0 never qualifies".into(),
            vec![(1, off.clone()), (2, rented.clone())],
            Needs::default(),
            b"t".to_vec(),
            b"k".to_vec(),
            2,
        ),
        (
            "nothing qualifies".into(),
            docs_nodes.clone(),
            needs(&["tpu"], &[]),
            b"t".to_vec(),
            b"k".to_vec(),
            2,
        ),
        (
            "a missing amount fails the need".into(),
            docs_nodes.clone(),
            needs(&[], &[("vram-mb", 1)]),
            b"t".to_vec(),
            b"k".to_vec(),
            3,
        ),
        (
            "the largest weight".into(),
            vec![(1, huge.clone()), (2, light.clone()), (3, heavy.clone())],
            Needs::default(),
            b"t".to_vec(),
            b"k".to_vec(),
            3,
        ),
        (
            "a node named twice counts once, by its best entry that meets the needs".into(),
            vec![
                (1, gpu_box.clone()),
                (2, rented.clone()),
                (1, laptop.clone()),
                (3, rented.clone()),
            ],
            needs(&["gpu"], &[]),
            b"t".to_vec(),
            b"k".to_vec(),
            3,
        ),
    ];
    // Weighted rankings over many keys, so an implementation that differs
    // anywhere in the score function shows up.
    let mixed: Vec<(u64, Profile)> = vec![
        (1, heavy.clone()),
        (2, light.clone()),
        (3, light.clone()),
        (4, profile(2, None, &[], &[])),
        (5, profile(7, None, &[], &[])),
        (0x0001_0203_0405_0607, profile(1, None, &[], &[])),
    ];
    for i in 0..24u32 {
        place_on_inputs.push((
            format!("mixed weights, key {i}"),
            mixed.clone(),
            Needs::default(),
            b"task".to_vec(),
            i.to_be_bytes().to_vec(),
            6,
        ));
    }
    // A node named twice counts once, by its best entry. With these keys
    // its two entries rank apart, with other nodes between them.
    let twice: Vec<(u64, Profile)> = vec![
        (1, light.clone()),
        (2, light.clone()),
        (3, heavy.clone()),
        (4, light.clone()),
        (1, heavy.clone()),
    ];
    for i in [4u32, 6, 8] {
        place_on_inputs.push((
            format!("a node named twice counts once, key {i}"),
            twice.clone(),
            Needs::default(),
            b"task".to_vec(),
            i.to_be_bytes().to_vec(),
            5,
        ));
    }
    // With equal weights, place_on ranks as place does.
    let equal: Vec<(u64, Profile)> = (1..=10).map(|id| (id, light.clone())).collect();
    place_on_inputs.push((
        "equal weights rank as place".into(),
        equal,
        Needs::default(),
        b"task".to_vec(),
        b"13100".to_vec(),
        10,
    ));
    let place_on_cases: Vec<Json> = place_on_inputs
        .iter()
        .map(|(name, nodes, needs, domain, key, k)| {
            let result = place_on(
                &GroupSalt::from_bytes(lab),
                nodes.iter().map(|(id, p)| (*id, p)),
                needs,
                domain,
                key,
                *k,
            );
            json!({
                "name": name,
                "salt": hex(&lab),
                "nodes": nodes.iter().map(|(id, p)| json!({ "id": id, "profile": profile_json(p) })).collect::<Vec<_>>(),
                "needs": needs_json(needs),
                "domain": hex(domain),
                "key": hex(key),
                "k": k,
                "result": result,
            })
        })
        .collect();

    let needs_inputs: Vec<(&str, Profile, Needs)> = vec![
        ("no needs", laptop.clone(), Needs::default()),
        ("no needs, weight 0", off.clone(), Needs::default()),
        ("feature present", rented.clone(), needs(&["gpu"], &[])),
        ("feature missing", laptop.clone(), needs(&["gpu"], &[])),
        (
            "amount equal",
            laptop.clone(),
            needs(&[], &[("ram-mb", 8_000)]),
        ),
        (
            "amount below",
            laptop.clone(),
            needs(&[], &[("ram-mb", 8_001)]),
        ),
        (
            "amount not declared",
            laptop.clone(),
            needs(&[], &[("vram-mb", 0)]),
        ),
        ("feature and amount", gpu_box.clone(), gpu_needs.clone()),
        (
            "weight 0 with everything else met",
            off.clone(),
            gpu_needs.clone(),
        ),
    ];
    let needs_cases: Vec<Json> = needs_inputs
        .iter()
        .map(|(name, p, n)| {
            json!({ "name": name, "profile": profile_json(p), "needs": needs_json(n), "met": n.met_by(p) })
        })
        .collect();

    let clusters: BTreeMap<u64, Option<&str>> = [
        (2, Some("home")),
        (4, Some("home")),
        (5, Some("cloud")),
        (7, None),
        (9, Some("Home")),
    ]
    .into();
    let prefer_inputs: Vec<(&str, Vec<u64>, &str)> = vec![
        ("near first, order kept", vec![5, 2, 7, 4], "home"),
        ("no node at the site", vec![5, 2, 7, 4], "lab"),
        ("site names are compared exactly", vec![9, 5, 2], "home"),
        ("empty ranking", vec![], "home"),
    ];
    let prefer_cases: Vec<Json> = prefer_inputs
        .iter()
        .map(|(name, ranked, cluster)| {
            let result = prefer_cluster(ranked.clone(), cluster, |id| {
                clusters.get(&id).copied().flatten().map(str::to_owned)
            });
            json!({
                "name": name,
                "ranked": ranked,
                "site": cluster,
                "sites": clusters.iter().map(|(id, s)| (id.to_string(), json!(s))).collect::<serde_json::Map<_, _>>(),
                "result": result,
            })
        })
        .collect();

    let out = json!({
        "about": "Placement (docs/protocol.md, section 6). Byte strings (seeds, salts, domains, keys, scores) are hex. Member and node ids are unsigned 64-bit integers. `h` is the first 8 bytes of the score, big-endian, with the lowest bit set, in hex; `neg_log2` is -log2(h / 2^64) in 32.32 fixed point; a weighted score is 32 hex digits (128 bits). Results list ids best first.",
        "salt_context": reference::SALT_CONTEXT,
        "salts": salts,
        "scores": scores,
        "neg_log2": neg_log2,
        "place": place_cases,
        "place_on": place_on_cases,
        "needs": needs_cases,
        "prefer_site": prefer_cases,
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&out).unwrap() + "\n",
    )
    .unwrap();
}
