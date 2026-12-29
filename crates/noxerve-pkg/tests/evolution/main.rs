//! The evolution relation (docs/protocol.md, section 8.11): its laws as
//! properties over random types, its soundness against a model of the
//! runtime library's decoder, and the version rules on real components.

use std::path::Path;

use noxerve_pkg::describe::{Ty, TypeInfo, TypeKind};
use noxerve_pkg::evolution::{self, Change, Step, Types, type_le};
use noxerve_pkg::{Description, FunctionLaw, Law, Manifest};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use semver::Version;

mod types;
mod values;

use types::{Rng, flatten, mutate, tree};
use values::{decode, meaning, value};

fn le(a: &(Ty, Types), b: &(Ty, Types)) -> bool {
    type_le((&a.0, &a.1), (&b.0, &b.1)).is_ok()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// `≤` is reflexive.
    #[test]
    fn fits_itself(t in tree()) {
        let a = flatten(&t, "x:y/i@1.0.0");
        let b = flatten(&t, "x:y/i@1.4.2");
        prop_assert!(le(&a, &a));
        // The interface's version is not part of a type's identity.
        prop_assert!(le(&a, &b), "{:?}", type_le((&a.0, &a.1), (&b.0, &b.1)));
    }

    /// `≤` is transitive, over chains of random changes.
    #[test]
    fn fits_transitively(t in tree(), seed in any::<u64>()) {
        let mut rng = Rng::new(seed);
        let u = mutate(&t, &mut rng);
        let w = mutate(&u, &mut rng);
        let (a, b, c) = (
            flatten(&t, "x:y/i@1.0.0"),
            flatten(&u, "x:y/i@1.1.0"),
            flatten(&w, "x:y/i@1.2.0"),
        );
        if le(&a, &b) && le(&b, &c) {
            prop_assert!(le(&a, &c));
        }
        if le(&c, &b) && le(&b, &a) {
            prop_assert!(le(&c, &a));
        }
    }

    /// `≤` is sound: when `a` fits `b`, the decoder of `b` accepts every
    /// value of `a` and reads it as `a` does.
    #[test]
    fn fits_soundly(t in tree(), seed in any::<u64>()) {
        let mut rng = Rng::new(seed);
        let u = mutate(&t, &mut rng);
        for (from, to) in [(&t, &u), (&u, &t)] {
            let a = flatten(from, "x:y/i@1.0.0");
            let b = flatten(to, "x:y/i@2.0.0");
            if !le(&a, &b) {
                continue;
            }
            for _ in 0..16 {
                let v = value(&a.0, &a.1, &mut rng);
                let as_a = decode(&v, &a.0, &a.1);
                prop_assert!(as_a.is_some(), "the model refuses its own value {v:?}");
                let as_b = decode(&v, &b.0, &b.1);
                prop_assert!(as_b.is_some(), "{v:?} of {from:?} is refused by {to:?}");
                prop_assert_eq!(meaning(as_a.unwrap()), meaning(as_b.unwrap()));
            }
        }
    }
}

/// The random changes are not all safe or all breaking: the properties
/// above test both sides.
#[test]
fn changes_are_mixed() {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut fit, mut not) = (0, 0);
    for seed in 0..400u64 {
        let t = tree().new_tree(&mut runner).unwrap().current();
        let u = mutate(&t, &mut Rng::new(seed));
        if le(&flatten(&t, "x:y/i"), &flatten(&u, "x:y/i")) {
            fit += 1;
        } else {
            not += 1;
        }
    }
    assert!(fit > 40 && not > 40, "{fit} fit, {not} do not");
}

// ----- Types, by case --------------------------------------------------------

fn record(fields: &[(&str, Ty)]) -> (Ty, Types) {
    let types = Types::from([(
        "x:y/i#r".to_string(),
        TypeInfo {
            docs: String::new(),
            kind: TypeKind::Record(
                fields
                    .iter()
                    .map(|(n, t)| (n.to_string(), t.clone()))
                    .collect(),
            ),
        },
    )]);
    (Ty::Named("x:y/i#r".into()), types)
}

fn variant(cases: &[(&str, Option<Ty>)]) -> (Ty, Types) {
    let types = Types::from([(
        "x:y/i#v".to_string(),
        TypeInfo {
            docs: String::new(),
            kind: TypeKind::Variant(
                cases
                    .iter()
                    .map(|(n, t)| (n.to_string(), t.clone()))
                    .collect(),
            ),
        },
    )]);
    (Ty::Named("x:y/i#v".into()), types)
}

