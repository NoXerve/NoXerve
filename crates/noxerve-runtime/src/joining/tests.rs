//! The answers a joining worker takes, one link at a time.

use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use noxerve_net::PeerKey;

use super::*;
use crate::mesh::Mesh;
use crate::worker::Detail;

const SERVICE: &str = "org.example.joining";

/// A link whose frames the test gives, which records what is sent on it
/// and whether it closed.
struct Fed {
    peer: PeerId,
    incoming: Mutex<VecDeque<Bytes>>,
    sent: Mutex<Vec<Frame>>,
    closed: AtomicBool,
}

#[async_trait]
impl Connection for Fed {
    fn peer_id(&self) -> PeerId {
        self.peer
    }
    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        let frame = wire::decode(&frame).expect("a frame");
        self.sent.lock().expect("sent lock").push(frame);
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        Ok(self.incoming.lock().expect("incoming lock").pop_front())
    }
    async fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }
    fn abort(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
    }
}

fn hello(incarnation: u64) -> Hello {
    let listen = "quic://127.0.0.1:9";
    Mesh::hello_from(SERVICE, "", listen, incarnation, &[], &Detail::default())
}

/// A member whose hello names a start that a known one passes is told so,
/// as the mesh tells it, and what it says counts for nothing. The answer
/// comes at once: closing the link waits for no peer.
#[tokio::test]
async fn a_member_that_is_a_passed_start_is_told() {
    let key = Arc::new(PeerKey::generate().unwrap());
    let starts = Arc::new(KnownStarts::default());
    let config = Config {
        driver: Driver::os(key.clone()),
        hello: hello(1 << 32),
        peer: key.peer_id(),
        admit: Arc::new(|_| Decision::Allow),
        secret: None,
        credentials: None,
        founding: Founding::Fail,
        stored: None,
        addrs: Vec::new(),
        remembered: 0,
        seed: Vec::new(),
        founder: Default::default(),
        draw: 0,
        starts: starts.clone(),
    };
    let peer = PeerKey::generate().unwrap().peer_id();
    assert_eq!(starts.hear(worker_id(&peer), 9 << 32), Ok(false));
    let older = wire::encode(&Frame::Hello(hello(8 << 32))).unwrap();
    let conn = Fed {
        peer,
        incoming: Mutex::new(VecDeque::from([older])),
        sent: Mutex::default(),
        closed: AtomicBool::new(false),
    };

    let answer = next_answer(&config, &conn, &mut None).await;
    let unanswered = answer.err().expect("no answer that counts");
    assert!(unanswered.passed);
    assert!(unanswered.why.contains("is known"), "{}", unanswered.why);
    let told = conn.sent.lock().unwrap().iter().any(|f| {
        matches!(f, Frame::Refused(r)
            if r.reason == RefusedReason::Superseded && r.incarnation == Some(9 << 32))
    });
    assert!(told, "the passed start was not told");
    // The link is closed by the request, once its answer is in.
    assert!(!conn.closed.load(Ordering::Relaxed));
}

/// A link to a worker that refused the hello and closed: it has the
/// refusal for this end, and every send after the hello finds the link
/// closed, as a QUIC link does once the peer closed it.
struct Refusing {
    peer: PeerId,
    sends: Mutex<usize>,
    incoming: Mutex<VecDeque<Bytes>>,
}

#[async_trait]
impl Connection for Refusing {
    fn peer_id(&self) -> PeerId {
        self.peer
    }
    async fn send(&self, _: Bytes) -> Result<(), LinkError> {
        let mut sends = self.sends.lock().expect("sends lock");
        *sends += 1;
        if *sends == 1 {
            return Ok(());
        }
        Err(LinkError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            "closed by peer: 0",
        )))
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        Ok(self.incoming.lock().expect("incoming lock").pop_front())
    }
    async fn close(&self) {}
    fn abort(&self) {}
    fn export(&self, _: &[u8]) -> Result<[u8; 32], LinkError> {
        Ok([0; 32])
    }
}

/// Opens [`Refusing`] links.
struct Refusals(PeerId);

impl crate::driver::Link for Refusals {
    fn listen<'a>(
        &'a self,
        _: &'a LinkAddr,
    ) -> crate::driver::BoxFuture<'a, Result<Box<dyn Listener>, crate::serve::ServeError>> {
        Box::pin(async { Err(crate::serve::ServeError::Invalid("no listening".into())) })
    }
    fn connect<'a>(
        &'a self,
        _: &'a LinkAddr,
    ) -> crate::driver::BoxFuture<'a, Result<Box<dyn Connection>, LinkError>> {
        let refused = Frame::Refused(wire::Refused {
            id: 0,
            reason: RefusedReason::Denied,
            message: "not this one".into(),
            incarnation: None,
        });
        let conn = Refusing {
            peer: self.0,
            sends: Mutex::new(0),
            incoming: Mutex::new(VecDeque::from([wire::encode(&refused).unwrap()])),
        };
        Box::pin(async move { Ok(Box::new(conn) as Box<dyn Connection>) })
    }
}

