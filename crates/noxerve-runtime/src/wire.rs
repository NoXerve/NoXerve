//! The envelope: every frame that two runtimes, or a client and a worker,
//! exchange on a link.
//!
//! **Version 0, provisional.** This module is the only place that defines
//! these frames; docs/protocol.md (section 9) describes them. A written
//! specification with versioning and size limits will replace it.
//!
//! Every frame is one CBOR data item: a [`Frame`], in serde's externally
//! tagged form (`{"call": {...}}`). Each side sends [`Hello`] first. The
//! kinds of frame share one connection:
//!
//! | Frame | Purpose |
//! |---|---|
//! | [`Frame::Hello`] | who the sender is: protocol version, service, package digest, listen address |
//! | [`Frame::Membership`] | one membership message (`noxerve-membership`), between workers of one service |
//! | [`Frame::Call`] | calls `interface.function`, here or, with a key, on the worker placement picks |
//! | [`Frame::Invoke`] | invokes a callable |
//! | [`Frame::Reply`] | the answer to a call or an invocation |
//! | [`Frame::Release`] | gives back references to a callable that the receiver lent |
//! | [`Frame::State`] | replicates declared state between workers of one service |
//!
//! Callables travel as [`Desc`]riptors, in a table next to the value, as in
//! a NoxDataType payload: inside the value a callable is its index in that
//! table. Each side of a connection keeps an **export table** (callables it
//! lent on this connection, by export id) and an **import table**
//! (callables it borrowed on it), as in CapTP.

use std::collections::BTreeMap;

use bytes::Bytes;
use noxerve_datatype::Value;
use noxerve_placement::WorkerId;
use serde::{Deserialize, Serialize};

/// The version this runtime speaks, sent in [`Hello`].
pub const VERSION: u32 = 0;

/// The request name that lists a worker's functions.
pub const FUNCTIONS: &str = "functions";

/// One frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Frame {
    /// The first frame each way.
    Hello(Hello),
    /// A membership message, accepted only between workers of the same
    /// service and package.
    Membership(noxerve_membership::Message),
    /// A call.
    Call(Call),
    /// An invocation of a callable.
    Invoke(Invoke),
    /// The answer to a [`Call`] or an [`Invoke`].
    Reply(Reply),
    /// The sender drops `count` references to the receiver's export.
    Release(Release),
    /// Replication of one declared state object.
    State(StateFrame),
}

/// Who the sender is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Hello {
    /// The envelope version, [`VERSION`].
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
}

/// A call of `interface.function`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Call {
    /// Chosen by the caller, unique among its open requests on this
    /// connection; the reply carries it back.
    pub id: u64,
    /// `interface.function`, or [`FUNCTIONS`].
    pub function: String,
    /// The arguments, one value per parameter.
    #[serde(default)]
    pub args: Vec<Value>,
    /// The callables the arguments refer to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<Desc>,
    /// Route by placement: the receiver runs the call on the worker that
    /// placement ranks first for this key, forwarding it once if needed.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_bytes")]
    pub key: Option<Vec<u8>>,
    /// How long the caller waits, in milliseconds. The receiver gives up
    /// after that, and passes what is left on when it forwards.
    pub deadline_ms: u64,
    /// The caller marked the call safe to repeat: a forwarded call that
    /// fails is tried on the next worker placement ranks.
    #[serde(default, skip_serializing_if = "is_false")]
    pub idempotent: bool,
}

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

/// The answer to a [`Call`] or an [`Invoke`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Reply {
    /// The request's id.
    pub id: u64,
    /// The result, or why there is none.
    pub result: Result<Returned, Failure>,
}

/// A result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Returned {
    /// The value; `Null` for a function without a result.
    pub value: Value,
    /// The callables the value refers to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<Desc>,
}

