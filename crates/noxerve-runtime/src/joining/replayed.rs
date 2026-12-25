//! A link the door hands to the mesh: the frames the door read from it
//! come again first.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use noxerve_net::{Connection, LinkError, LocalPeer, PeerId};

use crate::driver::Running;

/// A link the door took in: the frames it carried come again first.
pub(super) struct Replayed {
    pub(super) conn: Arc<dyn Connection>,
    pub(super) seen: Mutex<VecDeque<Bytes>>,
    /// The door's writer, until it has sent what the door gave it.
    pub(super) unsent: tokio::sync::Mutex<Option<Running<()>>>,
}

#[async_trait]
impl Connection for Replayed {
    fn peer_id(&self) -> PeerId {
        self.conn.peer_id()
    }

    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        let mut unsent = self.unsent.lock().await;
        if let Some(writer) = unsent.as_mut() {
            writer.ended().await;
            *unsent = None;
        }
        drop(unsent);
        self.conn.send(frame).await
    }

    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        let seen = self.seen.lock().expect("seen lock").pop_front();
        match seen {
            Some(frame) => Ok(Some(frame)),
            None => self.conn.recv().await,
        }
    }

    async fn close(&self) {
        self.conn.close().await;
    }

    fn abort(&self) {
        self.conn.abort();
    }

    fn local_peer(&self) -> Option<LocalPeer> {
        self.conn.local_peer()
    }

    fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError> {
        self.conn.export(label)
    }
}
