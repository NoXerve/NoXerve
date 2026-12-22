//! The frames of a `blob` object: what its state machine sends and takes,
//! as it crosses the wire.

use super::*;

impl BlobRt {
    pub(super) fn to_wire(&self, message: BlobMessage) -> wire::BlobMessage {
        match message {
            BlobMessage::Pin {
                blob,
                manifest,
                holder,
                number,
                sources,
            } => wire::BlobMessage::Pin {
                blob: blob.0.to_vec(),
                manifest: manifest.map(|m| m.encode()),
                holder,
                number: number.into(),
                sources,
            },
            BlobMessage::Unpin {
                blob,
                holder,
                number,
            } => wire::BlobMessage::Unpin {
                blob: blob.0.to_vec(),
                holder,
                number: number.into(),
            },
            BlobMessage::Pinned {
                blob,
                holder,
                number,
            } => wire::BlobMessage::Pinned {
                blob: blob.0.to_vec(),
                holder,
                number: number.into(),
            },
            BlobMessage::Unpinned {
                blob,
                holder,
                number,
            } => wire::BlobMessage::Unpinned {
                blob: blob.0.to_vec(),
                holder,
                number: number.into(),
            },
            BlobMessage::Get { hash, request } => wire::BlobMessage::Get {
                hash: hash.to_vec(),
                request,
            },
            // The store never answers a `get` itself: `serve` does.
            BlobMessage::Item { hash, request, .. }
            | BlobMessage::Missing { hash, request, .. } => wire::BlobMessage::Missing {
                hash: hash.to_vec(),
                request,
                sources: Vec::new(),
            },
        }
    }

    /// Takes in a message from a member.
    pub(crate) fn receive(
        self: &Arc<Self>,
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        message: wire::BlobMessage,
    ) {
        let from = link.worker;
        let message = match message {
            wire::BlobMessage::Get { hash, request } => {
                if let Some(hash) = hash32(&hash) {
                    let serve = self
                        .clone()
                        .serve(mesh.clone(), link.clone(), (hash, request));
                    mesh.driver.spawn(serve);
                }
                return;
            }
            wire::BlobMessage::Item {
                hash,
                request,
                offset,
                size,
                data,
            } => {
                if let Some(hash) = hash32(&hash) {
                    let piece = Input::Piece {
                        from,
                        hash,
                        request,
                        offset,
                        size,
                        data,
                    };
                    self.step(mesh, piece);
                }
                return;
            }
            wire::BlobMessage::Pin {
                blob,
                manifest,
                holder,
                number,
                sources,
            } => {
                let Some(blob) = hash32(&blob).map(BlobId) else {
                    return;
                };
                // A manifest that does not decode is left out: the replica
                // fetches it.
                let manifest = manifest
                    .and_then(|m| Manifest::decode(&m).ok())
                    .or_else(|| self.stored_manifest(mesh, blob));
                BlobMessage::Pin {
                    blob,
                    manifest,
                    holder,
                    number: number.into(),
                    sources,
                }
            }
            wire::BlobMessage::Unpin {
                blob,
                holder,
                number,
            } => match hash32(&blob) {
                Some(blob) => BlobMessage::Unpin {
                    blob: BlobId(blob),
                    holder,
                    number: number.into(),
                },
                None => return,
            },
            wire::BlobMessage::Pinned {
                blob,
                holder,
                number,
            } => match hash32(&blob) {
                Some(blob) => BlobMessage::Pinned {
                    blob: BlobId(blob),
                    holder,
                    number: number.into(),
                },
                None => return,
            },
            wire::BlobMessage::Unpinned {
                blob,
                holder,
                number,
            } => match hash32(&blob) {
                Some(blob) => BlobMessage::Unpinned {
                    blob: BlobId(blob),
                    holder,
                    number: number.into(),
                },
                None => return,
            },
            wire::BlobMessage::Missing {
                hash,
                request,
                sources,
            } => match hash32(&hash) {
                Some(hash) => BlobMessage::Missing {
                    hash,
                    request,
                    sources,
                },
                None => return,
            },
        };
        self.feed(
            mesh,
            Input::Receive(from, message),
            Some(link.clone()),
            None,
        );
        self.carry(mesh);
    }
}

/// Answers a member that sent `message` to a `blob` object this worker
/// does not declare, so the sender does not wait for an answer that would
/// never come: a `get` or a `pin` gets `missing`, naming no source, and an
/// `unpin` gets `unpinned`, as no pin is here.
pub(crate) fn undeclared(link: &Arc<Link>, name: String, message: wire::BlobMessage) {
    let sources = Vec::new();
    let message = match message {
        wire::BlobMessage::Get { hash, request } => wire::BlobMessage::Missing {
            hash,
            request,
            sources,
        },
        wire::BlobMessage::Pin { blob, .. } => wire::BlobMessage::Missing {
            hash: blob,
            request: 0,
            sources,
        },
        wire::BlobMessage::Unpin {
            blob,
            holder,
            number,
        } => wire::BlobMessage::Unpinned {
            blob,
            holder,
            number,
        },
        _ => return,
    };
    let _ = link.post(&Frame::Blob(BlobFrame { name, message }));
}

/// The blob whose pins `message` is about.
pub(crate) fn about(message: &BlobMessage) -> Option<BlobId> {
    match message {
        BlobMessage::Pin { blob, .. }
        | BlobMessage::Unpin { blob, .. }
        | BlobMessage::Pinned { blob, .. }
        | BlobMessage::Unpinned { blob, .. } => Some(*blob),
        BlobMessage::Get { .. } | BlobMessage::Item { .. } | BlobMessage::Missing { .. } => None,
    }
}
