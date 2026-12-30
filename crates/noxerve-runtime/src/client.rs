//! The client side: how a program that is not a worker calls one, such as
//! a shell, or the client of a service manager.
//!
//! A client connects to any worker of a service over a link
//! ([`Client::connect`]). It speaks the envelope of [`crate::wire`]: it
//! sends a hello that names no service, with the credential, the proof of
//! a shared secret and the detail the worker's admission decision may ask
//! for, then calls and invocations, and waits for each reply in turn. The
//! worker answers with its own hello only once it has admitted the
//! client's, or refuses it with a reason. A client that holds a shared
//! secret or names the service it expects ([`Connect::service`]) waits
//! for that answer before it is connected, and goes on only if the worker
//! proves the secret in turn and names that service. Any other client is
//! connected once its hello is sent, and learns the answer when it asks
//! for it with [`Client::admitted`], or else from its first call. A
//! worker answers any call; with a key, the call runs on the worker
//! responsible for that key, which may be another one, and with
//! [`Options::any`] on the worker the connected one chooses by load.
//!
//! ```no_run
//! use noxerve_runtime::Value;
//! use noxerve_runtime::client::{Client, Connect};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let mut client = Client::connect("quic://192.168.1.10:43100", &Connect::default()).await?;
//! // Optional, to learn a refusal before the first call. The wait ends on
//! // the worker's answer or the end of the link; a deadline is the
//! // caller's own.
//! client.admitted().await?;
//! let greeter = client.call("greet.greeter", vec![]).await?;
//! let greeting = client
//!     .invoke(&greeter.callables[0], Value::Null, &[], std::time::Duration::from_secs(5))
//!     .await?;
//! println!("{:?}", greeting.value);
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! A session that a worker's function returns (a resource handle of its
//! interface) is written `session:<n>` and stays valid on this connection.
//!
//! The callables in a result are lent to the client on this connection,
//! however many workers they came through. The client can invoke them or
//! pass them back in arguments while the connection is open; when it
//! closes, the worker gives them up.
//!
//! A client on the worker's node, connected over a Unix socket, can also
//! have a hold that the worker lends ([`Client::hold`], see
//! [`crate::lend`]).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use noxerve_datatype::Value;
use noxerve_net::{Connection, LinkAddr, LinkError, PeerId, PeerKey};

use crate::callables::CallableRef;
use crate::secret::{Redacted, SharedSecret, Side};
use crate::wire::{self, Call, Desc, Frame, Hello, Invoke, LocalHold, Reply, Target};
pub use crate::wire::{
    FUNCTIONS, Failure, FailureKind, HoldCertificate, HoldHolder, HoldKey, HoldRefusal, HoldSeal,
    HoldToken, LocalHoldAnswer, LocalHoldEvent, LocalHoldNews, LocalHoldOp, LocalHolder,
    RefusedReason,
};
use crate::worker::Detail;

/// How a client connects. `Debug` shows the credential by its length
/// only. Built from [`Connect::new`] and its `with_` methods, so that a
/// later field breaks no program.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct Connect {
    /// Only connect to the worker with this peer ID. Without it, whoever
    /// answers at the address receives the client's hello.
    pub peer: Option<PeerId>,
    /// The client's peer key. Without one, each connection gets a new key.
    pub key: Option<Arc<PeerKey>>,
    /// The admission credential the client presents (docs/protocol.md,
    /// section 14.8), bound to its peer ID. The worker checks it for the
    /// action `connect` of its service.
    pub credential: Vec<u8>,
    /// A secret the worker admits by, which lets the client in only if it
    /// grants `connect`. The client proves it holds it, and the worker
    /// must prove it in turn. That proves only that the worker holds the
    /// secret, so a client that must know which worker answers names its
    /// [`peer`](Self::peer), or at least its [`service`](Self::service).
    pub secret: Option<SharedSecret>,
    /// The service the client expects the worker to run. With it, the
    /// client waits for the worker's hello and goes on only if it names
    /// that service.
    pub service: Option<String>,
    /// Facts about the client, for the worker's admission decision.
    pub detail: Detail,
}

