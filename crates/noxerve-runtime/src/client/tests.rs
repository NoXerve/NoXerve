//! A client and the worker's answers on one connection.

use std::sync::Mutex;

use async_trait::async_trait;
use bytes::Bytes;

use super::*;
use crate::wire::Refused;

/// A connection to a worker that refused the hello and closed: this end
/// has the refusal, unread, and every send after the hello finds the
/// connection closed, as a QUIC link does once the peer closed it.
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

/// A call whose send finds the connection closed fails with the refusal
/// that came before the close, not with the closed connection.
#[tokio::test]
async fn a_call_after_a_refusal_fails_with_the_refusal() {
    let refused = Frame::Refused(Refused {
        id: 0,
        reason: RefusedReason::Denied,
        message: "no secret".into(),
        incarnation: None,
    });
    let conn = Refusing {
        peer: PeerKey::generate().unwrap().peer_id(),
        sends: Mutex::new(0),
        incoming: Mutex::new(VecDeque::from([wire::encode(&refused).unwrap()])),
    };
    let mut client = Client::new(Box::new(conn)).await.unwrap();
    let failed = client.call("pair.whoami", vec![]).await.unwrap_err();
    assert!(
        matches!(
            failed,
            ClientError::Refused {
                reason: RefusedReason::Denied,
                ..
            }
        ),
        "{failed:?}"
    );
}
