//! What a service sees of files: fixed folders, each only when its
//! manifest declares it, given to it as WASI preopens with these names.
//!
//! | Folder | Declared by | Kept |
//! |---|---|---|
//! | `/data` | `[storage] data` | across restarts and updates of this worker, on this node |
//! | `/cache` | `[storage] cache` | until the node needs the room |
//! | `/tmp` | `[storage] tmp` (planned) | for one start of the worker: emptied at each start |
//! | `/assets` | the package's `assets/` folder | read-only, for this version of the package |
//! | `/spaces/<name>` | a named space (planned) | as `/data` |
//!
//! A service never names any other path: not the node's, not its own
//! folders on the node, not another worker's. The host backs each folder
//! with one of the worker's folders (`Worker::backing`, on the node's
//! side).

use crate::{Class, Error, space_name};

/// `/data`: the worker's own, kept across restarts and updates on this
/// node.
pub const DATA: &str = "/data";
/// `/cache`: the worker's own, emptied whenever the node needs the room.
pub const CACHE: &str = "/cache";
/// `/tmp`: the worker's own, emptied at every start.
pub const TMP: &str = "/tmp";
/// `/assets`: the package's assets, read-only.
pub const ASSETS: &str = "/assets";
/// `/spaces`: the folder of the named spaces.
pub const SPACES: &str = "/spaces";

/// One folder a service may see.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum View<'a> {
    /// `/data`.
    Data,
    /// `/cache`.
    Cache,
    /// `/tmp`.
    Tmp,
    /// `/assets`.
    Assets,
    /// `/spaces/<name>`.
    Space(&'a str),
}

impl View<'_> {
    /// The name the service sees it by, such as `/data` or
    /// `/spaces/photos`.
    pub fn path(&self) -> Result<String, Error> {
        Ok(match self {
            View::Data => DATA.into(),
            View::Cache => CACHE.into(),
            View::Tmp => TMP.into(),
            View::Assets => ASSETS.into(),
            View::Space(name) => format!("{SPACES}/{}", space_name(name)?),
        })
    }

    /// Whether the service may write in it: in every folder but
    /// `/assets`.
    pub fn writable(&self) -> bool {
        !matches!(self, View::Assets)
    }

    /// The class of the node's tree that backs it.
    pub fn class(&self) -> Class {
        match self {
            View::Data | View::Assets | View::Space(_) => Class::State,
            View::Cache | View::Tmp => Class::Cache,
        }
    }
}