impl Connect {
    /// No options, so a new key for each connection, and no credential,
    /// secret, service or detail.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets [`peer`](Self::peer).
    pub fn with_peer(mut self, peer: PeerId) -> Self {
        self.peer = Some(peer);
        self
    }

    /// Sets [`key`](Self::key).
    pub fn with_key(mut self, key: Arc<PeerKey>) -> Self {
        self.key = Some(key);
        self
    }

    /// Sets [`credential`](Self::credential).
    pub fn with_credential(mut self, credential: impl Into<Vec<u8>>) -> Self {
        self.credential = credential.into();
        self
    }

    /// Sets [`secret`](Self::secret).
    pub fn with_secret(mut self, secret: SharedSecret) -> Self {
        self.secret = Some(secret);
        self
    }

    /// Sets [`service`](Self::service).
    pub fn with_service(mut self, service: impl Into<String>) -> Self {
        self.service = Some(service.into());
        self
    }

    /// Sets [`detail`](Self::detail).
    pub fn with_detail(mut self, detail: Detail) -> Self {
        self.detail = detail;
        self
    }
}

impl std::fmt::Debug for Connect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connect")
            .field("peer", &self.peer)
            .field("key", &self.key)
            .field("credential", &Redacted(&self.credential))
            .field("secret", &self.secret)
            .field("service", &self.service)
            .field("detail", &self.detail)
            .finish()
    }
}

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
    /// A hint that the call is safe to repeat, sent as the call frame's
    /// `idempotent` flag. It never decides a retry: the worker tries
    /// another worker only when the function's own law allows it.
    pub idempotent: bool,
    /// Without a key: any worker of the service will do, so the worker
    /// this client is connected to may run the call on another one, which
    /// it chooses by load. Without this, a call without a key runs on the
    /// connected worker.
    pub any: bool,
    /// How long to wait for the result.
    pub deadline: Duration,
    /// The call's request id: give the same one when sending the same
    /// call again, so that the worker's routing repeats its choices for
    /// it. Without one, the worker gives the call an id of its own.
    pub request: Option<[u8; 16]>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            key: None,
            idempotent: false,
            any: false,
            deadline: crate::mesh::CALL_DEADLINE,
            request: None,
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
    /// The address cannot be used.
    #[error("{0}")]
    Address(String),
    /// The options cannot be used.
    #[error("{0}")]
    Invalid(String),
    /// The worker refused this client.
    #[error("refused ({reason}): {message}")]
    Refused {
        /// Why.
        reason: RefusedReason,
        /// The worker's message.
        message: String,
    },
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
    /// The worker's refusal of this client, once read. It answers
    /// everything the client asks from then on.
    refused: Option<(RefusedReason, String)>,
    events: VecDeque<LocalHoldEvent>,
    /// The caller credential calls present, and whether the worker has
    /// its bytes, as number [`CREDENTIAL_NUMBER`].
    credential: Option<Vec<u8>>,
    credential_sent: bool,
}

/// The number a client gives the one credential it presents on its
/// connection.
const CREDENTIAL_NUMBER: u64 = 1;

impl Client {
    /// Connects to the worker at `addr`, such as `quic://10.0.0.5:43100` or
    /// `unix:///run/greeter.sock`.
    pub async fn connect(addr: &str, options: &Connect) -> Result<Self, ClientError> {
        let parsed: LinkAddr = addr
            .parse()
            .map_err(|e| ClientError::Address(format!("{addr}: {e}")))?;
        let key = match &options.key {
            Some(key) => key.clone(),
            None => Arc::new(PeerKey::generate().map_err(|e| ClientError::Address(e.to_string()))?),
        };
        let conn = crate::serve::connect(key.clone(), &parsed, options.peer)
            .await
            .map_err(|e| match e {
                crate::serve::ServeError::Link(e) => ClientError::Link(e),
                other => ClientError::Address(other.to_string()),
            })?;
        let options = Connect {
            key: Some(key),
            ..options.clone()
        };
        Self::with(conn, &options).await
    }

