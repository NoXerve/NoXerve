//! This worker's relayed open to a member: its candidates in turn, each
//! given up only on an event, and the whole open when membership doubts
//! the member (docs/protocol.md, section 9.8, "Giving up"). One open at a
//! time per member: every caller that wants a link to it meanwhile shares
//! the outcome.

use tokio::sync::{oneshot, watch};

use super::race::{Race, Step};
use super::*;

/// How the open through one relay went, as far as its answer.
enum Tried {
    /// No link to the relay.
    Unlinked(Failure),
    /// The attempt ended.
    Ended,
    /// The relay was given up before it was asked.
    GivenUp,
    /// The relay refused it, or a refusal made here; whether the relay
    /// sent it, and the link to the relay it went on.
    Refused(Refusal, bool, u64),
    /// The stream is open from here to the end.
    Opened(Arc<Link>, Key, usize),
}

/// The outcome of an open to a member, and why each relay it asked did
/// not take it.
type Ended = (Result<Arc<Link>, Failure>, Refused);

/// The outcome of the open under way to a member, once it has one.
type Outcome = watch::Receiver<Option<Ended>>;

/// The open under way to a member: its number, and its outcome.
#[derive(Clone)]
pub(crate) struct Shared {
    number: u64,
    outcome: Outcome,
}

/// The entry of an open under way, until the open ends however it ends,
/// also by a panic or as its task is stopped: then the next caller starts
/// another. The entry goes before its callers hear the end, an outcome or
/// none.
struct Entry {
    mesh: Arc<Mesh>,
    to: WorkerId,
    number: u64,
    tell: watch::Sender<Option<Ended>>,
}

impl Entry {
    /// Takes the entry out: only its own, as another open may be under way
    /// already.
    fn remove(&self) {
        let mut attempts = self.mesh.relays.attempts.lock().expect("attempts lock");
        if attempts
            .get(&self.to)
            .is_some_and(|a| a.number == self.number)
        {
            attempts.remove(&self.to);
        }
    }

    /// The open ended with `ended`. The entry goes, then its callers hear.
    fn end(self, ended: Ended) {
        self.remove();
        let _ = self.tell.send(Some(ended));
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // Ended otherwise, the entry goes before `tell`, a field, which
        // drops after this and tells the callers there is no outcome.
        self.remove();
    }
}

impl Mesh {
    /// Opens a relayed link to worker `to`; `direct` is why no direct link
    /// could be opened. One open at a time per destination, and no turns:
    /// a caller that comes while one is under way waits for its outcome,
    /// and does not start another after it.
    pub(super) async fn relayed_link(
        self: &Arc<Self>,
        to: WorkerId,
        direct: Failure,
    ) -> Result<Arc<Link>, Failure> {
        self.shared_open(to, direct, &[]).await.1.0
    }

    /// As [`relayed_link`](Self::relayed_link), past the relays of `skip`
    /// if the open begins here, and the number of the open whose outcome
    /// it is, with why each relay it asked did not take it.
    pub(super) async fn shared_open(
        self: &Arc<Self>,
        to: WorkerId,
        direct: Failure,
        skip: &[WorkerId],
    ) -> (u64, Ended) {
        let Some(peer) = self.member_peer(to) else {
            return (0, (Err(direct), Refused::new()));
        };
        let Shared {
            number,
            mut outcome,
        } = {
            let (shared, entry) = {
                let mut attempts = self.relays.attempts.lock().expect("attempts lock");
                match attempts.get(&to) {
                    Some(under_way) => (under_way.clone(), None),
                    None => {
                        let number = self.relays.next_attempt.fetch_add(1, Ordering::Relaxed) + 1;
                        let (tell, outcome) = watch::channel(None);
                        let shared = Shared { number, outcome };
                        attempts.insert(to, shared.clone());
                        let entry = Entry {
                            mesh: self.clone(),
                            to,
                            number,
                            tell,
                        };
                        (shared, Some(entry))
                    }
                }
            };
            // Started with the lock released: an executor that is stopping
            // drops the task as it is given it, and the entry's drop takes
            // the lock.
            if let Some(entry) = entry {
                let skip = skip.to_vec();
                self.driver.spawn(async move {
                    let number = entry.number;
                    let mut refused = Refused::new();
                    let mesh = &entry.mesh;
                    let got =
                        (mesh.relay_attempt(to, peer, direct, (number, &skip), &mut refused)).await;
                    // A caller that comes after this starts the next attempt.
                    entry.end((got, refused));
                });
            }
            shared
        };
        let ended = match outcome.wait_for(Option::is_some).await {
            Ok(ended) => ended.clone().expect("an outcome"),
            Err(_) => {
                let failure = Failure::new(
                    FailureKind::Unavailable,
                    format!("the relayed open to worker {to} ended without an outcome"),
                );
                (Err(failure), Refused::new())
            }
        };
        (number, ended)
    }

