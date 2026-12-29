//! The frame that invokes a callable (protocol.md, section 9.4).

use noxerve_datatype::Value;
use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::Call;
use super::{Desc, Root, opt_bytes};

/// An invocation of a callable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Invoke {
    /// As in [`Call::id`].
    pub id: u64,
    /// Which callable.
    pub target: Target,
    /// The argument.
    pub args: Value,
    /// The callables the argument refers to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<Desc>,
    /// As in [`Call::deadline_ms`].
    pub deadline_ms: u64,
    /// As in [`Call::request`].
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_bytes")]
    pub request: Option<Vec<u8>>,
    /// As in [`Call::root`]: where the call tree began that the invocation
    /// belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<Root>,
    /// As in [`Call::mark`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<u64>,
    /// Whether the call that invokes it reads. The owner then runs only a
    /// callable minted in a call that reads, and refuses any other as
    /// `invalid`, with a message that starts `read-only`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads: bool,
}

/// The callable an [`Invoke`] names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    /// An entry of the receiver's export table on this connection.
    Export(u64),
    /// One of the receiving worker's own callables, by its local id, as
    /// named in replicated state. Only workers of the same service may
    /// invoke by name.
    Named(u64),
}
