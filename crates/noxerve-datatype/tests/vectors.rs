//! Checks NoxDataType payload encoding against `spec/vectors/datatype.json`
//! (see `docs/protocol.md`, section 5).
//!
//! The vectors are generated from this crate by the ignored test
//! `generate_vectors`:
//!
//! ```sh
//! cargo test -p noxerve-datatype --test vectors -- --ignored generate_vectors
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

use noxerve_datatype::{CallableIndex, Error, Payload, Value};
use noxerve_machine::hex;
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/datatype.json")
}

fn unhex(s: &str) -> Vec<u8> {
    noxerve_machine::unhex(s).expect("hex")
}

/// The vectors' JSON notation for a value: a one-entry object naming the
/// kind. Floats are the 16 hex digits of their IEEE 754 binary64 bits.
/// `{"nested-list": n}` stands for `n` lists around a null.
fn to_json(value: &Value) -> Json {
    match value {
        Value::Null => json!({ "null": null }),
        Value::Bool(b) => json!({ "bool": b }),
        Value::Int(i) => json!({ "int": i }),
        Value::Float(f) => json!({ "float": format!("{:016x}", f.to_bits()) }),
        Value::Text(t) => json!({ "text": t }),
        Value::Bytes(b) => json!({ "bytes": hex(b) }),
        Value::List(items) => json!({ "list": items.iter().map(to_json).collect::<Vec<_>>() }),
        Value::Map(entries) => {
            let map: serde_json::Map<String, Json> = entries
                .iter()
                .map(|(k, v)| (k.clone(), to_json(v)))
                .collect();
            json!({ "map": map })
        }
        Value::Callable(CallableIndex(i)) => json!({ "callable": i }),
    }
}

fn from_json(json: &Json) -> Value {
    let object = json.as_object().expect("a value is a one-entry object");
    assert_eq!(object.len(), 1, "a value is a one-entry object: {json}");
    let (kind, inner) = object.iter().next().unwrap();
    match kind.as_str() {
        "null" => Value::Null,
        "bool" => Value::Bool(inner.as_bool().unwrap()),
        "int" => Value::Int(inner.as_i64().unwrap()),
        "float" => Value::Float(f64::from_bits(
            u64::from_str_radix(inner.as_str().unwrap(), 16).unwrap(),
        )),
        "text" => Value::Text(inner.as_str().unwrap().to_owned()),
        "bytes" => Value::Bytes(unhex(inner.as_str().unwrap())),
        "list" => Value::List(inner.as_array().unwrap().iter().map(from_json).collect()),
        "map" => Value::Map(
            inner
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), from_json(v)))
                .collect(),
        ),
        "callable" => Value::Callable(CallableIndex(
            u32::try_from(inner.as_u64().unwrap()).unwrap(),
        )),
        // Shorthand for values nested too deep for JSON parsers.
        "nested-list" => list_nested(inner.as_u64().unwrap() as usize),
        other => panic!("unknown kind {other}"),
    }
}

/// Compares values bit for bit, so NaN equals NaN and 0.0 differs from -0.0.
fn same(a: &Value, b: &Value) -> bool {
    to_json(a) == to_json(b)
}

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/datatype.json");
    serde_json::from_str(&text).expect("valid JSON")
}

#[test]
fn encodings_match_the_vectors() {
    let vectors = load();
    let cases = vectors["encode"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let value = from_json(&case["value"]);
        let table = vec![(); case["callables"].as_u64().unwrap() as usize];
        let payload = Payload::encode(&value, table).unwrap();
        assert_eq!(hex(&payload.data), case["data"].as_str().unwrap(), "{name}");
        let decoded = payload.decode().unwrap();
        assert!(same(&decoded, &value), "{name}: decodes to {decoded:?}");
    }
}

