//! The read path of a `blob` object: a read's reader and its waits, and
//! the items that go out to the workers that ask and come in from those
//! asked.

use super::*;

/// A blob being read: its chunks in order, as [`AsyncRead`] or one chunk
/// at a time with [`BlobReader::chunk`].
#[derive(Debug)]
pub struct BlobReader {
    pub(super) size: u64,
    pub(super) rx: mpsc::Receiver<Result<Bytes, Failure>>,
    pub(super) current: Bytes,
}

impl BlobReader {
    /// The blob's size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The next chunk, checked against its hash; `None` after the last.
    pub async fn chunk(&mut self) -> Option<Result<Bytes, Failure>> {
        if !self.current.is_empty() {
            return Some(Ok(std::mem::take(&mut self.current)));
        }
        self.rx.recv().await
    }

    /// The whole blob, in memory.
    pub async fn bytes(mut self) -> Result<Vec<u8>, Failure> {
        let mut out = Vec::with_capacity(usize::try_from(self.size).unwrap_or(0));
        while let Some(chunk) = self.chunk().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }
}

impl AsyncRead for BlobReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        while self.current.is_empty() {
            match self.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Ok(chunk))) => self.current = chunk,
                Poll::Ready(Some(Err(f))) => {
                    return Poll::Ready(Err(std::io::Error::other(f.to_string())));
                }
            }
        }
        let n = self.current.len().min(buf.remaining());
        let piece = self.current.split_to(n);
        buf.put_slice(&piece);
        Poll::Ready(Ok(()))
    }
}

/// A read in progress: a pin on this worker for [`READ_HOLDER`], dropped
/// when the read ends.
pub(super) struct Reading {
    mesh: Arc<Mesh>,
    rt: Arc<BlobRt>,
    id: BlobId,
    changed: watch::Receiver<u64>,
}

impl Reading {
    pub(super) fn start(mesh: &Arc<Mesh>, rt: &Arc<BlobRt>, id: BlobId) -> Self {
        let changed = rt.changed.subscribe();
        let manifest = rt.stored_manifest(mesh, id);
        rt.step(mesh, Input::Read(id, manifest));
        Self {
            mesh: mesh.clone(),
            rt: rt.clone(),
            id,
            changed,
        }
    }

    /// Waits until `here` holds, or until every source of item `hash`
    /// failed it once since this wait began: answered `missing`, sent it
    /// corrupt or could not be reached. `Ok(false)` then.
    pub(super) async fn wait(
        &mut self,
        hash: Hash,
        here: impl Fn(&Self) -> bool,
    ) -> Result<bool, Failure> {
        let mut waiting = Waiting::new(&self.rt, hash);
        // Every failure from now on comes after the wait began, those of
        // the step that begins it included.
        waiting.from = self.rt.ask(&self.mesh, |b| b.store().failures());
        self.rt.step(&self.mesh, Input::Wait(hash));
        loop {
            self.changed.borrow_and_update();
            if here(self) {
                return Ok(true);
            }
            if waiting.reported() {
                return Ok(false);
            }
            if self.rt.stopped.load(Ordering::Relaxed) {
                return Err(left());
            }
            // The sender lives as long as `self.rt`.
            let _ = self.changed.changed().await;
        }
    }

    pub(super) async fn manifest(&mut self) -> Result<Manifest, Failure> {
        let id = self.id;
        let known = |r: &Self| r.rt.ask(&r.mesh, |b| b.store().manifest(id).cloned());
        if self.wait(id.0, |r| known(r).is_some()).await?
            && let Some(m) = known(self)
        {
            return Ok(m);
        }
        Err(Failure::new(
            FailureKind::NotFound,
            format!("no worker holds blob {id}"),
        ))
    }

    /// Sends the chunks, in order, as they are stored here.
    pub(super) async fn feed(
        mut self,
        manifest: Manifest,
        tx: mpsc::Sender<Result<Bytes, Failure>>,
    ) {
        for &hash in manifest.chunks() {
            let chunk = loop {
                if self.rt.items.has(&hash) {
                    match self.rt.read_checked(&self.mesh, hash).await {
                        Ok(Some(bytes)) => break Ok(bytes),
                        Ok(None) => continue,
                        Err(f) => break Err(f),
                    }
                }
                self.rt.missing(&self.mesh, hash);
                match self.wait(hash, |r| r.rt.items.has(&hash)).await {
                    Ok(true) => {}
                    Ok(false) => {
                        break Err(Failure::new(
                            FailureKind::NotFound,
                            format!("no worker holds a chunk of blob {}", self.id),
                        ));
                    }
                    Err(f) => break Err(f),
                }
            };
            let failed = chunk.is_err();
            if tx.send(chunk).await.is_err() || failed {
                return;
            }
        }
    }
}

/// A read's wait for one item, counted in [`BlobRt`] while it lasts.
pub(super) struct Waiting {
    rt: Arc<BlobRt>,
    hash: Hash,
    /// The number of failures when the wait began: it ends once the item
    /// is reported unavailable after a later failure. Until it is known,
    /// no report ends it.
    from: u64,
}

impl Waiting {
    pub(super) fn new(rt: &Arc<BlobRt>, hash: Hash) -> Self {
        let mut waits = rt.waits.lock().expect("blob waits lock");
        waits.entry(hash).or_default().0 += 1;
        Self {
            rt: rt.clone(),
            hash,
            from: u64::MAX,
        }
    }