/// How a callable travels: a descriptor in the table next to a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum Desc {
    /// A callable the sender lends: entry `export` of the sender's export
    /// table. Each time a sender sends an export, the receiver holds one
    /// more reference to it, which it gives back with [`Release`]. `owner`
    /// and `local-id` name the callable for people; they grant nothing.
    Lent {
        /// The sender's export id.
        export: u64,
        /// The worker that created the callable.
        owner: WorkerId,
        /// Its id there.
        local_id: u64,
    },
    /// A callable the receiver lent earlier: entry `export` of the
    /// receiver's own export table. Sending it back changes no count.
    Returned {
        /// The receiver's export id.
        export: u64,
    },
    /// A callable named by owner and local id, as kept in replicated state.
    /// Holders invoke it with [`Target::Named`] through a link to the owner;
    /// no table counts it.
    Named {
        /// The worker that created the callable.
        owner: WorkerId,
        /// Its id there.
        local_id: u64,
    },
}

/// Gives back references to an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Release {
    /// The receiver's export id.
    pub export: u64,
    /// How many references: the number of times the sender received it.
    pub count: u32,
}

/// Replication of the declared state object `name`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct StateFrame {
    /// The object's name, `[state.<name>]`.
    pub name: String,
    /// The message.
    pub message: StateMessage,
}

/// The messages of the state kinds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum StateMessage {
    /// `map`: entries to merge.
    MapDelta(Vec<MapEntry>),
    /// `map`: starts anti-entropy with the sender's digest.
    MapDigest(#[serde(with = "plain_bytes")] Vec<u8>),
    /// `map`: the entries the asker lacks, and the answerer's digest.
    MapRepair {
        /// Entries in the buckets that differ.
        delta: Vec<MapEntry>,
        /// The answerer's digest.
        #[serde(with = "plain_bytes")]
        digest: Vec<u8>,
    },
    /// `map`: a read from a worker outside the key's replica set.
    MapGet {
        /// Matches the answer.
        id: u64,
        /// The key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
    },
    /// `map`: the answer to [`StateMessage::MapGet`].
    MapGot {
        /// The request's id.
        id: u64,
        /// The entry, tombstones included, if the replica has one.
        entry: Option<MapEntry>,
    },
    /// `register`: a request from an operation to a replica.
    RegisterRequest {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The request.
        request: RegisterRequest,
    },
    /// `register`: a replica's reply.
    RegisterReply {
        /// The register's key.
        #[serde(with = "plain_bytes")]
        key: Vec<u8>,
        /// The reply.
        reply: RegisterReply,
    },
}

/// One `map` entry: key, tag (hybrid logical time and writer) and value,
/// or no value for a tombstone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct MapEntry {
    /// The key.
    #[serde(with = "plain_bytes")]
    pub key: Vec<u8>,
    /// The tag's physical time (milliseconds since the Unix epoch).
    pub physical: u64,
    /// The tag's logical counter.
    pub logical: u64,
    /// The tag's writer.
    pub writer: WorkerId,
    /// The value, a [`Stored`] value in CBOR; `None` for a tombstone.
    #[serde(default, with = "opt_bytes")]
    pub value: Option<Vec<u8>>,
}

/// A register tag: stamp, then writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterTag {
    /// The stamp's epoch.
    pub epoch: u64,
    /// The stamp's sequence.
    pub sequence: u64,
    /// The writer.
    pub writer: WorkerId,
}

/// A register request id: the operation number and attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RegisterId {
    /// The operation, numbered by its client.
    pub op: u64,
    /// Raised each time the operation is fenced and starts over.
    pub attempt: u32,
}

/// A request from a `register` operation to a replica.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum RegisterRequest {
    /// "What tag and value do you hold?"
    Query {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
    },
    /// "Hold this value unless you hold a newer one."
    Store {
        /// The request.
        id: RegisterId,
        /// The client's epoch.
        epoch: u64,
        /// The value's tag.
        tag: RegisterTag,
        /// The value (a [`Slot`] in CBOR); `None` writes back a register
        /// never written.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
    },
}

