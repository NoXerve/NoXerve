//! The hello: who the sender of a link's first frame is (protocol.md,
//! sections 9.1 and 9.7).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::plain_bytes;
use crate::secret::Redacted;

/// Who the sender is. The side that opened the connection sends its hello
/// first; the other sends its own only once it has admitted that one.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Hello {
    /// The envelope version, [`VERSION`](super::VERSION).
    pub version: u32,
    /// The service the sending worker runs; `None` for a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The digest of the sending worker's package (hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The sending worker's listen address, its member address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    /// The sending worker's incarnation: names this start of its process
    /// (protocol.md, section 2.5). Absent for a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<u64>,
    /// The sender's admission credential (protocol.md, section 14.8),
    /// bound to its peer ID, so that a copy is refused from any other
    /// peer. Whoever receives the hello reads the credential's claims.
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "plain_bytes")]
    pub credential: Vec<u8>,
    /// The proof that the sender holds the group's shared secret, good on
    /// this connection only ([`SharedSecret`](crate::SharedSecret)): 32
    /// bytes, or empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "plain_bytes")]
    pub proof: Vec<u8>,
    /// Facts about the sender for people and programs, such as a name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub detail: BTreeMap<String, String>,
    /// What the sender opened the link to ask, if it opened it for one
    /// question: the link then carries that question and its answers, and
    /// serves the sender for nothing else. Absent for a link that serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asks: Option<Asks>,
}

/// The one question a link is opened for (protocol.md, section 9.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Asks {
    /// To be let into the group: `join`.
    Join,
    /// To hear once a start leaves: `watch-start`.
    Watch,
    /// A question that this version does not know, from a later one: read
    /// so that the hello is refused with a reason, and never sent.
    #[serde(other)]
    Unknown,
}

impl Hello {
    /// A client's hello at this envelope version, presenting nothing.
    pub fn client() -> Self {
        Hello {
            version: super::VERSION,
            service: None,
            digest: None,
            listen: None,
            incarnation: None,
            credential: Vec::new(),
            proof: Vec::new(),
            detail: BTreeMap::new(),
            asks: None,
        }
    }
}

/// Shows the credential and the proof by their length only.
impl std::fmt::Debug for Hello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hello")
            .field("version", &self.version)
            .field("service", &self.service)
            .field("digest", &self.digest)
            .field("listen", &self.listen)
            .field("incarnation", &self.incarnation)
            .field("credential", &Redacted(&self.credential))
            .field("proof", &Redacted(&self.proof))
            .field("detail", &self.detail)
            .field("asks", &self.asks)
            .finish()
    }
}