fn why(a: &(Ty, Types), b: &(Ty, Types)) -> String {
    type_le((&a.0, &a.1), (&b.0, &b.1)).unwrap_err()
}

#[test]
fn records_gain_only_option_fields() {
    let opt = Ty::Option(Box::new(Ty::String));
    let old = record(&[("a", Ty::U32)]);
    assert!(le(&old, &record(&[("a", Ty::U32), ("b", opt.clone())])));
    assert_eq!(
        why(&old, &record(&[("a", Ty::U32), ("b", Ty::String)])),
        "field `b` added, and it is not an option"
    );
    assert_eq!(why(&old, &record(&[])), "field `a` removed");
    assert_eq!(why(&old, &record(&[("a", Ty::U64)])), "a: u32 became u64");
    // Results flow the other way: a new version that leaves out an option
    // field still gives what an old caller reads.
    assert!(le(
        &record(&[("a", Ty::U32)]),
        &record(&[("a", Ty::U32), ("b", opt)])
    ));
}

#[test]
fn variants_gain_cases() {
    let old = variant(&[("a", None), ("b", Some(Ty::String))]);
    assert!(le(
        &old,
        &variant(&[("a", None), ("b", Some(Ty::String)), ("c", None)])
    ));
    assert_eq!(why(&old, &variant(&[("a", None)])), "case `b` removed");
    assert_eq!(
        why(
            &old,
            &variant(&[("a", Some(Ty::U8)), ("b", Some(Ty::String))])
        ),
        "case `a` gained its payload"
    );
    assert_eq!(
        why(&old, &variant(&[("a", None), ("b", Some(Ty::Char))])),
        "b: string became char"
    );
}

#[test]
fn primitives_fit_only_themselves() {
    let prims = [
        Ty::Bool,
        Ty::S8,
        Ty::U8,
        Ty::S16,
        Ty::U16,
        Ty::S32,
        Ty::U32,
        Ty::S64,
        Ty::U64,
        Ty::F32,
        Ty::F64,
        Ty::Char,
        Ty::String,
        Ty::Callable,
    ];
    for a in &prims {
        for b in &prims {
            let fits = type_le((a, &Types::new()), (b, &Types::new())).is_ok();
            assert_eq!(fits, a == b, "{a:?} and {b:?}");
        }
    }
    // Nor does a type fit an option of it: the decoder would read a
    // `none` inside as the outer one.
    assert!(
        type_le(
            (&Ty::U8, &Types::new()),
            (&Ty::Option(Box::new(Ty::U8)), &Types::new())
        )
        .is_err()
    );
}

// ----- Laws ------------------------------------------------------------------

fn laws() -> Vec<FunctionLaw> {
    let mut out = Vec::new();
    for law in Law::ALL {
        out.push(FunctionLaw {
            law,
            effect_key: None,
        });
    }
    for key in ["k", "j"] {
        out.push(FunctionLaw {
            law: Law::Once,
            effect_key: Some(key.into()),
        });
    }
    out
}

/// The order of laws is a preorder: a later version may promise more,
/// never less.
#[test]
fn laws_are_preordered() {
    let le = |a: &FunctionLaw, b: &FunctionLaw| evolution::law_le(a, b, false).is_ok();
    let all = laws();
    for a in &all {
        assert!(le(a, a));
        for b in &all {
            for c in &all {
                if le(a, b) && le(b, c) {
                    assert!(le(a, c), "{a:?} {b:?} {c:?}");
                }
            }
        }
    }
    let once = |key: Option<&str>| FunctionLaw {
        law: Law::Once,
        effect_key: key.map(str::to_string),
    };
    let plain = |law| FunctionLaw {
        law,
        effect_key: None,
    };
    assert!(le(&plain(Law::Once), &plain(Law::Idempotent)));
    assert!(le(&plain(Law::Idempotent), &plain(Law::ReadOnly)));
    assert!(!le(&plain(Law::Idempotent), &plain(Law::Once)));
    assert!(le(&once(None), &once(Some("k"))));
    assert!(!le(&once(Some("k")), &once(None)));
    assert!(!le(&once(Some("k")), &once(Some("j"))));
    assert!(le(&once(Some("k")), &plain(Law::Idempotent)));
    assert_eq!(
        evolution::law_le(&plain(Law::Idempotent), &once(Some("k")), false),
        Err("law `idempotent` became `once` with effect key `k`".into())
    );
}

// ----- Versions --------------------------------------------------------------