/// A replica's reply to a [`RegisterRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "kebab-case")]
pub enum RegisterReply {
    /// The tag and value the replica holds.
    Query {
        /// The request.
        id: RegisterId,
        /// Its tag.
        tag: RegisterTag,
        /// Its value, if it was ever written.
        #[serde(default, with = "opt_bytes")]
        value: Option<Vec<u8>>,
    },
    /// The replica holds that tag or a newer one.
    Stored {
        /// The request.
        id: RegisterId,
    },
    /// The request's epoch is older than the replica's.
    Fenced {
        /// The request.
        id: RegisterId,
        /// The replica's epoch.
        epoch: u64,
    },
}

/// A value as replicated state keeps it: the NoxDataType data and the
/// callables it refers to, by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Stored {
    /// The CBOR encoding of the value.
    #[serde(with = "plain_bytes")]
    pub data: Vec<u8>,
    /// The callables, as [`Desc::Named`] would name them: (owner, local id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<(WorkerId, u64)>,
}

/// What a register holds: a value, or nothing after a removal.
pub type Slot = Option<Stored>;

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct Failure {
    /// What kind of failure.
    pub kind: FailureKind,
    /// A message for people.
    pub message: String,
}

/// The kinds of [`Failure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// The function, callable or worker does not exist.
    NotFound,
    /// The worker cannot answer right now.
    Unavailable,
    /// The caller may not call it.
    Denied,
    /// The arguments do not fit the function, or the request is malformed.
    Invalid,
    /// The deadline passed.
    Timeout,
    /// The worker trapped or failed while running the call, or the
    /// function returned an error of the platform.
    Failed,
}

impl std::fmt::Display for FailureKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FailureKind::NotFound => "not found",
            FailureKind::Unavailable => "unavailable",
            FailureKind::Denied => "denied",
            FailureKind::Invalid => "invalid",
            FailureKind::Timeout => "timeout",
            FailureKind::Failed => "failed",
        })
    }
}

impl Failure {
    /// A failure of `kind`.
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Failure {
            kind,
            message: message.into(),
        }
    }

    /// Whether another worker may succeed where this one failed.
    pub fn is_retryable(&self) -> bool {
        matches!(self.kind, FailureKind::Unavailable | FailureKind::Timeout)
    }
}

/// Encodes a frame.
pub fn encode(frame: &Frame) -> Result<Bytes, Failure> {
    let mut out = Vec::new();
    ciborium::into_writer(frame, &mut out)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("cannot encode: {e}")))?;
    Ok(out.into())
}

/// Decodes a frame.
pub fn decode(frame: &[u8]) -> Result<Frame, Failure> {
    ciborium::from_reader(frame)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("malformed frame: {e}")))
}

/// Encodes a value for replicated state.
pub(crate) fn to_cbor<T: Serialize>(value: &T) -> Vec<u8> {
    let mut out = Vec::new();
    ciborium::into_writer(value, &mut out).expect("writing to a Vec cannot fail");
    out
}

/// Decodes a value of replicated state.
pub(crate) fn from_cbor<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, Failure> {
    ciborium::from_reader(bytes)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("malformed state: {e}")))
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A metadata map for membership: the service and the package digest.
pub(crate) fn member_meta(service: &str, digest: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("service".to_string(), service.to_string()),
        ("digest".to_string(), digest.to_string()),
    ])
}

/// `Vec<u8>` as a CBOR byte string.
mod plain_bytes {
    use serde::de::{Deserializer, Error, SeqAccess, Visitor};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        d.deserialize_byte_buf(BytesVisitor)
    }

    pub(super) struct BytesVisitor;

    impl<'de> Visitor<'de> for BytesVisitor {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a byte string")
        }

        fn visit_bytes<E: Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
            Ok(v.to_vec())
        }

        fn visit_byte_buf<E: Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
            Ok(v)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
            let mut out = Vec::new();
            while let Some(b) = seq.next_element::<u8>()? {
                out.push(b);
            }
            Ok(out)
        }
    }
}

