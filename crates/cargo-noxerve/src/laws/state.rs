//! What a service shows of its state, which the checks of `idempotent`
//! functions compare after one run and after two.
//!
//! - every entry of every declared `map`, listed and read through the
//!   worker;
//! - every declared `register` at every key the checks can name, since a
//!   register lists no keys. Those are the keys of the maps and every text
//!   and byte string drawn as an argument, the keys a function is given;
//! - every file, directory and link of the worker's storage spaces, read
//!   through the host's own file-space layer ([`Local`]), each file by its
//!   size and BLAKE3 hash.
//!
//! A component changes state through the host in maps and registers
//! alone, which are all a store opens, and in its storage spaces, so these
//! are all the state there is to compare. When the host serves another
//! kind to components, the observer reads it too.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use noxerve_pkg::{Manifest, StateKind, Storage};
use noxerve_runtime::spaces::local::Local;
use noxerve_runtime::spaces::{Backend, Handle, Kind, Open};
use noxerve_runtime::{Failure, Value, Worker};

use super::Check;
use super::same::{Answer, Verdict, compare, show};

/// One thing the service shows, by where it is.
#[derive(Clone, Debug)]
pub(crate) enum Entry {
    /// A value of a map or a register.
    Value(Answer),
    /// A file, by its size and its BLAKE3 hash.
    File { size: u64, hash: [u8; 32] },
    /// A directory.
    Directory,
    /// A symbolic link, by its target.
    Link(String),
    /// Anything else a space holds.
    Other,
}

/// Everything the service shows, by where.
pub(crate) type State = BTreeMap<String, Entry>;

/// Compares two entries, either of which may be missing.
pub(crate) fn compare_entries(a: Option<&Entry>, b: Option<&Entry>) -> Verdict {
    match (a, b) {
        (None, None) => Verdict::Same,
        (Some(Entry::Value(a)), Some(Entry::Value(b))) => compare(a, b),
        (Some(Entry::File { size: s, hash: h }), Some(Entry::File { size: t, hash: g }))
            if s == t && h == g =>
        {
            Verdict::Same
        }
        (Some(Entry::Directory), Some(Entry::Directory))
        | (Some(Entry::Other), Some(Entry::Other)) => Verdict::Same,
        (Some(Entry::Link(a)), Some(Entry::Link(b))) if a == b => Verdict::Same,
        _ => Verdict::Differ,
    }
}

/// An entry as a refusal shows it.
pub(crate) fn show_entry(e: Option<&Entry>) -> String {
    match e {
        None => "nothing".into(),
        Some(Entry::Value(a)) => show(&a.value),
        Some(Entry::File { size, hash }) => format!(
            "a file of {size} bytes, BLAKE3 {}",
            &noxerve_pkg::signing::hex(hash)[..16]
        ),
        Some(Entry::Directory) => "a directory".into(),
        Some(Entry::Link(target)) => format!("a link to {target:?}"),
        Some(Entry::Other) => "an entry that is no file, directory or link".into(),
    }
}

/// Reads what the service shows of its state.
pub(crate) struct Observer {
    maps: Vec<String>,
    registers: Vec<String>,
    /// The storage spaces, as the host's file-space layer serves them, and
    /// the path each is mounted at.
    spaces: Option<(Local, Vec<&'static str>)>,
}

impl Observer {
    /// The observer of the state `manifest` declares, for a worker whose
    /// storage spaces are under `root`.
    pub(crate) fn new(manifest: &Manifest, root: &Path) -> std::io::Result<Self> {
        let mut o = Observer {
            maps: Vec::new(),
            registers: Vec::new(),
            spaces: None,
        };
        for (name, s) in &manifest.state {
            match s.kind {
                StateKind::Map => o.maps.push(name.clone()),
                StateKind::Register => o.registers.push(name.clone()),
                _ => {}
            }
        }
        let mut dirs = Vec::new();
        let mut paths = Vec::new();
        for (space, dir, path) in [
            (manifest.storage.data, "data", Storage::DATA),
            (manifest.storage.cache, "cache", Storage::CACHE),
        ] {
            if space.is_some() {
                dirs.push(root.join(dir));
                paths.push(path);
            }
        }
        if !dirs.is_empty() {
            o.spaces = Some((Local::new(&dirs)?, paths));
        }
        Ok(o)
    }

