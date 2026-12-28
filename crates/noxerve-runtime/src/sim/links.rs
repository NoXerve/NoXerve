//! The links of the world: what listens, and each end of a link.

use super::*;

/// A listener's connections.
pub(super) struct Accepting {
    pub(super) world: World,
    pub(super) home: u64,
    pub(super) port: u16,
    pub(super) addr: LinkAddr,
    pub(super) connections: tokio::sync::Mutex<mpsc::UnboundedReceiver<Box<dyn Connection>>>,
}

#[async_trait]
impl Listener for Accepting {
    fn local_addr(&self) -> LinkAddr {
        self.addr.clone()
    }

    async fn accept(&self) -> Result<Box<dyn Connection>, LinkError> {
        let next = self.connections.lock().await.recv().await;
        next.ok_or(LinkError::Closed)
    }
}

impl Drop for Accepting {
    fn drop(&mut self) {
        let mut s = self.world.lock();
        let mine = |l: &Listening| l.home == self.home;
        let gone = match s.listeners.get(&self.port) {
            Some(l) if mine(l) => s.listeners.remove(&self.port),
            _ => None,
        };
        drop(s);
        drop(gone);
    }
}

/// One end of a link.
pub(super) struct End {
    pub(super) world: World,
    pub(super) peer: PeerId,
    pub(super) out: u64,
    pub(super) into: u64,
}

impl End {
    /// Closes the link: what was sent still arrives; nothing more does.
    pub(super) fn shut(&self) {
        let mut s = self.world.lock();
        // A process whose machine has no power closes nothing.
        if s.dead.contains(&s.pipes[&self.out].homes.0) {
            return;
        }
        for id in [self.out, self.into] {
            s.pipes.get_mut(&id).expect("a pipe").ended = true;
        }
        s.pipes.get_mut(&self.into).expect("a pipe").frames.clear();
        let moved = [self.out, self.into].map(|id| s.pipes[&id].moved.clone());
        drop(s);
        for moved in moved {
            moved.notify_waiters();
        }
    }
}

impl End {
    /// Waits while the way this end sends on is held
    /// ([`World::hold_sends`]), as a send waits for a peer that takes
    /// nothing, until the link closes or breaks. It draws nothing from the
    /// seed, so a world that holds no way runs as it did before, and a
    /// send on a link that has closed fails where it did.
    async fn unheld(&self) {
        let mut counted = None;
        loop {
            let moved = self.world.lock().pipes[&self.out].moved.clone();
            let changed = moved.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let news = {
                let mut s = self.world.lock();
                let pipe = &s.pipes[&self.out];
                let (over, ends) = (pipe.ended || pipe.broken, pipe.ends);
                if over || !s.held_ways.contains(&ends) {
                    break;
                }
                if counted.is_some() {
                    None
                } else {
                    counted = Some(ends);
                    *s.waiting.0.entry(ends).or_default() += 1;
                    Some(s.waiting.1.clone())
                }
            };
            if let Some(news) = news {
                news.notify_waiters();
            }
            changed.await;
        }
        if let Some(ends) = counted
            && let Some(n) = self.world.lock().waiting.0.get_mut(&ends)
        {
            *n -= 1;
        }
    }
}

/// How the frame in `bytes` begins, for a message.
pub(super) fn head_of(bytes: &[u8]) -> String {
    match wire::decode(bytes) {
        Ok(frame) => format!("{frame:?}").chars().take(160).collect(),
        Err(_) => "bytes that are no frame".into(),
    }
}

/// What a run remembers of a frame: the hash of its bytes; of a relayed
/// session's bytes, which its fresh keys make different in every run, how
/// many there are.
pub(super) fn trace_of(frame: &[u8]) -> [u8; 8] {
    let mut trace = [0; 8];
    match wire::decode(frame) {
        Ok(wire::Frame::RelayData(data)) => trace = (data.data.len() as u64).to_be_bytes(),
        _ => trace.copy_from_slice(&chunk_hash(frame)[..8]),
    }
    trace
}

/// What a reader finds.
pub(super) enum Found {
    Frame(Bytes),
    /// The next frame arrives at this time.
    Later(Duration),
    /// Nothing is under way, or nothing passes.
    Nothing,
    Over(Result<Option<Bytes>, LinkError>),
}

#[async_trait]
impl Connection for End {
    fn peer_id(&self) -> PeerId {
        self.peer
    }