/// `Option<Vec<u8>>` as null or a CBOR byte string.
mod opt_bytes {
    use serde::de::{Deserializer, Error, Visitor};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => s.serialize_bytes(b),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        d.deserialize_option(OptVisitor)
    }

    struct OptVisitor;

    impl<'de> Visitor<'de> for OptVisitor {
        type Value = Option<Vec<u8>>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("null or a byte string")
        }

        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_byte_buf(super::plain_bytes::BytesVisitor)
                .map(Some)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(frame: Frame) {
        assert_eq!(decode(&encode(&frame).unwrap()).unwrap(), frame);
    }

    #[test]
    fn frames_round_trip() {
        round_trip(Frame::Hello(Hello {
            version: VERSION,
            service: Some("org.example.a".into()),
            digest: Some("ab".into()),
            listen: Some("quic://127.0.0.1:1".into()),
        }));
        round_trip(Frame::Hello(Hello {
            version: VERSION,
            service: None,
            digest: None,
            listen: None,
        }));
        round_trip(Frame::Call(Call {
            id: 3,
            function: "greet.echo".into(),
            args: vec![
                Value::Text("hi".into()),
                Value::Callable(noxerve_datatype::CallableIndex(0)),
            ],
            callables: vec![Desc::Returned { export: 4 }],
            key: Some(b"k".to_vec()),
            deadline_ms: 10_000,
            idempotent: true,
        }));
        round_trip(Frame::Reply(Reply {
            id: 3,
            result: Ok(Returned {
                value: Value::Callable(noxerve_datatype::CallableIndex(0)),
                callables: vec![Desc::Lent {
                    export: 1,
                    owner: 9,
                    local_id: 2,
                }],
            }),
        }));
        round_trip(Frame::Reply(Reply {
            id: 4,
            result: Err(Failure::new(FailureKind::Timeout, "late")),
        }));
        round_trip(Frame::Invoke(Invoke {
            id: 5,
            target: Target::Named(7),
            args: Value::Null,
            callables: vec![Desc::Named {
                owner: 1,
                local_id: 2,
            }],
            deadline_ms: 1,
        }));
        round_trip(Frame::Release(Release {
            export: 1,
            count: 2,
        }));
        round_trip(Frame::State(StateFrame {
            name: "visitors".into(),
            message: StateMessage::MapRepair {
                delta: vec![MapEntry {
                    key: b"ada".to_vec(),
                    physical: 1,
                    logical: 0,
                    writer: 3,
                    value: None,
                }],
                digest: vec![0; 16],
            },
        }));
        round_trip(Frame::State(StateFrame {
            name: "config".into(),
            message: StateMessage::RegisterRequest {
                key: vec![],
                request: RegisterRequest::Store {
                    id: RegisterId { op: 1, attempt: 0 },
                    epoch: 2,
                    tag: RegisterTag {
                        epoch: 2,
                        sequence: 1,
                        writer: 3,
                    },
                    value: Some(vec![1, 2]),
                },
            },
        }));
        assert!(decode(b"\xff").is_err());
    }

    #[test]
    fn byte_strings_are_compact() {
        let frame = Frame::State(StateFrame {
            name: "m".into(),
            message: StateMessage::MapDigest(vec![0xab; 1024]),
        });
        // A byte string, not an array of integers.
        assert!(encode(&frame).unwrap().len() < 1100);
    }

    #[test]
    fn names_are_kebab_case() {
        let frame = Frame::Reply(Reply {
            id: 1,
            result: Ok(Returned {
                value: Value::Null,
                callables: vec![Desc::Lent {
                    export: 1,
                    owner: 2,
                    local_id: 3,
                }],
            }),
        });
        let bytes = encode(&frame).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for name in ["reply", "Ok", "lent", "local-id"] {
            assert!(text.contains(name), "{name} in {text:?}");
        }
    }
}