#[test]
fn version_steps_follow_cargo() {
    let step =
        |a: &str, b: &str| Step::between(&Version::parse(a).unwrap(), &Version::parse(b).unwrap());
    assert_eq!(step("1.2.3", "1.2.3"), Some(Step::None));
    assert_eq!(step("1.2.3", "1.2.4"), Some(Step::Fix));
    assert_eq!(step("1.2.3", "1.3.0"), Some(Step::Feature));
    assert_eq!(step("1.2.3", "2.0.0"), Some(Step::Class));
    assert_eq!(step("0.2.3", "0.2.4"), Some(Step::Feature));
    assert_eq!(step("0.2.3", "0.3.0"), Some(Step::Class));
    assert_eq!(step("0.0.3", "0.0.4"), Some(Step::Class));
    assert_eq!(step("1.0.0-rc.1", "1.0.0"), Some(Step::Fix));
    assert_eq!(step("1.2.3", "1.2.2"), None);
    assert!(Change::Same.needs() < Change::Compatible.needs());
    assert!(Change::Compatible.needs() < Change::Breaking.needs());
}

// ----- Components ------------------------------------------------------------

/// The description of a component of `interface` (WIT text), with `laws`
/// for its functions, and its manifest, at `version`.
fn service(
    version: &str,
    iface_version: &str,
    interface: &str,
    laws: &str,
) -> (Description, Manifest) {
    let wit = format!(
        "package test:evo@{iface_version};\n\ninterface api {{\n{interface}\n}}\n\n\
         world service {{\n    include noxerve:platform/service-worker@0.1.0;\n    export api;\n}}\n"
    );
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let pkg = resolve.push_str("evo.wit", &wit).unwrap();
    let world = resolve.select_world(&[pkg], Some("service")).unwrap();
    let mut module = wit_component::dummy_module(
        &resolve,
        world,
        wit_parser::ManglingAndAbi::Standard32,
        wit_component::IndexType::I32,
    );
    wit_component::embed_component_metadata(
        &mut module,
        &resolve,
        world,
        wit_component::StringEncoding::UTF8,
        false,
    )
    .unwrap();
    let wasm = wit_component::ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    let name = format!("test:evo/api@{iface_version}");
    let laws: String = laws
        .split(';')
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (f, law) = l.split_once('=').unwrap();
            format!("\"{name}#{}\" = {}\n", f.trim(), law.trim())
        })
        .collect();
    let manifest = Manifest::parse(&format!(
        "[service]\nid = \"org.example.evo\"\nname = \"Evo\"\nversion = \"{version}\"\n\
         [interfaces]\nexports = [\"{name}\"]\n[state.rooms]\nkind = \"map\"\nkey = \"room\"\n\
         [laws]\n{laws}"
    ))
    .unwrap();
    let description = Description::of_component(&wasm, &manifest, "").unwrap();
    (description, manifest)
}

const V1: &str = "
    record query { text: string, limit: u32 }
    variant reply { found(list<string>), empty }
    find: func(q: query) -> reply;
    remove: func(id: string);
";
const V1_LAWS: &str = "find = \"read-only\";remove = { law = \"once\", effect-key = \"id\" }";

fn evolve(old: &(Description, Manifest), new: &(Description, Manifest)) -> evolution::Evolution {
    evolution::evolve((&old.0, &old.1), (&new.0, &new.1)).unwrap()
}

fn shown(e: &evolution::Evolution) -> Vec<String> {
    e.differences.iter().map(ToString::to_string).collect()
}

#[test]
fn the_same_api_may_keep_its_version() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    for v in ["1.0.0", "1.0.1", "1.1.0", "2.0.0"] {
        let e = evolve(&old, &service(v, "1.0.0", V1, V1_LAWS));
        assert_eq!(e.change, Change::Same);
        assert!(e.allowed(), "{v}: {:?}", e.refusals);
    }
    let e = evolve(&old, &service("0.9.0", "1.0.0", V1, V1_LAWS));
    assert_eq!(
        e.refusals,
        ["org.example.evo: version 0.9.0 is lower than 1.0.0"]
    );
}

#[test]
fn additions_need_a_feature_version() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let added = V1.replace(
        "record query { text: string, limit: u32 }",
        "record query { text: string, limit: u32, lang: option<string> }",
    ) + "    count: func() -> u64;\n";
    let laws = format!("{V1_LAWS};count = \"read-only\"");

    let e = evolve(&old, &service("1.0.1", "1.0.1", &added, &laws));
    assert_eq!(e.change, Change::Compatible);
    assert_eq!(
        shown(&e),
        [
            "compatible at api.count: function added",
            "compatible at api.find: parameter `q`: field `lang` added",
        ]
    );
    assert_eq!(
        e.refusals,
        [
            "org.example.evo: a compatible change needs a new feature version, and 1.0.0 to 1.0.1 is a fix",
            "test:evo/api@1.0.1: a compatible change needs a new feature version, and 1.0.0 to 1.0.1 is a fix",
        ]
    );
    assert!(evolve(&old, &service("1.1.0", "1.1.0", &added, &laws)).allowed());
    // Below 1.0.0, the patch version is the feature version.
    let old = service("0.3.0", "0.3.0", V1, V1_LAWS);
    assert!(evolve(&old, &service("0.3.1", "0.3.1", &added, &laws)).allowed());
}