    /// The state now. `keys` are the keys a register is read at, besides
    /// those of the maps.
    pub(crate) async fn observe(
        &self,
        worker: &Worker,
        keys: &BTreeSet<Vec<u8>>,
    ) -> Result<State, Check> {
        let failed = |e: Failure| {
            Check::Unknown(format!(
                "the worker of the checks could not read its state: {e}"
            ))
        };
        let mut out = State::new();
        let mut named = keys.clone();
        for name in &self.maps {
            let store = worker.map(name).map_err(failed)?;
            let mut after: Option<Vec<u8>> = None;
            loop {
                let page = store
                    .keys(b"", after.as_deref(), 256)
                    .await
                    .map_err(failed)?;
                for key in page.keys {
                    if let Some(reply) = store.get(&key).await.map_err(failed)? {
                        out.insert(
                            format!("map `{name}` at key {}", show_key(&key)),
                            Entry::Value(answer(reply)),
                        );
                    }
                    named.insert(key);
                }
                match page.next {
                    Some(next) => after = Some(next),
                    None => break,
                }
            }
        }
        for name in &self.registers {
            let store = worker.register(name).map_err(failed)?;
            for key in &named {
                if let Some(reply) = store.get(key).await.map_err(failed)? {
                    out.insert(
                        format!("register `{name}` at key {}", show_key(key)),
                        Entry::Value(answer(reply)),
                    );
                }
            }
        }
        if let Some((local, paths)) = &self.spaces {
            for (i, path) in paths.iter().enumerate() {
                let read = local
                    .root(i)
                    .and_then(|root| {
                        let walked = walk(local, root, path, &mut out);
                        local.close(root);
                        walked
                    })
                    .map_err(|e| Check::Unknown(format!("the checks could not read {path}: {e}")));
                read?;
            }
        }
        Ok(out)
    }
}

fn answer(reply: noxerve_runtime::Reply) -> Answer {
    Answer {
        value: reply.value,
        callables: reply.callables.iter().map(|c| c.name()).collect(),
    }
}

fn show_key(key: &[u8]) -> String {
    match std::str::from_utf8(key) {
        Ok(text) => format!("{text:?}"),
        Err(_) => show(&Value::Bytes(key.to_vec())),
    }
}

/// Every entry under the directory `dir`, at `path`, into `out`.
fn walk(
    local: &Local,
    dir: Handle,
    path: &str,
    out: &mut State,
) -> noxerve_runtime::spaces::Result<()> {
    let mut entries = local.read_dir(dir)?;
    entries.retain(|e| e.name != "." && e.name != "..");
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for e in entries {
        let at = format!("{path}/{}", e.name);
        let entry = match e.kind {
            Kind::Directory => {
                let open = Open {
                    read: true,
                    directory: true,
                    ..Open::default()
                };
                let sub = local.open_at(dir, &e.name, false, open)?;
                let walked = walk(local, sub, &at, out);
                local.close(sub);
                walked?;
                Entry::Directory
            }
            Kind::File => {
                let open = Open {
                    read: true,
                    ..Open::default()
                };
                let file = local.open_at(dir, &e.name, false, open)?;
                let read = read_all(local, file);
                local.close(file);
                let (size, hash) = read?;
                Entry::File { size, hash }
            }
            Kind::Symlink => Entry::Link(local.readlink_at(dir, &e.name)?),
            Kind::Other => Entry::Other,
        };
        out.insert(format!("file {at}"), entry);
    }
    Ok(())
}

/// The size and the BLAKE3 hash of the open file `file`. A space is held
/// to its declared size, which bounds what this reads.
fn read_all(local: &Local, file: Handle) -> noxerve_runtime::spaces::Result<(u64, [u8; 32])> {
    let mut hasher = blake3::Hasher::new();
    let mut size = 0u64;
    loop {
        let chunk = local.read(file, size, 1 << 16)?;
        if chunk.is_empty() {
            break;
        }
        size += chunk.len() as u64;
        hasher.update(&chunk);
    }
    Ok((size, *hasher.finalize().as_bytes()))
}
