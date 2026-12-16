//! The client side: how a tool calls a worker over a link.
//!
//! A client speaks the envelope of [`crate::wire`]: it sends a hello that
//! names no service, then calls and invocations, and waits for each reply
//! in turn. A worker answers any call; with a key, the call runs on the
//! worker that placement picks for that key, which may be another one.
//!
//! The callables in a result are lent to the client on this connection,
//! however many workers they came through. The client can invoke them or
//! pass them back in arguments while the connection is open; when it
//! closes, the worker gives them up.

use std::time::Duration;

use noxerve_datatype::Value;
use noxerve_net::{Connection, LinkError};

use crate::callables::CallableRef;
use crate::wire::{self, Call, Desc, Frame, Hello, Invoke, Reply, Target};
pub use crate::wire::{FUNCTIONS, Failure, FailureKind};

/// A callable that a worker lent to this client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lent {
    /// Its entry in the worker's export table on this connection.
    pub export: u64,
    /// Its name: the worker that created it, and its id there.
    pub name: CallableRef,
}

impl std::fmt::Display for Lent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.name.fmt(f)
    }
}

/// A result that a call returned.
#[derive(Clone, Debug, PartialEq)]
pub struct Returned {
    /// The value; its [`Value::Callable`] indices refer to `callables`.
    pub value: Value,
    /// The callables the value holds, valid while the connection is open.
    pub callables: Vec<Lent>,
}

/// How a call is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// Run the call on the worker placement picks for this key.
    pub key: Option<Vec<u8>>,
    /// The call is safe to repeat, so a failed forward may try another
    /// worker.
    pub idempotent: bool,
    /// How long to wait for the result.
    pub deadline: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            key: None,
            idempotent: false,
            deadline: crate::mesh::CALL_DEADLINE,
        }
    }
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
    /// No answer came in time.
    #[error("no answer within {0:?}")]
    Timeout(Duration),
}

/// The client side of a connection to a worker.
pub struct Client {
    conn: Box<dyn Connection>,
    next_id: u64,
    hello: Option<Hello>,
}

impl Client {
    /// A client on an open connection. Sends the hello.
    pub async fn new(conn: Box<dyn Connection>) -> Result<Self, ClientError> {
        let hello = Frame::Hello(Hello {
            version: wire::VERSION,
            service: None,
            digest: None,
            listen: None,
        });
        conn.send(wire::encode(&hello).map_err(ClientError::Failed)?)
            .await?;
        Ok(Client {
            conn,
            next_id: 1,
            hello: None,
        })
    }

    /// The connection, for its peer ID.
    pub fn connection(&self) -> &dyn Connection {
        &*self.conn
    }

    /// The service the worker said it runs, once it has answered.
    pub fn service(&self) -> Option<&str> {
        self.hello.as_ref().and_then(|h| h.service.as_deref())
    }

    /// Calls `function` with `args` and waits for its result.
    pub async fn call(
        &mut self,
        function: &str,
        args: Vec<Value>,
    ) -> Result<Returned, ClientError> {
        self.call_with(function, args, &[], &Options::default())
            .await
    }

    /// Calls `function` with `args`, whose [`Value::Callable`] indices refer
    /// to `callables` (callables this connection was lent), as `options`
    /// say.
    pub async fn call_with(
        &mut self,
        function: &str,
        args: Vec<Value>,
        callables: &[Lent],
        options: &Options,
    ) -> Result<Returned, ClientError> {
        let id = self.next();
        let frame = Frame::Call(Call {
            id,
            function: function.to_string(),
            args,
            callables: returned(callables),
            key: options.key.clone(),
            deadline_ms: millis(options.deadline),
            idempotent: options.idempotent,
        });
        self.request(id, &frame, options.deadline).await
    }

    /// Invokes a callable this connection was lent, with `args`.
    pub async fn invoke(
        &mut self,
        callable: &Lent,
        args: Value,
        callables: &[Lent],
        deadline: Duration,
    ) -> Result<Returned, ClientError> {
        let id = self.next();
        let frame = Frame::Invoke(Invoke {
            id,
            target: Target::Export(callable.export),
            args,
            callables: returned(callables),
            deadline_ms: millis(deadline),
        });
        self.request(id, &frame, deadline).await
    }

    fn next(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn request(
        &mut self,
        id: u64,
        frame: &Frame,
        deadline: Duration,
    ) -> Result<Returned, ClientError> {
        self.conn
            .send(wire::encode(frame).map_err(ClientError::Failed)?)
            .await?;
        // The worker may take the whole deadline; allow for the trip.
        let wait = deadline + Duration::from_secs(2);
        match tokio::time::timeout(wait, self.answer(id)).await {
            Ok(answer) => answer,
            Err(_) => Err(ClientError::Timeout(wait)),
        }
    }

    async fn answer(&mut self, id: u64) -> Result<Returned, ClientError> {
        loop {
            let bytes = self.conn.recv().await?.ok_or(ClientError::Closed)?;
            let frame = wire::decode(&bytes).map_err(|f| ClientError::Protocol(f.message))?;
            match frame {
                Frame::Hello(hello) => {
                    if hello.version != wire::VERSION {
                        return Err(ClientError::Protocol(format!(
                            "the worker speaks envelope version {}, not {}",
                            hello.version,
                            wire::VERSION
                        )));
                    }
                    self.hello = Some(hello);
                }
                Frame::Reply(Reply { id: got, result }) if got == id => {
                    let returned = result.map_err(ClientError::Failed)?;
                    let callables = returned
                        .callables
                        .iter()
                        .map(|d| match *d {
                            Desc::Lent {
                                export,
                                owner,
                                local_id,
                            } => Ok(Lent {
                                export,
                                name: CallableRef { owner, local_id },
                            }),
                            other => Err(ClientError::Protocol(format!(
                                "a client cannot hold {other:?}"
                            ))),
                        })
                        .collect::<Result<_, _>>()?;
                    return Ok(Returned {
                        value: returned.value,
                        callables,
                    });
                }
                // Late replies to earlier requests, and frames a client
                // does not use.
                _ => {}
            }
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

    /// Closes the connection. The worker gives up the callables and
    /// sessions it lent on it.
    pub async fn close(self) {
        self.conn.close().await;
    }
}

fn returned(callables: &[Lent]) -> Vec<Desc> {
    callables
        .iter()
        .map(|c| Desc::Returned { export: c.export })
        .collect()
}

fn millis(d: Duration) -> u64 {
    d.as_millis().try_into().unwrap_or(u64::MAX)
}