    /// The relayed open to worker `to` itself, whose peer ID is `peer`,
    /// numbered `number`, past the relays of `skip`. Notes in `refused`
    /// why each relay it asked did not take it, until when.
    async fn relay_attempt(
        self: &Arc<Self>,
        to: WorkerId,
        peer: PeerId,
        direct: Failure,
        (number, skip): (u64, &[WorkerId]),
        refused: &mut Refused,
    ) -> Result<Arc<Link>, Failure> {
        #[cfg(test)]
        self.relays.probes.may_panic();
        #[cfg(test)]
        if OPENS_NONE
            .lock()
            .expect("opens lock")
            .contains(&self.key.peer_id())
        {
            return Err(direct);
        }
        let _ = number;
        #[cfg(test)]
        let begun = BEGUN_BEFORE_DIRECT
            .lock()
            .expect("begun lock")
            .contains(&self.key.peer_id());
        #[cfg(not(test))]
        let begun = false;
        if let Some(link) = self
            .pool
            .lock()
            .expect("pool lock")
            .open(to)
            .filter(|_| !begun)
        {
            return Ok(link);
        }
        let session = self.relay_session()?;
        let hops = self.hop_limit();
        let me = self.key.peer_id();
        // Each candidate in turn, until its link or stream closes, or
        // membership doubts it or the end: no deadline is shared.
        let ends = Ends::new(
            self.relays.doubts.watch(&[to]),
            Vec::new(),
            vec![to],
            Vec::new(),
            None,
        );
        // A relay's answer tells more than a relay that cannot be reached.
        let (mut answered, mut last) = (None, direct);
        let mut budget = Budget::default();
        let candidates = self.relay_candidates(to, skip, hops);
        let offered: Vec<WorkerId> = candidates.iter().map(|c| c.worker).collect();
        let mut candidates = candidates.into_iter();
        let mut race = Race::new();
        // Whether the attempt ended as membership doubted `to`.
        let mut doubts = false;
        loop {
            if race.free() {
                // Once the attempt has ended, no candidate is asked any more.
                if self.ended(&ends) {
                    last = doubted(to);
                    doubts = true;
                    break;
                }
                match candidates.find(|c| budget.admits(c)) {
                    Some(c) => {
                        let (held, notice) = oneshot::channel();
                        let tried =
                            self.try_relay(c.worker, (&peer, &me), (hops, number), &ends, held);
                        race.start(c.worker, tried, notice);
                    }
                    None if race.is_empty() => break,
                    // The held opens may still answer.
                    None => {}
                }
            }
            let (relay, held, tried) = match race.next().await {
                // It opened a stream, which a hop holds. The next candidate
                // is tried meanwhile.
                Step::Held => {
                    budget.opened += 1;
                    continue;
                }
                Step::Done { relay, held, got } => (relay, held, got),
            };
            let (first, key, credit) = match tried {
                Tried::Unlinked(f) => {
                    refused.insert(relay, Why::Link(None));
                    last = f;
                    continue;
                }
                Tried::Ended => {
                    last = doubted(to);
                    doubts = true;
                    break;
                }
                Tried::GivenUp => {
                    refused.insert(relay, Why::Doubted(relay));
                    last = doubted(relay);
                    continue;
                }
                Tried::Refused(refusal, sent, link) => {
                    budget.opened += usize::from(!held);
                    if sent {
                        self.no_path_through(relay, to, hops, &refusal);
                    }
                    refused.insert(
                        relay,
                        self.why_refused(to, hops, relay, (&refusal, sent, link)),
                    );
                    answered = Some(refusal_failure(refusal, relay));
                    continue;
                }
                Tried::Opened(first, key, credit) => {
                    budget.opened += usize::from(!held);
                    (first, key, credit)
                }
            };
            let through = ends.and(Some(&first), relay);
            let carrier = self.stream_end(&first, key, credit);
            let _ = first.post(&Frame::RelayCredit(RelayCredit {
                stream: key.1,
                opener: key.2,
                bytes: self.relays.limits.window as u64,
            }));
            let handshake = session.connect(Box::new(carrier), peer);
            match self.shake(handshake, &through).await {
                Ok(conn) => {
                    // A direct link that opened meanwhile carries the frame:
                    // no hello goes on this one.
                    if let Some(direct) = self.direct_to_yield_to(to) {
                        conn.abort();
                        return Ok(direct);
                    }
                    let hop = Hop {
                        via: relay,
                        opened: true,
                    };
                    // Pooled at the peer's hello, which ends on events too.
                    let link = self.adopt_with(conn, hop.opened, Some(hop));
                    let greeted = self.unless(&through, self.greeted(&link)).await;
                    // One that opened before its hello came carries it too.
                    if greeted.is_some()
                        && let Some(direct) = self.direct_to_yield_to(to)
                    {
                        link.conn.abort();
                        return Ok(direct);
                    }
                    match greeted {
                        // The other opens are given up as they drop.
                        Some(Ok(())) => return Ok(link),
                        Some(Err(f)) => answered = Some(f),
                        None => {
                            link.conn.abort();
                            answered = Some(doubted(if self.doubts(to) { to } else { relay }));
                        }
                    }
                }
                Err(e) => {
                    answered = Some(Failure::new(
                        FailureKind::Unavailable,
                        format!("no session with worker {to} through worker {relay}: {e}"),
                    ));
                }
            }
            // The relay passed the stream on, and the end did not take it.
            refused.insert(relay, Why::Lasting);
        }
        // A relay that the doubt of `to` kept from being asked waits for
        // that doubt to end.
        if doubts {
            for relay in offered {
                refused.entry(relay).or_insert(Why::Doubted(to));
            }
        }
        Err(answered.unwrap_or(last))
    }

