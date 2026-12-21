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
/// [`Update`] about it, such as the service it runs or its node's cluster.
/// Keep it small: it is copied into gossip.
pub type Meta = BTreeMap<String, String>;

/// The [`Meta`] key under which a member announces its node's cluster, as set
/// in the node profile. Membership probes mostly within a cluster and learns
/// round trips per cluster, in rounds; see [`Config::cluster_aware`](crate::Config).
pub const CLUSTER_KEY: &str = "site";

/// The [`Meta`] key under which a member may name its start, which changes
/// only when it starts again. A raise with the same address and the same
/// entry, or none on either side, is of the same start; other metadata may
/// change with any raise.
pub const START_KEY: &str = "start";

/// What one member believes about another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Status {
    /// Answering probes, as far as anyone knows.
    Alive,
    /// The member missed a probe. It stays in the view until it is
    /// declared dead or refutes the suspicion.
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
    /// For a suspicion: the member whose probe the suspect missed.
    /// Suspicions of the same incarnation by different accusers confirm
    /// each other, and lower the progress a verdict waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuser: Option<WorkerId>,
}

/// A membership message. Gossip rides on the probe messages.
///
/// Every message carries the sender's **heartbeat**: the number of rounds
/// its membership loop has run. A sender raises it by one every round, so
/// a receiver that hears a larger heartbeat than before from a member
/// knows that the member made progress since. A heartbeat is a count, not
/// a time: no receiver compares it with its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Message {
    /// A direct probe. `target` is the member the sender means to reach;
    /// any other receiver ignores it (the address was stale).
    Ping {
        /// The sender's heartbeat.
        heartbeat: u64,
        /// Matches the answer to the probe.
        seq: u64,
        /// The intended receiver.
        target: WorkerId,
        /// The sender's view digest.
        digest: u64,
        /// Piggybacked updates.
        gossip: Vec<Update>,
    },
    /// Asks the receiver to probe `target` and to forward the answer. The
    /// receiver answers with a [`Message::Nack`] once a full round of its
    /// own has passed without an answer from the target.
    PingReq {
        /// The sender's heartbeat.
        heartbeat: u64,
        /// The requester's probe number, returned in the forwarded ack.
        seq: u64,
        /// The member to probe.
        target: WorkerId,
        /// Where to reach it.
        target_addr: String,
        /// Piggybacked updates.
        gossip: Vec<Update>,
    },
    /// A helper asked by a `PingReq` got no ack from the target within a
    /// full round of its own. The nack is a control of the rank probe: the
    /// target misses the probe only when enough helpers answered and it
    /// did not.
    Nack {
        /// The sender's heartbeat.
        heartbeat: u64,
        /// The requester's probe number, from the `PingReq`.
        seq: u64,
    },
    /// The answer to a `Ping`, or a forwarded answer to a `PingReq`.
    Ack {
        /// The sender's heartbeat.
        heartbeat: u64,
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
        /// The sender's heartbeat.
        heartbeat: u64,
        /// The newcomer.
        member: Update,
    },
    /// A full exchange of member lists: the answer to a `Join`, and the
    /// periodic anti-entropy exchange that repairs lost gossip.
    Sync {
        /// The sender's heartbeat.
        heartbeat: u64,
        /// Everything the sender knows, itself included.
        members: Vec<Update>,
        /// Whether the receiver should answer with its own list.
        reply: bool,
    },
    /// Updates pushed without a probe, such as a leave announcement or an
    /// accusation sent to a suspect's observers.
    Gossip {
        /// The sender's heartbeat.
        heartbeat: u64,
        /// The updates.
        gossip: Vec<Update>,
    },
}

impl Message {
    /// The sender's heartbeat.
    pub fn heartbeat(&self) -> u64 {
        match self {
            Message::Ping { heartbeat, .. }
            | Message::PingReq { heartbeat, .. }
            | Message::Nack { heartbeat, .. }
            | Message::Ack { heartbeat, .. }
            | Message::Join { heartbeat, .. }
            | Message::Sync { heartbeat, .. }
            | Message::Gossip { heartbeat, .. } => *heartbeat,
        }
    }

    /// Sets the sender's heartbeat.
    pub fn set_heartbeat(&mut self, value: u64) {
        match self {
            Message::Ping { heartbeat, .. }
            | Message::PingReq { heartbeat, .. }
            | Message::Nack { heartbeat, .. }
            | Message::Ack { heartbeat, .. }
            | Message::Join { heartbeat, .. }
            | Message::Sync { heartbeat, .. }
            | Message::Gossip { heartbeat, .. } => *heartbeat = value,
        }
    }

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
                heartbeat: 40,
                seq: 1,
                target: 7,
                digest: 0xfeed,
                gossip: vec![update.clone()],
            },
            Message::PingReq {
                heartbeat: 41,
                seq: 2,
                target: 7,
                target_addr: update.addr.clone(),
                gossip: vec![],
            },
            Message::Nack {
                heartbeat: 0,
                seq: 2,
            },
            Message::Ack {
                heartbeat: u64::MAX,
                seq: u64::MAX,
                digest: 1,
                gossip: vec![update.clone()],
            },
            Message::Join {
                heartbeat: 1,
                member: update.clone(),
            },
            Message::Sync {
                heartbeat: 2,
                members: vec![update.clone(), update.clone()],
                reply: true,
            },
            Message::Gossip {
                heartbeat: 3,
                gossip: vec![Update {
                    accuser: None,
                    ..update
                }],
            },
        ];
        for mut m in messages {
            assert_eq!(decode(&encode(&m)).unwrap(), m);
            m.set_heartbeat(77);
            assert_eq!(m.heartbeat(), 77);
            assert_eq!(decode(&encode(&m)).unwrap(), m);
        }
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(decode(&[0xff, 0x00, 0x13]).is_err());
        assert!(decode(&[]).is_err());
    }
}
