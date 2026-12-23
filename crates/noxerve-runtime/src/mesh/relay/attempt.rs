//! This worker's relayed open to a member: its candidates in turn, each
//! given up only on an event, and the whole open when membership doubts
//! the member (docs/protocol.md, section 9.8, "Giving up"). One open at a
//! time per member: every caller that wants a link to it meanwhile shares
//! the outcome.

use tokio::sync::watch;

use super::*;

/// The outcome of the open under way to a member, once it has one.
pub(crate) type Outcome = watch::Receiver<Option<Result<Arc<Link>, Failure>>>;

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
        let Some(peer) = self.member_peer(to) else {
            return Err(direct);
        };
        let mut outcome = {
            let mut attempts = self.relays.attempts.lock().expect("attempts lock");
            match attempts.get(&to) {
                Some(under_way) => under_way.clone(),
                None => {
                    let (tell, outcome) = watch::channel(None);
                    attempts.insert(to, outcome.clone());
                    let mesh = self.clone();
                    self.driver.spawn(async move {
                        let got = mesh.relay_attempt(to, peer, direct).await;
                        // A caller that comes after this starts the next
                        // attempt.
                        (mesh.relays.attempts.lock().expect("attempts lock")).remove(&to);
                        let _ = tell.send(Some(got));
                    });
                    outcome
                }
            }
        };
        match outcome.wait_for(Option::is_some).await {
            Ok(got) => got.clone().expect("an outcome"),
            Err(_) => Err(Failure::new(
                FailureKind::Unavailable,
                format!("the relayed open to worker {to} stopped with this worker"),
            )),
        }
    }

    /// The relayed open to worker `to` itself, whose peer ID is `peer`.
    async fn relay_attempt(
        self: &Arc<Self>,
        to: WorkerId,
        peer: PeerId,
        direct: Failure,
    ) -> Result<Arc<Link>, Failure> {
        if let Some(link) = self.pool.lock().expect("pool lock").get(&to)
            && !link.is_closed()
        {
            return Ok(link.clone());
        }
        let session = self.relay_session()?;
        let hops = self.hop_limit();
        let me = self.key.peer_id();
        // Each candidate in turn, until its link or stream closes, or
        // membership doubts it or the end: no deadline is shared.
        let ends = Ends {
            doubts: vec![to],
            ..Ends::default()
        };
        // A relay's answer tells more than a relay that cannot be reached.
        let (mut answered, mut last) = (None, direct);
        let mut budget = Budget::default();
        for c in self.relay_candidates(to, &[], hops) {
            // Once the attempt has ended, no candidate is asked any more.
            if self.ended(&ends) {
                last = doubted(to);
                break;
            }
            if !budget.admits(&c) {
                continue;
            }
            let relay = c.worker;
            let first = match self.relay_link(relay, &ends).await {
                Some(Ok(link)) => link,
                Some(Err(f)) => {
                    last = f;
                    continue;
                }
                None => {
                    last = doubted(to);
                    break;
                }
            };
            // A link held already comes at once, even after the end.
            if self.ended(&ends) {
                last = doubted(to);
                break;
            }
            let through = ends.and(Some(&first), relay);
            // Nor is a relay asked that is given up already.
            if self.ended(&through) {
                last = doubted(relay);
                continue;
            }
            budget.opened += 1;
            let (key, credit) = match self.open_stream(&first, &peer, &me, hops, &through).await {
                Ok(opened) => opened,
                Err((refusal, sent)) => {
                    if sent {
                        self.no_path_through(relay, to, hops, &refusal);
                    }
                    answered = Some(refusal_failure(refusal, relay));
                    continue;
                }
            };
            let carrier = self.stream_end(&first, key, credit);
            let _ = first.post(&Frame::RelayCredit(RelayCredit {
                stream: key.1,
                opener: key.2,
                bytes: self.relays.limits.window as u64,
            }));
            let handshake = session.connect(Box::new(carrier), peer);
            match self.shake(handshake, &through).await {
                Ok(conn) => {
                    let hop = Hop {
                        via: relay,
                        opened: true,
                    };
                    // Pooled at the peer's hello, which ends on events too.
                    let link = self.adopt_with(conn, hop.opened, Some(hop));
                    match self.unless(&through, self.greeted(&link)).await {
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
        }
        Err(answered.unwrap_or(last))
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
