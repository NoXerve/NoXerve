//! Checks blob manifests, ids and `blob` frames against
//! `spec/vectors/blob.json` (see `spec/vectors/README.md`).
//!
//! `cargo test -p noxerve-runtime --test blob_vectors -- --ignored generate_vectors`
//! writes the file again from the current code.

use std::path::PathBuf;

use noxerve_runtime::blob::PIECE;
use noxerve_runtime::replication::blob::{CHUNK_SIZE, Manifest, chunk_hash};
use noxerve_runtime::wire::{self, BlobFrame, BlobMessage, Frame, PinNumber};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/blob.json")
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

/// The blob of a case: byte `i` is `(7 i + seed) mod 251`.
fn data(size: usize, seed: usize) -> Vec<u8> {
    (0..size).map(|i| ((7 * i + seed) % 251) as u8).collect()
}

/// (name, size, seed, chunk size)
const BLOBS: &[(&str, usize, usize, u32)] = &[
    ("empty", 0, 0, CHUNK_SIZE),
    ("one short chunk", 5, 1, CHUNK_SIZE),
    ("one full chunk of 1 KiB", 1024, 2, 1024),
    ("three chunks of 1 KiB, the last short", 3000, 3, 1024),
    (
        "two chunks of 1 MiB and a short one",
        (2 << 20) + 17,
        4,
        CHUNK_SIZE,
    ),
];

fn refused() -> Vec<(&'static str, Vec<u8>)> {
    let le = |size: u64, chunk: u32| {
        [size.to_le_bytes().to_vec(), chunk.to_le_bytes().to_vec()].concat()
    };
    vec![
        ("too short", vec![0; 11]),
        ("chunk size 0", le(0, 0)),
        ("chunk size above 1 MiB", le(0, CHUNK_SIZE + 1)),
        ("one hash missing", le(1, 1024)),
        ("one hash too many", [le(0, 1024), vec![0; 32]].concat()),
        ("a partial hash", [le(1, 1024), vec![0; 31]].concat()),
    ]
}

fn frames() -> Vec<(&'static str, Frame)> {
    let id = vec![0xb1; 32];
    let number = PinNumber {
        incarnation: 1_700_000_000_000,
        count: 3,
    };
    let blob = |message| {
        Frame::Blob(BlobFrame {
            name: "files".into(),
            message,
        })
    };
    vec![
        (
            "pin with a manifest",
            blob(BlobMessage::Pin {
                blob: id.clone(),
                manifest: Some(Manifest::split(&data(5, 1), CHUNK_SIZE).unwrap().0.encode()),
                holder: b"worker 7".to_vec(),
                number,
                sources: vec![7, 9, 12],
            }),
        ),
        (
            "pin without a manifest",
            blob(BlobMessage::Pin {
                blob: id.clone(),
                manifest: None,
                holder: b"record 1".to_vec(),
                number,
                sources: vec![9],
            }),
        ),
        (
            "unpin",
            blob(BlobMessage::Unpin {
                blob: id.clone(),
                holder: b"worker 7".to_vec(),
                number,
            }),
        ),
        (
            "pinned",
            blob(BlobMessage::Pinned {
                blob: id.clone(),
                holder: b"worker 7".to_vec(),
                number,
            }),
        ),
        (
            "unpinned",
            blob(BlobMessage::Unpinned {
                blob: id.clone(),
                holder: b"worker 7".to_vec(),
                number,
            }),
        ),
        (
            "get",
            blob(BlobMessage::Get {
                hash: id.clone(),
                request: 12,
            }),
        ),
        (
            "item, second piece",
            blob(BlobMessage::Item {
                hash: id.clone(),
                request: 12,
                offset: PIECE as u64,
                size: (PIECE + 3) as u64,
                data: vec![1, 2, 3],
            }),
        ),
        (
            "missing",
            blob(BlobMessage::Missing {
                hash: id,
                request: 12,
                sources: vec![3, 4],
            }),
        ),
    ]
}

fn manifests() -> Vec<Json> {
    BLOBS
        .iter()
        .map(|&(name, size, seed, chunk_size)| {
            let (m, _) = Manifest::split(&data(size, seed), chunk_size).unwrap();
            json!({
                "name": name,
                "size": size,
                "seed": seed,
                "chunk_size": chunk_size,
                "chunks": m.chunks().iter().map(|h| hex(h)).collect::<Vec<_>>(),
                "manifest": hex(&m.encode()),
                "id": m.id().to_string(),
            })
        })
        .collect()
}

fn generated() -> Json {
    json!({
        "about": "Blobs (docs/protocol.md, sections 7.7 and 9.5). `manifests`: the blob of each case is `size` bytes where byte i is (7 i + seed) mod 251, cut into chunks of `chunk_size`; `chunks` are the chunks' BLAKE3 hashes, `manifest` the manifest's bytes and `id` the blob id. `refused`: manifest bytes a reader must refuse. `frames`: `blob` frames and their CBOR encoding. `pieces`: how an item of `size` bytes is cut into `item` messages of at most `piece` bytes.",
        "manifests": manifests(),
        "refused": refused()
            .into_iter()
            .map(|(name, bytes)| json!({ "name": name, "manifest": hex(&bytes) }))
            .collect::<Vec<_>>(),
        "frames": frames()
            .into_iter()
            .map(|(name, f)| json!({ "name": name, "cbor": hex(&wire::encode(&f).unwrap()) }))
            .collect::<Vec<_>>(),
        "pieces": {
            "piece": PIECE,
            "size": 150_000,
            "offsets": (0..150_000).step_by(PIECE).collect::<Vec<_>>(),
        },
    })
}

#[test]
fn vectors_match() {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/blob.json");
    let file: Json = serde_json::from_str(&text).unwrap();
    assert_eq!(file, generated(), "regenerate spec/vectors/blob.json");

    // Check the file's cases from its own fields, as another
    // implementation would.
    for case in file["manifests"].as_array().unwrap() {
        let size = case["size"].as_u64().unwrap() as usize;
        let seed = case["seed"].as_u64().unwrap() as usize;
        let chunk_size = case["chunk_size"].as_u64().unwrap() as usize;
        let d = data(size, seed);
        let chunks: Vec<String> = d.chunks(chunk_size).map(|c| hex(&chunk_hash(c))).collect();
        assert_eq!(serde_json::to_value(&chunks).unwrap(), case["chunks"]);
        let m = Manifest::decode(&unhex(case["manifest"].as_str().unwrap())).unwrap();
        assert_eq!(m.size(), size as u64);
        assert_eq!(m.id().to_string(), case["id"].as_str().unwrap());
    }
    for case in file["refused"].as_array().unwrap() {
        let bytes = unhex(case["manifest"].as_str().unwrap());
        assert!(Manifest::decode(&bytes).is_err(), "{}", case["name"]);
    }
    for case in file["frames"].as_array().unwrap() {
        let bytes = unhex(case["cbor"].as_str().unwrap());
        let frame = wire::decode(&bytes).unwrap();
        assert_eq!(wire::encode(&frame).unwrap().as_ref(), bytes.as_slice());
    }
}

#[test]
#[ignore = "generates spec/vectors/blob.json"]
fn generate_vectors() {
    let text = serde_json::to_string_pretty(&generated()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