    /// A client on an open connection, presenting nothing. Sends the hello.
    pub async fn new(conn: Box<dyn Connection>) -> Result<Self, ClientError> {
        Self::with(conn, &Connect::default()).await
    }

    /// A client on an open connection, presenting the credential, the
    /// proof of the shared secret and the detail of `options`, as the peer
    /// of its `key`, which a secret needs. Sends the hello; with a secret
    /// or a service, waits for the worker's, as [`admitted`](Self::admitted)
    /// does, and checks its proof and the service it names.
    pub async fn with(conn: Box<dyn Connection>, options: &Connect) -> Result<Self, ClientError> {
        if !options.credential.is_empty()
            && noxerve_credential::Credential::from_bytes(&options.credential).is_err()
        {
            return Err(ClientError::Invalid(
                "the credential is no admission credential: a shared secret goes to \
                 Connect::secret, and never in a hello"
                    .into(),
            ));
        }
        let me = options.key.as_ref().map(|k| k.peer_id());
        let proof = match (&options.secret, me) {
            (Some(secret), Some(me)) => secret.prove(&*conn, Side::Opened, &me)?,
            (Some(_), None) => {
                return Err(ClientError::Invalid(
                    "proving a shared secret needs the client's peer key".into(),
                ));
            }
            (None, _) => Vec::new(),
        };
        let hello = Frame::Hello(Hello {
            credential: options.credential.clone(),
            proof,
            detail: options.detail.clone(),
            ..Hello::client()
        });
        conn.send(wire::encode(&hello).map_err(ClientError::Failed)?)
            .await?;
        let mut client = Client {
            conn,
            next_id: 1,
            hello: None,
            refused: None,
            events: VecDeque::new(),
            credential: None,
            credential_sent: false,
        };
        if options.secret.is_some() || options.service.is_some() {
            client.admitted().await?;
            client.answered(options)?;
        }
        Ok(client)
    }

    /// Waits until the worker has answered this client's hello. The worker
    /// sends its own hello only once it has admitted this client, so `Ok`
    /// says it did, and [`service`](Self::service) names its service. The
    /// wait ends on an event, and on no clock. It ends with the worker's
    /// hello, with its refusal as [`ClientError::Refused`] and the reason
    /// it gave, or with the end of the link before either, as the link's
    /// error or [`ClientError::Closed`]. An answer already read returns at
    /// once, and a refusal stays the answer to everything this client asks
    /// after it.
    ///
    /// Only a caller that asks waits. [`connect`](Self::connect) and
    /// [`with`](Self::with) wait for the answer only for a client that
    /// holds a shared secret or names a service, which must check the
    /// worker's proof and the service it names before it sends anything
    /// else. To wait at most so long, the caller drops the wait at its own
    /// deadline. That loses nothing, since a link reads a frame whole or
    /// not at all, and the next wait or call reads the answer.
    pub async fn admitted(&mut self) -> Result<(), ClientError> {
        while self.hello.is_none() {
            if !matches!(self.read().await?, Frame::Hello(_)) {
                return Err(ClientError::Protocol(
                    "the worker sent a frame before its hello".into(),
                ));
            }
        }
        Ok(())
    }

    /// Checks in the worker's hello, which [`admitted`](Self::admitted)
    /// read, that the worker proved it holds the secret of `options` and
    /// names its service, of those `options` has.
    fn answered(&self, options: &Connect) -> Result<(), ClientError> {
        let hello = self.hello.as_ref();
        let proven = |s: &SharedSecret| {
            hello.is_some_and(|h| s.verify(&*self.conn, Side::Accepted, &h.proof))
        };
        if !options.secret.as_ref().is_none_or(proven) {
            return Err(ClientError::Protocol(
                "the worker did not prove that it holds the shared secret".into(),
            ));
        }
        if let Some(service) = &options.service
            && self.service() != Some(service.as_str())
        {
            return Err(ClientError::Protocol(format!(
                "the worker runs {:?}, not {service}",
                self.service()
            )));
        }
        Ok(())
    }

