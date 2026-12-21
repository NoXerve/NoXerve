//! The answers a joining worker takes, one link at a time.

use std::sync::atomic::{AtomicBool, Ordering};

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
        credentials: None,
        founding: Founding::Fail,
        addrs: Vec::new(),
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