    /// The open of a stream to `peer` through `relay`, as far as its
    /// answer. `held` hears that a hop holds it.
    async fn try_relay(
        self: &Arc<Self>,
        relay: WorkerId,
        (peer, me): (&PeerId, &PeerId),
        (hops, number): (u8, u64),
        ends: &Ends<'_>,
        held: oneshot::Sender<()>,
    ) -> Tried {
        let first = match self.relay_link(relay, ends).await {
            Some(Ok(link)) => link,
            Some(Err(f)) => return Tried::Unlinked(f),
            None => return Tried::Ended,
        };
        // A link held already comes at once, even after the end.
        if self.ended(ends) {
            return Tried::Ended;
        }
        let through = ends.and(Some(&first), relay);
        // Nor is a relay asked that is given up already.
        if self.ended(&through) {
            return Tried::GivenUp;
        }
        let _ = number;
        #[cfg(test)]
        self.relays.probes.opened_by(number);
        let answer = self
            .open_stream(&first, (peer, me), hops, &through, held)
            .await;
        drop(through);
        match answer {
            Ok((key, credit)) => Tried::Opened(first, key, credit),
            Err((refusal, sent)) => Tried::Refused(refusal, sent, first.id),
        }
    }

    /// Runs a session's handshake until it is over, or one of `ends` comes
    /// first: ended before it is over, it ends the stream.
    pub(super) async fn shake(
        &self,
        handshake: impl Future<Output = Result<Box<dyn Connection>, LinkError>>,
        ends: &Ends<'_>,
    ) -> Result<Box<dyn Connection>, LinkError> {
        match self.unless(ends, handshake).await {
            Some(result) => result,
            None => Err(LinkError::Handshake(given_up(ends.given))),
        }
    }
}