#[test]
fn breaking_changes_need_a_major_version() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let cases = [
        (
            V1.replace("    remove: func(id: string);\n", ""),
            "find = \"read-only\"",
            "breaking at api.remove: function removed",
        ),
        (
            V1.replace(
                "found(list<string>), empty",
                "found(list<string>), empty, later",
            ),
            V1_LAWS,
            "breaking at api.find: result: case `later` added",
        ),
        (
            V1.replace("limit: u32", "limit: u64"),
            V1_LAWS,
            "breaking at api.find: parameter `q`: limit: u32 became u64",
        ),
        (
            V1.replace("remove: func(id: string)", "remove: func(key: string)"),
            "find = \"read-only\";remove = { law = \"once\", effect-key = \"key\" }",
            "breaking at api.remove: law `once` with effect key `id` became `once` with effect key `key`\n\
             breaking at api.remove: parameters (id) became (key)",
        ),
        (
            V1.to_string(),
            "find = \"idempotent\";remove = { law = \"once\", effect-key = \"id\" }",
            "breaking at api.find: law `read-only` became `idempotent`",
        ),
        (
            V1.to_string(),
            "find = \"read-only\";remove = \"once\"",
            "breaking at api.remove: law `once` with effect key `id` became `once`",
        ),
    ];
    for (wit, laws, difference) in cases {
        let e = evolve(&old, &service("1.1.0", "1.1.0", &wit, laws));
        assert_eq!(e.change, Change::Breaking);
        assert_eq!(shown(&e).join("\n"), difference);
        assert_eq!(e.refusals.len(), 2, "{:?}", e.refusals);
        assert!(evolve(&old, &service("2.0.0", "2.0.0", &wit, laws)).allowed());
        // The interface's own version counts too.
        let e = evolve(&old, &service("2.0.0", "1.1.0", &wit, laws));
        assert_eq!(
            e.refusals,
            [
                "test:evo/api@1.1.0: a breaking change needs a new major version, and 1.0.0 to 1.1.0 is a new feature version"
            ]
        );
    }
}

#[test]
fn promising_more_is_compatible() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let added = V1.replace("found(list<string>), empty", "found(list<string>)");
    let e = evolve(
        &old,
        &service(
            "1.1.0",
            "1.1.0",
            &added,
            "find = \"read-only\";remove = \"idempotent\"",
        ),
    );
    assert_eq!(
        shown(&e),
        [
            "compatible at api.find: result: case `empty` removed",
            "compatible at api.remove: law `once` with effect key `id` became `idempotent`",
        ]
    );
    assert!(e.allowed());
}

#[test]
fn state_is_declared_again() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let mut new = service("1.0.0", "1.0.0", V1, V1_LAWS);
    new.1.state.get_mut("rooms").unwrap().key = None;
    let e = evolve(&old, &new);
    assert_eq!(
        shown(&e),
        ["breaking at state `rooms`: key room became (none)"]
    );
    new.1.state.clear();
    assert_eq!(
        shown(&evolve(&old, &new)),
        ["breaking at state `rooms`: removed"]
    );
    let mut more = service("1.1.0", "1.0.0", V1, V1_LAWS);
    more.1
        .state
        .insert("seen".into(), old.1.state["rooms"].clone());
    let e = evolve(&old, &more);
    assert_eq!(shown(&e), ["compatible at state `seen`: added"]);
    assert!(e.allowed(), "{:?}", e.refusals);
}

#[test]
fn another_service_is_refused() {
    let old = service("1.0.0", "1.0.0", V1, V1_LAWS);
    let mut other = service("1.0.0", "1.0.0", V1, V1_LAWS);
    other.1.service.id = "org.example.other".into();
    assert_eq!(
        evolve(&old, &other).refusals,
        ["the previous package is another service, org.example.evo, not org.example.other"]
    );
    let mut unversioned = old.clone();
    unversioned.1.service.version = "1".into();
    assert!(evolution::evolve((&unversioned.0, &unversioned.1), (&old.0, &old.1)).is_err());
}
