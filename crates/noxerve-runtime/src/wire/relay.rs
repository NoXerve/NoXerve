//! The frames of relayed streams (protocol.md, section 9.8).

use serde::{Deserialize, Serialize};

use super::{is_false, plain_bytes};

/// Opens a relayed stream between two members that have no link of their
/// own. Sent by the member that opens it, and by each relay to the next
/// hop. Relays read these routing fields only; the stream's bytes are an
/// end-to-end TLS session that they cannot read or change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayOpen {
    /// Chosen by the sender, unique among the streams it opened on this
    /// connection.
    pub stream: u64,
    /// The peer ID of the member the stream ends at (32 bytes).
    #[serde(with = "plain_bytes")]
    pub to: Vec<u8>,
    /// The peer ID of the member that opened the stream (32 bytes). The end
    /// checks it against the peer ID the session proves.
    #[serde(with = "plain_bytes")]
    pub from: Vec<u8>,
    /// How many more relays the stream may pass through. A relay refuses
    /// a stream with 0, and passes it on with one less.
    pub hops: u8,
}

/// The answer to a [`RelayOpen`]: the stream is open from here to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayOpened {
    /// The id its opener chose.
    pub stream: u64,
    /// How many bytes of `data` the opener may send on the stream before
    /// the answerer grants more with [`RelayCredit`].
    pub credit: u64,
}

/// A hop that has not heard of an end of the stream yet holds the open
/// until its view holds it, and tells its sender so, once per stream. The
/// sender may then try its other candidates meanwhile. A relay that hears
/// it from its next hop passes it back, once per stream too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayHeld {
    /// The id its opener chose.
    pub stream: u64,
}

/// Why a relayed stream was not opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayRefused {
    /// The id its opener chose.
    pub stream: u64,
    /// Why.
    pub reason: RelayRefusal,
    /// A message for people.
    #[serde(default)]
    pub message: String,
}

/// Why a relay or the end refused a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelayRefusal {
    /// The stream may pass through no more relays.
    HopLimit,
    /// The receiver cannot reach `to`.
    Unreachable,
    /// The previous hop or `from` is not an admitted member of the
    /// receiver's group.
    Denied,
    /// The receiver passes on as many streams as it allows.
    Busy,
    /// The frame is malformed.
    Invalid,
}

impl std::fmt::Display for RelayRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RelayRefusal::HopLimit => "hop limit",
            RelayRefusal::Unreachable => "unreachable",
            RelayRefusal::Denied => "denied",
            RelayRefusal::Busy => "busy",
            RelayRefusal::Invalid => "invalid",
        })
    }
}

/// Bytes of a relayed stream, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayData {
    /// The id the stream's opener chose on this connection.
    pub stream: u64,
    /// Whether the sender opened the stream on this connection. Both sides
    /// of a connection open streams, so the id and this flag together
    /// name one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub opener: bool,
    /// The bytes.
    #[serde(with = "plain_bytes")]
    pub data: Vec<u8>,
}

/// Lets the receiver send `bytes` more bytes of `data` on a relayed
/// stream, on top of what it was granted before. Each side grants the
/// other on each connection a stream crosses; a sender never has more
/// bytes out than the receiver granted, and a receiver that gets more
/// closes the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayCredit {
    /// As in [`RelayData::stream`].
    pub stream: u64,
    /// As in [`RelayData::opener`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub opener: bool,
    /// How many more bytes.
    pub bytes: u64,
}

/// Ends a relayed stream. A relay passes it on to the other side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RelayClose {
    /// As in [`RelayData::stream`].
    pub stream: u64,
    /// As in [`RelayData::opener`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub opener: bool,
}