    async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        if frame.len() > DEFAULT_MAX_FRAME_SIZE {
            return Err(LinkError::FrameTooLarge {
                size: frame.len(),
                max: DEFAULT_MAX_FRAME_SIZE,
            });
        }
        self.unheld().await;
        // A hold is asked of a frame that goes, with the world free: it
        // may wake a task, and a task's waker takes the world.
        let asked = {
            let mut s = self.world.lock();
            let pipe = &s.pipes[&self.out];
            let (open, ends) = (!pipe.ended && !pipe.broken, pipe.ends);
            open.then(|| s.holds.take())
                .flatten()
                .map(|holds| (holds, ends))
        };
        let stalls = asked.map(|(mut holds, (from, to))| {
            let stalls = wire::decode(&frame).is_ok_and(|f| holds(from, to, &f));
            let mut s = self.world.lock();
            // One set while it asked takes the place of the one asked.
            if s.holds.is_none() {
                s.holds = Some(holds);
            }
            stalls.then_some((from, to))
        });
        let moved = {
            let mut s = self.world.lock();
            let now = s.now;
            let most = s.delay.as_micros() as u64;
            let takes = Duration::from_micros(100 + s.rng.below(most));
            let traced = (!s.meter.lean).then(|| wire::decode(&frame));
            if traced.is_some() {
                s.steps.push(Step::Sent(now, self.out, trace_of(&frame)));
            }
            let called = match traced {
                Some(Ok(wire::Frame::Call(c))) => Some((c.function, c.request, c.root, c.mark)),
                Some(Ok(wire::Frame::Invoke(i))) => {
                    Some((format!("{:?}", i.target), i.request, i.root, i.mark))
                }
                _ => None,
            };
            if let Some((what, request, root, mark)) = called
                && (request.is_none() || root.is_none() || mark.is_none())
            {
                let (from, to) = s.pipes[&self.out].ends;
                let what = format!("{now:?}: machine {from} calls {what} on {to}");
                s.rootless.push(what);
            }
            let what = match s.meter.lean {
                true => "a frame".into(),
                false => head_of(&frame),
            };
            let pipe = &s.pipes[&self.out];
            if pipe.ended || pipe.broken {
                return Err(LinkError::Closed);
            }
            if let Some(ends) = stalls.flatten() {
                s.stalls.insert(ends);
            }
            s.still.sent(&frame);
            let pipe = s.pipes.get_mut(&self.out).expect("a pipe");
            pipe.last = pipe.last.max(now + takes);
            pipe.frames.push_back((pipe.last, frame.clone()));
            let (homes, at, moved) = (pipe.homes, pipe.last, pipe.moved.clone());
            let ends = pipe.ends;
            let sent = s.traffic.entry(ends).or_default();
            *sent = (sent.0 + 1, sent.1 + frame.len() as u64);
            s.meter.sent(now, homes, at, &frame);
            s.heard(homes.0, &format!("sent {what}"));
            moved
        };
        moved.notify_waiters();
        Ok(())
    }

    async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        loop {
            let moved = self.world.lock().pipes[&self.into].moved.clone();
            let changed = moved.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let found = {
                let mut s = self.world.lock();
                let (now, held) = (s.now, s.is_held(s.pipes[&self.into].ends));
                let pipe = s.pipes.get_mut(&self.into).expect("a pipe");
                match pipe.frames.front() {
                    _ if pipe.broken => Found::Over(Err(LinkError::Closed)),
                    _ if held || (pipe.silent && !pipe.ended) => Found::Nothing,
                    Some(&(at, _)) if at <= now => {
                        Found::Frame(pipe.frames.pop_front().expect("a frame").1)
                    }
                    Some(&(at, _)) => Found::Later(at),
                    None if pipe.ended => Found::Over(Ok(None)),
                    None => Found::Nothing,
                }
            };
            match found {
                Found::Frame(frame) => return Ok(Some(frame)),
                Found::Over(end) => return end,
                Found::Nothing => changed.await,
                Found::Later(at) => {
                    let arrives = self.world.until(at);
                    tokio::select! {
                        biased;
                        () = changed => {}
                        () = arrives => {}
                    }
                }
            }
        }
    }

    async fn close(&self) {
        self.shut();
    }

    fn abort(&self) {
        self.shut();
    }

    /// The same at both ends of a pipe pair, and another for every pair.
    fn export(&self, label: &[u8]) -> Result<[u8; 32], LinkError> {
        let pair = [self.out.min(self.into), self.out.max(self.into)];
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        hash.update(&pair[0].to_be_bytes());
        hash.update(&pair[1].to_be_bytes());
        hash.update(label);
        Ok(hash.finish().as_ref().try_into().expect("32 bytes"))
    }
}

impl Drop for End {
    fn drop(&mut self) {
        self.shut();
        let mut s = self.world.lock();
        for id in [self.out, self.into] {
            let unused = s.pipes.get_mut(&id).is_some_and(|p| {
                p.users -= 1;
                p.users == 0
            });
            if unused {
                s.pipes.remove(&id);
            }
        }
    }
}
