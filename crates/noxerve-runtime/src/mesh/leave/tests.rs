//! What a start that has left keeps.

use bytes::Bytes;
use noxerve_net::{Connection, LinkError, PeerId, PeerKey};

use crate::Worker;

/// A connection whose reader never ends: no frame comes, and closing it
/// does not end the wait for one.
struct Unending(PeerId);

#[async_trait::async_trait]
impl Connection for Unending {
    fn peer_id(&self) -> PeerId {
        self.0
    }
    async fn send(&self, _: Bytes) -> Result<(), LinkError> {
        Ok(())
    }
    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        std::future::pending().await
    }
    async fn close(&self) {}
}

/// A start keeps no link once its shutdown has returned, also one whose
/// reader has not ended.
#[tokio::test(flavor = "current_thread")]
async fn a_start_that_has_left_keeps_no_link_whose_reader_goes_on() {
    let worker = Worker::builder("org.example.end")
        .admit_any()
        .start()
        .await
        .unwrap();
    let mesh = worker.mesh().clone();
    let peer = PeerKey::generate().unwrap().peer_id();
    mesh.adopt(Box::new(Unending(peer)));
    assert_eq!(mesh.table_sizes().0, 1, "links before the shutdown");
    worker.shutdown().await;
    assert_eq!(mesh.table_sizes().0, 0, "links after the shutdown");
}
