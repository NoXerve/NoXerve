//! Checks `.nox` packing and manifests against `spec/vectors/pkg.json` (see
//! `docs/protocol.md`, section 8).
//!
//! Regenerate with:
//!
//! ```sh
//! cargo test -p noxerve-pkg --test vectors -- --ignored generate_vectors
//! ```

use std::io::Read;
use std::path::{Path, PathBuf};

use noxerve_pkg::{Manifest, inspect, pack};
use serde_json::{Value as Json, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/pkg.json")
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

fn load() -> Json {
    let text = std::fs::read_to_string(vectors_path()).expect("spec/vectors/pkg.json");
    serde_json::from_str(&text).expect("valid JSON")
}

/// Writes the vectors' input files into a fresh source directory.
fn source(files: &Json) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for file in files.as_array().unwrap() {
        let path = dir.path().join(file["path"].as_str().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, unhex(file["content"].as_str().unwrap())).unwrap();
    }
    dir
}

fn decompress(package: &Path) -> Vec<u8> {
    let mut tar = Vec::new();
    zstd::Decoder::new(std::fs::File::open(package).unwrap())
        .unwrap()
        .read_to_end(&mut tar)
        .unwrap();
    tar
}

#[test]
fn package_matches() {
    let vectors = load();
    let p = &vectors["package"];
    let src = source(&p["files"]);
    let out = tempfile::tempdir().unwrap();
    let package = pack(src.path(), out.path()).unwrap();
    assert_eq!(
        package.file_name().unwrap().to_str().unwrap(),
        p["file_name"].as_str().unwrap()
    );

    // The tar stream is fixed by the specification.
    let tar = decompress(&package);
    assert_eq!(tar.len() as u64, p["tar_size"].as_u64().unwrap());
    assert_eq!(
        blake3::hash(&tar).to_hex().as_str(),
        p["tar_blake3"].as_str().unwrap()
    );
    assert_eq!(hex(&tar[..512]), p["first_header"].as_str().unwrap());

    // The archive's digest also depends on the zstd encoder.
    let info = inspect(&package).unwrap();
    assert_eq!(info.digest, p["digest"].as_str().unwrap());
    let entries: Vec<&str> = p["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap())
        .collect();
    assert_eq!(info.files, entries);
}

#[test]
fn manifests_match() {
    for case in load()["manifests"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let parsed = Manifest::parse(case["text"].as_str().unwrap());
        match (parsed, case.get("parsed")) {
            (Ok(m), Some(expected)) => {
                assert_eq!(&serde_json::to_value(&m).unwrap(), expected, "{name}")
            }
            (Err(_), None) => {}
            (result, _) => panic!("{name}: got {result:?}"),
        }
    }
}

/// A component for `world` in the platform WIT plus a tiny service package.
fn component() -> Vec<u8> {
    const WIT: &str = r#"
package example:tiny@0.1.0;

interface echo {
    echo: func(text: string) -> string;
}

world service {
    include noxerve:platform/service-worker@0.1.0;
    export echo;
}
"#;
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit"))
        .unwrap();
    let pkg = resolve.push_str("tiny.wit", WIT).unwrap();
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
    wit_component::ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

/// Writes `spec/vectors/pkg.json` from the current code.
#[test]
#[ignore = "generates spec/vectors/pkg.json"]
fn generate_vectors() {
    let manifest = r#"[service]
id = "org.example.tiny"
name = "Tiny"
version = "0.1.0"
world = "example:tiny/service@0.1.0"

[interfaces]
exports = ["example:tiny/echo@0.1.0"]

[laws]
"example:tiny/echo@0.1.0#echo" = "read-only"
"#;
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("manifest.toml", manifest.as_bytes().to_vec()),
        ("service.wasm", component()),
        ("assets/b.txt", b"second\n".to_vec()),
        ("assets/a/z.txt", b"first\n".to_vec()),
        ("assets/empty", Vec::new()),
    ];
    let files_json: Vec<Json> = files
        .iter()
        .map(|(path, content)| json!({ "path": path, "content": hex(content) }))
        .collect();
    let files_json = Json::Array(files_json);
    let src = source(&files_json);
    let out = tempfile::tempdir().unwrap();
    let package = pack(src.path(), out.path()).unwrap();
    let tar = decompress(&package);
    let info = inspect(&package).unwrap();

    let base = "[service]\nid = \"org.example.x\"\nname = \"X\"\nversion = \"1.0.0\"\n";
    let api = "[interfaces]\nexports = [\"example:x/api@1.0.0\"]\n[laws]\n";
    let manifest_inputs: Vec<(&str, String)> = vec![
        ("minimal, with every default", base.to_string()),
        (
            "every table",
            format!(
                "{base}description = \"d\"\nworld = \"example:x/service@1.0.0\"\ncomponent = \"bin/x.wasm\"\n\
                 [interfaces]\nexports = [\"example:x/api@1.0.0\"]\nimports = [\"example:auth/verify@1.0.0\"]\n\
                 [state.visitors]\nkind = \"map\"\nkey = \"room-id\"\n[state.config]\nkind = \"register\"\n\
                 [needs]\nfeatures = [\"gpu\"]\nat-least = {{ ram-mb = 4096 }}\n\
                 [storage]\ndata = {{ size-mb = 256 }}\ncache = {{ size-mb = 512 }}\n\
                 [capabilities]\nnetwork = [\"api.example.com:443\"]\nprocess = true\nadmin = false\n\
                 [workers]\nmin = 2\nmax = 8\nreplicas = 5\n[limits]\nmemory-mb = 128\n\
                 [laws]\n\"example:x/api@1.0.0#get\" = \"read-only\"\n\
                 \"example:x/api@1.0.0#put\" = \"idempotent\"\n\
                 \"example:x/api@1.0.0#charge\" = {{ law = \"once\", effect-key = \"order-id\" }}\n\
                 \"example:x/api@1.0.0#[method]session.send\" = {{ law = \"once\" }}\n"
            ),
        ),
        ("unknown key", format!("{base}bogus = 1\n")),
        ("unknown table", format!("{base}[network]\nx = 1\n")),
        (
            "id with a space",
            "[service]\nid = \"a b\"\nname = \"X\"\nversion = \"1\"\n".into(),
        ),
        (
            "empty version",
            "[service]\nid = \"a\"\nname = \"X\"\nversion = \"\"\n".into(),
        ),
        (
            "version is not checked as semver",
            "[service]\nid = \"a\"\nname = \"X\"\nversion = \"banana\"\n".into(),
        ),
        (
            "component escapes",
            format!("{base}component = \"../x.wasm\"\n"),
        ),
        (
            "component absolute",
            format!("{base}component = \"/x.wasm\"\n"),
        ),
        (
            "interface without a package",
            format!("{base}[interfaces]\nexports = [\"api\"]\n"),
        ),
        (
            "interface without a version",
            format!("{base}[interfaces]\nexports = [\"example:x/api\"]\n"),
        ),
        (
            "platform interface listed",
            format!("{base}[interfaces]\nimports = [\"noxerve:platform/log@0.1.0\"]\n"),
        ),
        (
            "state name not kebab-case",
            format!("{base}[state.Rooms]\nkind = \"map\"\n"),
        ),
        (
            "unknown state kind",
            format!("{base}[state.rooms]\nkind = \"spreadsheet\"\n"),
        ),
        (
            "blob state",
            format!(
                "{base}[state]\nfiles = {{ kind = \"blob\", replicas = 3 }}\nmedia = {{ kind = \"blob\" }}\n"
            ),
        ),
        (
            "replicas on a map",
            format!("{base}[state.rooms]\nkind = \"map\"\nreplicas = 2\n"),
        ),
        (
            "zero blob replicas",
            format!("{base}[state.files]\nkind = \"blob\"\nreplicas = 0\n"),
        ),
        (
            "placement key on a blob",
            format!("{base}[state.files]\nkind = \"blob\"\nkey = \"room-id\"\n"),
        ),
        (
            "storage size 0",
            format!("{base}[storage]\ndata = {{ size-mb = 0 }}\n"),
        ),
        (
            "max below min",
            format!("{base}[workers]\nmin = 3\nmax = 2\n"),
        ),
        ("zero replicas", format!("{base}[workers]\nreplicas = 0\n")),
        (
            "per-node placement",
            format!("{base}[workers]\nplacement = \"per-node\"\n"),
        ),
        (
            "per-node placement with a max",
            format!("{base}[workers]\nplacement = \"per-node\"\nmax = 3\n"),
        ),
        (
            "unknown placement",
            format!("{base}[workers]\nplacement = \"everywhere\"\n"),
        ),
        (
            "unknown law",
            format!("{base}{api}\"example:x/api@1.0.0#get\" = \"safe\"\n"),
        ),
        (
            "law for an interface not exported",
            format!("{base}{api}\"example:y/api@1.0.0#get\" = \"once\"\n"),
        ),
        (
            "law not keyed interface#function",
            format!("{base}{api}\"api.get\" = \"once\"\n"),
        ),
        (
            "effect key on an idempotent function",
            format!(
                "{base}{api}\"example:x/api@1.0.0#put\" = {{ law = \"idempotent\", effect-key = \"id\" }}\n"
            ),
        ),
        (
            "unknown key in a law",
            format!("{base}{api}\"example:x/api@1.0.0#put\" = {{ law = \"once\", retries = 3 }}\n"),
        ),
    ];
    let manifests: Vec<Json> = manifest_inputs
        .iter()
        .map(|(name, text)| match Manifest::parse(text) {
            Ok(m) => {
                json!({ "name": name, "text": text, "parsed": serde_json::to_value(&m).unwrap() })
            }
            Err(_) => json!({ "name": name, "text": text }),
        })
        .collect();

    let out = json!({
        "about": "Packages (docs/protocol.md, section 8). Packing `files` (paths and hex contents) gives an uncompressed tar stream of `tar_size` bytes whose BLAKE3 hash is `tar_blake3`, and a .nox file whose BLAKE3 hash is `digest`. The tar stream is fixed by the specification; `digest` also depends on the zstd encoder (`zstd_library`). `manifests`: a case with `parsed` is valid and shows every field after defaults; a case without it is refused.",
        "package": {
            "files": files_json,
            "file_name": package.file_name().unwrap().to_str().unwrap(),
            "entries": info.files,
            "tar_size": tar.len(),
            "tar_blake3": blake3::hash(&tar).to_hex().as_str(),
            "first_header": hex(&tar[..512]),
            "zstd_level": 19,
            "zstd_library": "zstd 1.6.0 (zstd-sys 2.2.0+zstd.1.6.0)",
            "digest": info.digest,
        },
        "manifests": manifests,
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&out).unwrap() + "\n",
    )
    .unwrap();
}