    /// The connection, for its peer ID.
    pub fn connection(&self) -> &dyn Connection {
        &*self.conn
    }

    /// The service the worker said it runs, once it has answered.
    pub fn service(&self) -> Option<&str> {
        self.hello.as_ref().and_then(|h| h.service.as_deref())
    }

    /// Presents `credential`, a caller credential (docs/protocol.md,
    /// section 14), with the calls this client makes from now on; `None`
    /// to present none. Its bytes go with the next call, and the calls
    /// after it name it by number. The worker checks it before a function
    /// runs, and the function sees who called.
    pub fn present(&mut self, credential: Option<Vec<u8>>) {
        if self.credential != credential {
            self.credential = credential;
            self.credential_sent = false;
        }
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
            any: options.any,
            credential: self.credential.clone().filter(|_| !self.credential_sent),
            credential_ref: self.credential.as_ref().map(|_| CREDENTIAL_NUMBER),
            caller_peer: None,
            request: options.request.map(|r| r.to_vec()),
            root: None,
            mark: None,
        });
        self.credential_sent = self.credential.is_some();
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
            request: None,
            root: None,
            mark: None,
            reads: false,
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
        self.send(frame).await?;
        // The worker may take the whole deadline; allow for the trip.
        let wait = deadline + Duration::from_secs(2);
        match tokio::time::timeout(wait, self.answer(id)).await {
            Ok(answer) => answer,
            Err(_) => Err(ClientError::Timeout(wait)),
        }
    }

    /// Sends `frame`. A worker that refuses this client closes the
    /// connection only once this end has the refusal, so a send that finds
    /// it closed reads what is left: a refusal there is the answer
    /// (docs/protocol.md, section 9.7).
    async fn send(&mut self, frame: &Frame) -> Result<(), ClientError> {
        let bytes = wire::encode(frame).map_err(ClientError::Failed)?;
        match self.conn.send(bytes).await {
            Ok(()) => Ok(()),
            Err(e @ LinkError::FrameTooLarge { .. }) => Err(e.into()),
            Err(e) => loop {
                match self.next_frame().await {
                    Err(refused @ ClientError::Refused { .. }) => return Err(refused),
                    Err(_) => return Err(e.into()),
                    Ok(_) => {}
                }
            },
        }
    }

    /// The next frame that is not a hello or a refusal.
    async fn next_frame(&mut self) -> Result<Frame, ClientError> {
        loop {
            match self.read().await? {
                Frame::Hello(_) => {}
                other => return Ok(other),
            }
        }
    }

    /// The next frame from the worker, which every read of this client
    /// takes. Its hello is kept, for [`service`](Self::service), and hold
    /// news for [`hold_event`](Self::hold_event); both are returned too. A
    /// refusal is kept and returned as the error, from then on without a
    /// read.
    async fn read(&mut self) -> Result<Frame, ClientError> {
        if let Some(refused) = self.refusal() {
            return Err(refused);
        }
        let bytes = self.conn.recv().await?.ok_or(ClientError::Closed)?;
        let frame = wire::decode(&bytes).map_err(|f| ClientError::Protocol(f.message))?;
        match &frame {
            Frame::Hello(hello) if !wire::speaks(hello.version) => {
                return Err(ClientError::Protocol(format!(
                    "the worker speaks envelope version {}, not {}",
                    hello.version,
                    wire::VERSION
                )));
            }
            Frame::Hello(hello) => self.hello = Some(hello.clone()),
            Frame::Refused(refused) => {
                self.refused = Some((refused.reason, refused.message.clone()));
            }
            Frame::LocalHoldEvent(event) => self.events.push_back(event.clone()),
            _ => {}
        }
        self.refusal().map_or(Ok(frame), Err)
    }

    /// The worker's refusal, if it refused this client.
    fn refusal(&self) -> Option<ClientError> {
        let (reason, message) = self.refused.as_ref()?;
        Some(ClientError::Refused {
            reason: *reason,
            message: message.clone(),
        })
    }

    async fn answer(&mut self, id: u64) -> Result<Returned, ClientError> {
        loop {
            match self.next_frame().await? {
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

    /// Asks the worker about the hold `name` that it lends to the clients
    /// on its node, and waits for the answer. Only a client connected over
    /// a Unix socket may ask; see [`crate::lend`] and protocol.md, section
    /// 9.5.1.
    ///
    /// [`LocalHoldOp::Acquire`] waits until the worker has the hold for
    /// this client: to give up, drop the future and ask
    /// [`LocalHoldOp::Release`]. A client that has the hold sends its
    /// token with every effect, and asks [`LocalHoldOp::Held`] or
    /// [`LocalHoldOp::Confirm`] often enough that the worker keeps it.
    pub async fn hold(
        &mut self,
        name: &str,
        op: LocalHoldOp,
    ) -> Result<LocalHoldAnswer, ClientError> {
        let id = self.next();
        let wait = match op {
            LocalHoldOp::Acquire => None,
            _ => Some(crate::mesh::CALL_DEADLINE + Duration::from_secs(2)),
        };
        let frame = Frame::LocalHold(LocalHold {
            id,
            name: name.to_string(),
            op,
        });
        self.send(&frame).await?;
        let answer = async {
            loop {
                if let Frame::LocalHoldReply(reply) = self.next_frame().await?
                    && reply.id == id
                {
                    return reply.result.map_err(ClientError::Failed);
                }
            }
        };
        let Some(wait) = wait else {
            return answer.await;
        };
        match tokio::time::timeout(wait, answer).await {
            Ok(answer) => answer,
            Err(_) => Err(ClientError::Timeout(wait)),
        }
    }

    /// The next news of a hold this client watches
    /// ([`LocalHoldOp::Watch`]), waiting for it if none has arrived.
    pub async fn hold_event(&mut self) -> Result<LocalHoldEvent, ClientError> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(event);
            }
            // Other frames have no waiter now.
            let _ = self.next_frame().await?;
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

    /// What the worker's service exports: its interfaces, their functions
    /// with their types and laws, and the types they use (protocol.md,
    /// section 9.9).
    pub async fn describe(&mut self) -> Result<noxerve_pkg::Description, ClientError> {
        let returned = self.call(crate::wire::DESCRIBE, Vec::new()).await?;
        noxerve_pkg::Description::from_value(&returned.value).map_err(ClientError::Protocol)
    }

    /// Closes the session `session:<n>` that this connection opened, as
    /// dropping its handle does; the worker also closes every session of
    /// a connection when the connection closes.
    pub async fn close_session(&mut self, session: &str) -> Result<(), ClientError> {
        self.call(
            crate::wire::DROP_SESSION,
            vec![Value::Text(session.to_string())],
        )
        .await
        .map(|_| ())
    }

    /// Lists the members of the worker's group, as that worker knows them:
    /// each with its addresses, the node it runs on and its health. A
    /// client of a per-node service picks the worker on its own node from
    /// it; for work tied to a key it sets [`Options::key`] instead, and the
    /// worker it calls passes the call on.
    pub async fn members(&mut self) -> Result<Vec<crate::PeerInfo>, ClientError> {
        let returned = self.call(crate::wire::MEMBERS, Vec::new()).await?;
        crate::nodes::members_of(returned.value).map_err(ClientError::Protocol)
    }

    /// Closes the connection at once. The worker gives up the callables,
    /// sessions and holds it lent on it, and stops the hold news it sends
    /// on it. Every request the client waited for was read, since it was
    /// answered; one it gave up waiting for may or may not have been,
    /// as when it gave up.
    pub async fn close(self) {
        self.conn.abort();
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

#[cfg(test)]
mod tests;
