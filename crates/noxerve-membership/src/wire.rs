//! Messages between members, and their encoding.
//!
//! **The wire format is provisional.** It is the serde form of these types
//! encoded as CBOR (RFC 8949), which is enough to test the protocol end to
//! end. A written protocol specification, with version negotiation and size
//! limits, will replace it before workers of different versions must talk.

use noxerve_placement::WorkerId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A member's metadata: small key-value pairs that travel with every
/// [`Update`] about it, such as the service it runs or its node's site.
/// Keep it small: it is copied into gossip.
pub type Meta = BTreeMap<String, String>;

/// The [`Meta`] key under which a member announces its node's site, as set
/// in the node profile. Membership probes mostly within a site and learns
/// probe timeouts per site; see [`Config::site_aware`](crate::Config).
pub const SITE_KEY: &str = "site";

/// What one member believes about another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Status {
    /// Answering probes, as far as anyone knows.
    Alive,
    /// A probe failed. The member stays in the view until the suspicion
    /// times out or the member refutes it.
    Suspect,
    /// Declared failed. Only a higher incarnation brings it back.
    Dead,
    /// Left on purpose. Only a higher incarnation brings it back.
    Left,
}

impl Status {
    /// Whether a member with this status belongs to the view. Suspected
    /// members do: a suspicion is not a verdict, and dropping them at once
    /// would move placement on every lost packet.
    pub fn in_view(self) -> bool {
        matches!(self, Status::Alive | Status::Suspect)
    }

    /// Precedence between updates with the same incarnation number.
    pub(crate) fn rank(self) -> u8 {
        match self {
            Status::Alive => 0,
            Status::Suspect => 1,
            Status::Dead => 2,
            Status::Left => 3,
        }
    }
}

/// One fact about one member, as spread by gossip.
///
/// An update with a higher `incarnation` always wins. With equal
/// incarnations, `Left` beats `Dead`, which beats `Suspect`, which beats
/// `Alive`. Only the member itself raises its incarnation, to refute a
/// suspicion or to announce new metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    /// The member the update is about.
    pub id: WorkerId,
    /// The member's incarnation number.
    pub incarnation: u64,
    /// Its status.
    pub status: Status,
    /// Its link address.
    pub addr: String,
    /// Its metadata.
    pub meta: Meta,
    /// For a suspicion: the member whose probe failed. Suspicions of the
    /// same incarnation by different accusers confirm each other and
    /// shorten the suspicion timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuser: Option<WorkerId>,
}

/// A membership message. Gossip rides on the probe messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Message {
    /// A direct probe. `target` is the member the sender means to reach;
    /// any other receiver ignores it (the address was stale).
    Ping {
        /// Matches the answer to the probe.
        seq: u64,
        /// The intended receiver.
        target: WorkerId,
        /// The sender's view digest.
        digest: u64,
        /// Piggybacked updates.
        gossip: Vec<Update>,
    },
    /// Asks the receiver to probe `target` and to forward the answer.
    PingReq {
        /// The requester's probe number, returned in the forwarded ack.
        seq: u64,
        /// The member to probe.
        target: WorkerId,
        /// Where to reach it.
        target_addr: String,
        /// If set, the receiver sends a [`Message::Nack`] when the target
        /// has not answered this many milliseconds after the request
        /// arrived. The requester picks it so that the nack reaches it
        /// within its own probe window.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nack_after_ms: Option<u32>,
        /// Piggybacked updates.
        gossip: Vec<Update>,
    },
    /// A helper asked by a `PingReq` got no ack from the target in the
    /// time the requester asked for. A requester that expects nacks and does not get
    /// them learns that its own links or processing are slow (Lifeguard's
    /// local health awareness).
    Nack {
        /// The requester's probe number, from the `PingReq`.
        seq: u64,
    },
    /// The answer to a `Ping`, or a forwarded answer to a `PingReq`.
    Ack {
        /// The `seq` of the probe being answered.
        seq: u64,
        /// The sender's view digest.
        digest: u64,
        /// Piggybacked updates.
        gossip: Vec<Update>,
    },
    /// A newcomer asks any member to let it in. `member` is the newcomer's
    /// own record.
    Join {
        /// The newcomer.
        member: Update,
    },
    /// A full exchange of member lists: the answer to a `Join`, and the
    /// periodic anti-entropy exchange that repairs lost gossip.
    Sync {
        /// Everything the sender knows, itself included.
        members: Vec<Update>,
        /// Whether the receiver should answer with its own list.
        reply: bool,
    },
    /// Updates pushed without a probe, such as a leave announcement.
    Gossip {
        /// The updates.
        gossip: Vec<Update>,
    },
}

impl Message {
    /// A short name for the kind of message, for statistics and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            Message::Ping { .. } => "ping",
            Message::PingReq { .. } => "ping-req",
            Message::Ack { .. } => "ack",
            Message::Nack { .. } => "nack",
            Message::Join { .. } => "join",
            Message::Sync { .. } => "sync",
            Message::Gossip { .. } => "gossip",
        }
    }
}

/// A message could not be decoded.
#[derive(Debug, thiserror::Error)]
#[error("cannot decode membership message: {0}")]
pub struct DecodeError(String);

/// Encodes a message as CBOR. The format is provisional (see the module
/// documentation).
pub fn encode(message: &Message) -> Vec<u8> {
    let mut bytes = Vec::new();
    ciborium::into_writer(message, &mut bytes)
        .expect("these types always serialize, and writing to a Vec cannot fail");
    bytes
}

/// Decodes a message encoded by [`encode`].
pub fn decode(bytes: &[u8]) -> Result<Message, DecodeError> {
    ciborium::from_reader(bytes).map_err(|e| DecodeError(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_roundtrips() {
        let update = Update {
            id: 7,
            incarnation: 3,
            status: Status::Suspect,
            addr: "quic://10.0.0.7:43100".into(),
            meta: [("site".to_string(), "home".to_string())].into(),
            accuser: Some(9),
        };
        let messages = [
            Message::Ping {
                seq: 1,
                target: 7,
                digest: 0xfeed,
                gossip: vec![update.clone()],
            },
            Message::PingReq {
                seq: 2,
                target: 7,
                target_addr: update.addr.clone(),
                nack_after_ms: Some(250),
                gossip: vec![],
            },
            Message::Nack { seq: 2 },
            Message::Ack {
                seq: u64::MAX,
                digest: 1,
                gossip: vec![update.clone()],
            },
            Message::Join {
                member: update.clone(),
            },
            Message::Sync {
                members: vec![update.clone(), update.clone()],
                reply: true,
            },
            Message::Gossip {
                gossip: vec![Update {
                    accuser: None,
                    ..update
                }],
            },
        ];
        for m in messages {
            assert_eq!(decode(&encode(&m)).unwrap(), m);
        }
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(decode(&[0xff, 0x00, 0x13]).is_err());
        assert!(decode(&[]).is_err());
    }
}