#[test]
fn decoding_matches_the_vectors() {
    let vectors = load();
    let cases = vectors["decode"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let payload = Payload {
            data: unhex(case["data"].as_str().unwrap()),
            callables: vec![(); case["callables"].as_u64().unwrap() as usize],
        };
        let result = payload.decode();
        match (&result, case.get("value"), case.get("error")) {
            (Ok(value), Some(expected), None) => {
                assert!(same(value, &from_json(expected)), "{name}: got {value:?}")
            }
            (Err(Error::Decode(_)), None, Some(e)) if e == "decode" => {}
            (Err(Error::DanglingCallable(..)), None, Some(e)) if e == "dangling-callable" => {}
            _ => panic!("{name}: got {result:?}, expected {case}"),
        }
    }
}

#[test]
fn encoding_refuses_dangling_callables() {
    let vectors = load();
    for case in vectors["encode_errors"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let value = from_json(&case["value"]);
        let table = vec![(); case["callables"].as_u64().unwrap() as usize];
        assert!(
            matches!(
                Payload::encode(&value, table),
                Err(Error::DanglingCallable(..))
            ),
            "{name}"
        );
    }
}

fn list_nested(depth: usize) -> Value {
    let mut v = Value::Null;
    for _ in 0..depth {
        v = Value::List(vec![v]);
    }
    v
}

fn cbor(parts: &[&str]) -> String {
    parts.concat()
}