    /// Whether the item was reported unavailable after a failure that
    /// came after the wait began: every source failed it since.
    pub(super) fn reported(&self) -> bool {
        let waits = self.rt.waits.lock().expect("blob waits lock");
        waits
            .get(&self.hash)
            .is_some_and(|&(_, after)| after > self.from)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waits = self.rt.waits.lock().expect("blob waits lock");
        if let Some((readers, _)) = waits.get_mut(&self.hash) {
            *readers -= 1;
            if *readers == 0 {
                waits.remove(&self.hash);
            }
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.rt.step(&self.mesh, Input::ReadOver(self.id));
    }
}

impl BlobRt {
    /// Reads chunk `hash` from storage and checks it. A damaged one is
    /// dropped, so that it is fetched again, and `None` comes back.
    pub(super) async fn read_checked(
        &self,
        mesh: &Arc<Mesh>,
        hash: Hash,
    ) -> Result<Option<Bytes>, Failure> {
        let items = self.items.clone();
        let read = move || {
            items
                .read(&hash)
                .map(|b| b.map(|b| (chunk_hash(&b) == hash, b)))
        };
        let read = mesh.driver.block(read).await.flatten();
        let read = read.map_err(storage_failure)?;
        match read {
            Some((true, bytes)) => Ok(Some(bytes)),
            Some((false, _)) => {
                self.damaged(mesh, hash);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// An item is not in storage: if the state machine thinks it is, it is
    /// fetched again.
    pub(super) fn missing(&self, mesh: &Arc<Mesh>, hash: Hash) {
        let have = |b: &Blobs| b.store().item(&hash) == ItemState::Have;
        if self.ask(mesh, have) && !self.items.has(&hash) {
            self.step(mesh, Input::Lost(hash));
        }
    }

    /// An item in storage does not match its hash: drop it, so that it is
    /// fetched again.
    pub(super) fn damaged(&self, mesh: &Arc<Mesh>, hash: Hash) {
        self.corrupt.fetch_add(1, Ordering::Relaxed);
        mesh.fault(format!(
            "blob {}: a stored item did not match its hash; fetching it again",
            self.name
        ));
        self.step(mesh, Input::Lost(hash));
    }

    /// Answers request `request` for `hash`: the item in pieces on the
    /// link's bulk queue, or `missing` with the members that may have it.
    pub(super) async fn serve(
        self: Arc<Self>,
        mesh: Arc<Mesh>,
        link: Arc<Link>,
        (hash, request): (Hash, u64),
    ) {
        let items = self.items.clone();
        let read = mesh.driver.block(move || items.read(&hash)).await;
        let bytes = match read {
            Ok(Ok(Some(bytes))) => Some(bytes),
            Ok(Err(e)) => {
                mesh.fault(format!("blob {}: reading an item: {e}", self.name));
                None
            }
            Ok(Ok(None)) => {
                self.missing(&mesh, hash);
                None
            }
            Err(_) => None,
        };
        let bytes = bytes.filter(|b| {
            let good = Checked::of(&hash, b) != Checked::Corrupt;
            if !good {
                self.damaged(&mesh, hash);
            }
            good
        });
        let sent = bytes.is_some_and(|bytes| {
            let size = bytes.len() as u64;
            let mut frames = Vec::with_capacity(bytes.len().div_ceil(PIECE).max(1));
            let mut offset = 0;
            loop {
                let end = (offset + PIECE).min(bytes.len());
                frames.push(Frame::Blob(BlobFrame {
                    name: self.name.clone(),
                    message: wire::BlobMessage::Item {
                        hash: hash.to_vec(),
                        request,
                        offset: offset as u64,
                        size,
                        data: bytes[offset..end].to_vec(),
                    },
                }));
                offset = end;
                if offset >= bytes.len() {
                    break;
                }
            }
            link.post_bulk(&frames).is_ok()
        });
        if !sent {
            let sources = self.ask(&mesh, |b| b.named(&hash));
            let _ = link.post(&Frame::Blob(BlobFrame {
                name: self.name.clone(),
                message: wire::BlobMessage::Missing {
                    hash: hash.to_vec(),
                    request,
                    sources,
                },
            }));
        }
    }

    /// An item arrived whole, from a worker answering a request: checks it
    /// and stores it, away from the core, then tells the state machine.
    pub(super) fn arrived(
        &self,
        mesh: &Arc<Mesh>,
        (from, hash, request): (WorkerId, Hash, u64),
        pieces: Vec<Vec<u8>>,
    ) {
        let Some(rt) = mesh.blobs.get(&self.name).cloned() else {
            return;
        };
        let mesh = mesh.clone();
        mesh.driver.clone().spawn(async move {
            let items = rt.items.clone();
            let check = move || {
                let bytes = pieces.concat();
                let item = Checked::of(&hash, &bytes);
                if item != Checked::Corrupt {
                    items.write(&hash, &bytes)?;
                }
                Ok::<_, std::io::Error>(item)
            };
            let checked = mesh.driver.block(check).await;
            match checked {
                Ok(Ok(item)) => rt.step(&mesh, Input::Checked(from, hash, request, item)),
                Ok(Err(e)) => {
                    mesh.fault(format!("blob {}: storing an item: {e}", rt.name));
                    rt.step(&mesh, Input::Unkept(from, hash, request));
                }
                Err(_) => {}
            }
        });
    }
}