/// A worker that refuses the hello closes the link once this end has the
/// refusal, which may be before the join request goes out: the refusal is
/// the answer, not the send that found the link closed.
#[tokio::test]
async fn a_refusal_that_closed_the_link_before_the_request_is_the_answer() {
    let key = Arc::new(PeerKey::generate().unwrap());
    let peer = PeerKey::generate().unwrap().peer_id();
    let driver = Driver::new(
        Arc::new(crate::driver::OsPlatform),
        Arc::new(Refusals(peer)),
        Arc::new(crate::driver::Tokio),
    );
    let config = Config {
        driver,
        hello: hello(1 << 32),
        peer: key.peer_id(),
        admit: Arc::new(|_| Decision::Allow),
        secret: None,
        credentials: None,
        founding: Founding::Fail,
        stored: None,
        addrs: Vec::new(),
        remembered: 0,
        seed: Vec::new(),
        founder: Default::default(),
        draw: 0,
        starts: Arc::default(),
    };
    let answers = Mutex::new(Vec::new());
    ask(&config, "quic://127.0.0.1:9", |answer| {
        answers.lock().unwrap().push(match answer {
            Answer::Refused(r) => format!("refused {:?}", r.reason),
            Answer::None(why) => format!("none: {why}"),
            _ => "another answer".into(),
        });
    })
    .await;
    assert_eq!(*answers.lock().unwrap(), ["refused Denied"]);
}

/// A watch's answer that a start left counts only from a worker this one
/// admitted: whoever else answers at the address cannot teach it a later
/// start of the worker it watches.
#[tokio::test]
async fn only_an_admitted_worker_can_say_that_a_start_left() {
    let key = Arc::new(PeerKey::generate().unwrap());
    let config = Config {
        driver: Driver::os(key.clone()),
        hello: hello(1 << 32),
        peer: key.peer_id(),
        admit: Arc::new(|_| Decision::Allow),
        secret: None,
        credentials: None,
        founding: Founding::Fail,
        stored: None,
        addrs: Vec::new(),
        remembered: 0,
        seed: Vec::new(),
        founder: Default::default(),
        draw: 0,
        starts: Arc::new(KnownStarts::default()),
    };
    let gone = Frame::StartGone(wire::StartGone {
        id: 1,
        start: Start {
            worker: 7,
            incarnation: 2 << 32,
        },
        later: Some(9 << 32),
    });
    let fed = |frames: Vec<Frame>| Fed {
        peer: PeerKey::generate().unwrap().peer_id(),
        incoming: Mutex::new(frames.iter().map(|f| wire::encode(f).unwrap()).collect()),
        sent: Mutex::default(),
        closed: AtomicBool::new(false),
    };

    let unadmitted = fed(vec![gone.clone()]);
    let answer = next_answer(&config, &unadmitted, &mut None).await;
    let why = answer.err().expect("an answer from one not admitted").why;
    assert!(why.contains("does not admit"), "{why}");

    let admitted = fed(vec![Frame::Hello(hello(3 << 32)), gone]);
    let answer = next_answer(&config, &admitted, &mut None).await;
    assert!(matches!(answer, Ok(Answer::Gone(Some(l))) if l == 9 << 32));
}

/// A frame that is no answer, sent on a link this worker asked on, is
/// refused, so that the peer closes the link and sends it elsewhere: here,
/// a hold's, before the answer to a watch.
#[tokio::test]
async fn a_frame_that_is_no_answer_is_refused() {
    let key = Arc::new(PeerKey::generate().unwrap());
    let config = Config {
        driver: Driver::os(key.clone()),
        hello: hello(1 << 32),
        peer: key.peer_id(),
        admit: Arc::new(|_| Decision::Allow),
        secret: None,
        credentials: None,
        founding: Founding::Fail,
        stored: None,
        addrs: Vec::new(),
        remembered: 0,
        seed: Vec::new(),
        founder: Default::default(),
        draw: 0,
        starts: Arc::new(KnownStarts::default()),
    };
    let hold = Frame::Hold(wire::HoldFrame {
        name: "lock".into(),
        key: None,
        message: wire::HoldMessage::Voters(vec![7]),
    });
    let gone = Frame::StartGone(wire::StartGone {
        id: 1,
        start: Start {
            worker: 7,
            incarnation: 2 << 32,
        },
        later: Some(9 << 32),
    });
    let frames = [Frame::Hello(hello(3 << 32)), hold, gone];
    let conn = Fed {
        peer: PeerKey::generate().unwrap().peer_id(),
        incoming: Mutex::new(frames.iter().map(|f| wire::encode(f).unwrap()).collect()),
        sent: Mutex::default(),
        closed: AtomicBool::new(false),
    };

    let answer = next_answer(&config, &conn, &mut None).await;
    assert!(matches!(answer, Ok(Answer::Gone(Some(l))) if l == 9 << 32));
    let sent = conn.sent.lock().unwrap();
    let refused =
        |f: &Frame| matches!(f, Frame::Refused(r) if r.reason == RefusedReason::NotAnnounced);
    assert_eq!(sent.iter().filter(|f| refused(f)).count(), 1, "{sent:?}");
}