/// Writes `spec/vectors/datatype.json` from the current code.
#[test]
#[ignore = "generates spec/vectors/datatype.json"]
fn generate_vectors() {
    let map = |entries: &[(&str, Value)]| {
        Value::Map(
            entries
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<BTreeMap<_, _>>(),
        )
    };
    let callable = |i| Value::Callable(CallableIndex(i));
    let encode: Vec<(&str, Value, usize)> = vec![
        ("null", Value::Null, 0),
        ("bool true", Value::Bool(true), 0),
        ("bool false", Value::Bool(false), 0),
        ("int 0", Value::Int(0), 0),
        ("int 23", Value::Int(23), 0),
        ("int 24", Value::Int(24), 0),
        ("int 255", Value::Int(255), 0),
        ("int 256", Value::Int(256), 0),
        ("int 65536", Value::Int(65536), 0),
        ("int 4294967296", Value::Int(1 << 32), 0),
        ("int -1", Value::Int(-1), 0),
        ("int -24", Value::Int(-24), 0),
        ("int -25", Value::Int(-25), 0),
        ("int max", Value::Int(i64::MAX), 0),
        ("int min", Value::Int(i64::MIN), 0),
        ("float 1.5 (fits binary16)", Value::Float(1.5), 0),
        ("float 100000 (fits binary32)", Value::Float(100_000.0), 0),
        ("float 0.1 (needs binary64)", Value::Float(0.1), 0),
        ("float 0", Value::Float(0.0), 0),
        ("float -0", Value::Float(-0.0), 0),
        ("float infinity", Value::Float(f64::INFINITY), 0),
        ("float NaN", Value::Float(f64::NAN), 0),
        ("float -NaN", Value::Float(-f64::NAN), 0),
        (
            "float NaN with a payload (fits binary16)",
            Value::Float(f64::from_bits(0x7ff8_4400_0000_0000)),
            0,
        ),
        (
            "float NaN with a payload (fits binary32)",
            Value::Float(f64::from_bits(0x7ff8_0000_2000_0000)),
            0,
        ),
        (
            "float signaling NaN (needs binary64)",
            Value::Float(f64::from_bits(0x7ff4_0000_0000_0000)),
            0,
        ),
        (
            "float smallest binary16 subnormal",
            Value::Float(f64::from_bits(0x3e70_0000_0000_0000)),
            0,
        ),
        ("float 65504 (largest binary16)", Value::Float(65504.0), 0),
        ("text empty", Value::Text(String::new()), 0),
        ("text hello", Value::Text("hello".into()), 0),
        ("text non-ASCII", Value::Text("grüße, 世界".into()), 0),
        ("bytes empty", Value::Bytes(vec![]), 0),
        ("bytes 01 02 ff", Value::Bytes(vec![1, 2, 255]), 0),
        (
            "bytes, 24 of them (a one-byte length)",
            Value::Bytes((0..24).collect()),
            0,
        ),
        ("list empty", Value::List(vec![]), 0),
        (
            "list mixed",
            Value::List(vec![
                Value::Int(1),
                Value::Text("two".into()),
                Value::Null,
                Value::Bool(false),
            ]),
            0,
        ),
        ("map empty", Value::Map(BTreeMap::new()), 0),
        (
            "map key order",
            map(&[
                ("b", Value::Int(1)),
                ("aa", Value::Int(2)),
                ("a", Value::Int(3)),
                ("B", Value::Int(4)),
            ]),
            0,
        ),
        ("callable 0", callable(0), 1),
        ("callable 3 of 4", callable(3), 4),
        (
            "nested callables",
            map(&[
                ("haha", callable(0)),
                ("inner", Value::List(vec![callable(1), Value::Int(321)])),
            ]),
            2,
        ),
        (
            "callable used twice, deep",
            Value::List(vec![
                map(&[(
                    "handlers",
                    Value::List(vec![
                        map(&[("on-message", callable(1)), ("on-close", callable(0))]),
                        callable(1),
                    ]),
                )]),
                Value::Bytes(vec![0xca, 0xfe]),
            ]),
            2,
        ),
        ("list nested 8 deep", list_nested(8), 0),
    ];

    // Find the deepest list nesting that still decodes.
    let mut limit = 0;
    while Payload::<()>::encode(&list_nested(limit + 1), vec![])
        .unwrap()
        .decode()
        .is_ok()
    {
        limit += 1;
    }

    let null = "644e756c6c";
    let int = "63496e74";
    let float = "65466c6f6174";
    let text = "6454657874";
    let bytes = "654279746573";
    let list = "644c697374";
    let map_ = "634d6170";
    let callable_ = "6843616c6c61626c65";
    let enc = |v: &Value| hex(&Payload::<()>::encode(v, vec![]).unwrap().data);
    let decode: Vec<(&str, String, usize)> = vec![
        ("empty input", String::new(), 0),
        ("trailing bytes after a value", cbor(&[null, "00"]), 0),
        ("unit variant as a map", cbor(&["a1", null, "f6"]), 0),
        ("unknown variant", cbor(&["a1", "63466f6f", "01"]), 0),
        (
            "two entries in the variant map",
            cbor(&["a2", int, "01", int, "02"]),
            0,
        ),
        ("int, non-minimal length", cbor(&["a1", int, "1801"]), 0),
        (
            "int, above i64",
            cbor(&["a1", int, "1bffffffffffffffff"]),
            0,
        ),
        ("int, bignum tag", cbor(&["a1", int, "c24105"]), 0),
        ("int, negative bignum tag", cbor(&["a1", int, "c34105"]), 0),
        ("int, given as a float", cbor(&["a1", int, "f93e00"]), 0),
        ("float, binary16 1.5", cbor(&["a1", float, "f93e00"]), 0),
        (
            "float, binary64 1.5",
            cbor(&["a1", float, "fb3ff8000000000000"]),
            0,
        ),
        ("float, given as an int", cbor(&["a1", float, "01"]), 0),
        (
            "float, binary16 NaN with a payload",
            cbor(&["a1", float, "f97c11"]),
            0,
        ),
        (
            "float, binary32 signaling NaN",
            cbor(&["a1", float, "fa7f800001"]),
            0,
        ),
        (
            "float, binary16 subnormal",
            cbor(&["a1", float, "f98001"]),
            0,
        ),
        ("text, invalid UTF-8", cbor(&["a1", text, "61ff"]), 0),
        (
            "text, indefinite length",
            cbor(&["a1", text, "7f61616162ff"]),
            0,
        ),
        ("bytes, as a byte string", cbor(&["a1", bytes, "420102"]), 0),
        (
            "bytes, indefinite-length byte string",
            cbor(&["a1", bytes, "5f41014102ff"]),
            0,
        ),
        (
            "bytes, as an array of integers",
            cbor(&["a1", bytes, "820102"]),
            0,
        ),
        ("bytes, as an empty array", cbor(&["a1", bytes, "80"]), 0),
        (
            "bytes, under tag 24",
            cbor(&["a1", bytes, "d818", "420102"]),
            0,
        ),
        (
            "bytes, under bignum tag 2",
            cbor(&["a1", bytes, "c2", "420102"]),
            0,
        ),
        (
            "bytes, an indefinite-length chunk inside an indefinite-length byte string",
            cbor(&["a1", bytes, "5f", "5f4101ff", "4102", "ff"]),
            0,
        ),
        (
            "list, indefinite length",
            cbor(&["a1", list, "9f", null, "ff"]),
            0,
        ),
        (
            "map, keys out of order",
            cbor(&["a1", map_, "a2", "6162", null, "6161", null]),
            0,
        ),
        (
            "map, duplicate key",
            cbor(&["a1", map_, "a2", "6161", null, "6161", "a1", int, "01"]),
            0,
        ),
        ("map, integer key", cbor(&["a1", map_, "a1", "01", null]), 0),
        ("tag before a value", cbor(&["c1", "a1", int, "01"]), 0),
        (
            "self-described CBOR tag before a value",
            cbor(&["d9d9f7", "a1", int, "01"]),
            0,
        ),
        (
            "tag inside a value",
            cbor(&["a1", text, "d903ec", "6161"]),
            0,
        ),
        ("undefined", cbor(&["a1", int, "f7"]), 0),
        ("callable in range", cbor(&["a1", callable_, "01"]), 2),
        ("callable out of range", cbor(&["a1", callable_, "01"]), 1),
        (
            "callable with an empty table",
            cbor(&["a1", callable_, "00"]),
            0,
        ),
        (
            "callable index above u32",
            cbor(&["a1", callable_, "1b0000000100000000"]),
            9,
        ),
        (
            "dangling callable nested in a map",
            cbor(&["a1", map_, "a1", "6178", "a1", callable_, "05"]),
            5,
        ),
        (
            "list nested to the decoder's limit",
            enc(&list_nested(limit)),
            0,
        ),
        (
            "list nested one past the decoder's limit",
            enc(&list_nested(limit + 1)),
            0,
        ),
    ];

    let encode_errors = vec![
        json!({ "name": "callable with an empty table", "value": to_json(&callable(0)), "callables": 0 }),
        json!({ "name": "nested dangling callable", "value": to_json(&Value::List(vec![callable(0), map(&[("x", callable(2))])])), "callables": 2 }),
    ];

    let out = json!({
        "about": "NoxDataType payloads (docs/protocol.md, section 5). `data` is the CBOR bytes in hex; `callables` is the length of the callable table. Values use a one-entry object naming the kind; a float is the 16 hex digits of its IEEE 754 binary64 bits. A decode case has either `value` (decoding succeeds) or `error`: `decode` (not a valid payload) or `dangling-callable` (an index outside the table).",
        "max_list_depth": limit,
        "encode": encode.iter().map(|(name, value, n)| {
            let data = Payload::encode(value, vec![(); *n]).unwrap().data;
            json!({ "name": name, "value": to_json(value), "callables": n, "data": hex(&data) })
        }).collect::<Vec<_>>(),
        "encode_errors": encode_errors,
        "decode": decode.iter().map(|(name, data, n)| {
            let payload = Payload { data: unhex(data), callables: vec![(); *n] };
            match payload.decode() {
                Ok(_) if *name == "list nested to the decoder's limit" => json!({ "name": name, "data": data, "callables": n, "value": { "nested-list": limit } }),
                Ok(value) => json!({ "name": name, "data": data, "callables": n, "value": to_json(&value) }),
                Err(Error::DanglingCallable(..)) => json!({ "name": name, "data": data, "callables": n, "error": "dangling-callable" }),
                Err(_) => json!({ "name": name, "data": data, "callables": n, "error": "decode" }),
            }
        }).collect::<Vec<_>>(),
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&out).unwrap() + "\n",
    )
    .unwrap();
}
