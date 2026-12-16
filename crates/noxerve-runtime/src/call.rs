//! The call protocol: how a client calls a worker's functions over a link.
//!
//! **Provisional.** This is the smallest protocol that lets a tool call a
//! running worker. The NoXerve protocol specification will replace it; until
//! then, this module is the only place that defines it.
//!
//! Every frame on the connection is one CBOR map. The client sends
//! requests, and the worker answers each with one response carrying the
//! same `id`, in order:
//!
//! | Frame | Fields |
//! |---|---|
//! | request | `id` (unsigned integer), `function` (text), `args` (array of NoxDataType values) |
//! | response | `id`, then either `result` (a NoxDataType value) and `callables` (array of `{owner, local-id}`), or `error` (`{kind, message}`) |
//!
//! Values are encoded as in a NoxDataType payload. `function` is
//! `interface.function`, with the interface's short or full name, as
//! [`Worker::call`](crate::host::Worker::call) resolves it. A name without
//! a dot is a request to the runtime itself; the only one is `functions`,
//! whose result is the list of the worker's functions.
//!
//! The callables in a result stay valid while the connection is open; when
//! it closes, the worker releases them. Arguments cannot hold callables.

use bytes::Bytes;
use noxerve_datatype::Value;
use noxerve_net::{Connection, LinkError};
use serde::{Deserialize, Serialize};

use crate::host::CallableRef;

/// The request name that lists the worker's functions.
pub const FUNCTIONS: &str = "functions";

/// A request frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Chosen by the client; the response carries it back.
    pub id: u64,
    /// `interface.function`, or [`FUNCTIONS`].
    pub function: String,
    /// The arguments, one value per parameter.
    #[serde(default)]
    pub args: Vec<Value>,
}

/// A response frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// The request's id.
    pub id: u64,
    /// The result, if the call succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// The callables the result refers to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callables: Vec<CallableRef>,
    /// Why the call failed, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
}

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct Failure {
    /// What kind of failure.
    pub kind: FailureKind,
    /// A message for people.
    pub message: String,
}

/// The kinds of [`Failure`]. On the wire: `not-found`, `unavailable`,
/// `denied`, `invalid` or `failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// The function does not exist.
    NotFound,
    /// The worker cannot answer right now.
    Unavailable,
    /// The caller may not call it.
    Denied,
    /// The arguments do not fit the function, or the request is malformed.
    Invalid,
    /// The worker trapped or failed while running the call.
    Failed,
}

impl std::fmt::Display for FailureKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FailureKind::NotFound => "not found",
            FailureKind::Unavailable => "unavailable",
            FailureKind::Denied => "denied",
            FailureKind::Invalid => "invalid",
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
}

/// Encodes a frame.
pub fn encode<T: Serialize>(frame: &T) -> Result<Bytes, Failure> {
    let mut out = Vec::new();
    ciborium::into_writer(frame, &mut out)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("cannot encode: {e}")))?;
    Ok(out.into())
}

/// Decodes a frame.
pub fn decode<T: for<'de> Deserialize<'de>>(frame: &[u8]) -> Result<T, Failure> {
    ciborium::from_reader(frame)
        .map_err(|e| Failure::new(FailureKind::Invalid, format!("malformed frame: {e}")))
}

/// A result that a call returned.
#[derive(Clone, Debug, PartialEq)]
pub struct Returned {
    /// The value; its [`Value::Callable`] indices refer to `callables`.
    pub value: Value,
    /// The callables the value holds, valid while the connection is open.
    pub callables: Vec<CallableRef>,
}

/// What can go wrong for a client.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The link failed.
    #[error("link: {0}")]
    Link(#[from] LinkError),
    /// The worker closed the connection.
    #[error("the worker closed the connection")]
    Closed,
    /// The worker's answer does not follow the protocol.
    #[error("protocol: {0}")]
    Protocol(String),
    /// The call failed.
    #[error("{0}")]
    Failed(Failure),
}

/// The client side of a connection to a worker.
pub struct Client {
    conn: Box<dyn Connection>,
    next_id: u64,
}

impl Client {
    /// A client on an open connection.
    pub fn new(conn: Box<dyn Connection>) -> Self {
        Client { conn, next_id: 1 }
    }

    /// The connection, for its peer ID.
    pub fn connection(&self) -> &dyn Connection {
        &*self.conn
    }

    /// Calls `function` with `args` and waits for its result.
    pub async fn call(
        &mut self,
        function: &str,
        args: Vec<Value>,
    ) -> Result<Returned, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = Request {
            id,
            function: function.to_string(),
            args,
        };
        self.conn
            .send(encode(&request).map_err(ClientError::Failed)?)
            .await?;
        let frame = self.conn.recv().await?.ok_or(ClientError::Closed)?;
        let response: Response = decode(&frame).map_err(|f| ClientError::Protocol(f.message))?;
        if response.id != id {
            return Err(ClientError::Protocol(format!(
                "answer to request {} while waiting for {id}",
                response.id
            )));
        }
        match (response.result, response.error) {
            (_, Some(failure)) => Err(ClientError::Failed(failure)),
            (Some(value), None) => Ok(Returned {
                value,
                callables: response.callables,
            }),
            (None, None) => Err(ClientError::Protocol(
                "a response with neither result nor error".into(),
            )),
        }
    }

    /// The worker's functions, as `interface.function`.
    pub async fn functions(&mut self) -> Result<Vec<String>, ClientError> {
        let returned = self.call(FUNCTIONS, Vec::new()).await?;
        match returned.value {
            Value::List(items) => items
                .into_iter()
                .map(|v| match v {
                    Value::Text(name) => Ok(name),
                    other => Err(ClientError::Protocol(format!("not a name: {other:?}"))),
                })
                .collect(),
            other => Err(ClientError::Protocol(format!("not a list: {other:?}"))),
        }
    }

    /// Closes the connection. The worker releases the callables it
    /// returned on it.
    pub async fn close(self) {
        self.conn.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let request = Request {
            id: 3,
            function: "greet.echo".into(),
            args: vec![Value::Text("hi".into())],
        };
        assert_eq!(
            decode::<Request>(&encode(&request).unwrap()).unwrap(),
            request
        );

        let ok = Response {
            id: 3,
            result: Some(Value::Callable(noxerve_datatype::CallableIndex(0))),
            callables: vec![CallableRef {
                owner: 9,
                local_id: 1,
            }],
            error: None,
        };
        assert_eq!(decode::<Response>(&encode(&ok).unwrap()).unwrap(), ok);

        let failed = Response {
            id: 4,
            result: None,
            callables: vec![],
            error: Some(Failure::new(FailureKind::NotFound, "no `greet.nope`")),
        };
        assert_eq!(
            decode::<Response>(&encode(&failed).unwrap()).unwrap(),
            failed
        );
        assert!(decode::<Request>(b"\xff").is_err());
    }
}
