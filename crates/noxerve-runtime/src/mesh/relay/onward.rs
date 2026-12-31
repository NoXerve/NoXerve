//! The relay's side of a relayed stream: a member asks this worker to open
//! a stream, and it ends the stream here or passes it on to the next hop
//! (docs/protocol.md, section 9.8, "At a relay" and "At the accepting
//! end").

use tokio::sync::oneshot;

use super::places::Place;
use super::race::{Race, Step};
use super::*;

/// The next hop to try, one this worker holds a link to, or one it links
/// to first, maybe with a dial.
enum Next {
    Held(Arc<Link>),
    Dial(WorkerId),
}

/// How the open through one next hop went, as far as its answer.
enum Onward {
    /// No link to the next hop; why, if it is the end.
    Unlinked(Option<String>),
    /// The open ended.
    Ended,
    /// The next hop was given up before it was asked.
    GivenUp,
    /// The next hop refused it, or a refusal made here; whether the next
    /// hop sent it.
    Refused(Arc<Link>, Refusal, bool),
    /// The stream is open from here to the end.
    Opened(Arc<Link>, Key, usize),
}

impl Mesh {
    /// A member asks this worker to open a stream: end it here, or pass it
    /// on. `watch` began as the stream came, on the workers it names and
    /// the sender.
    pub(super) async fn relay_open(
        self: &Arc<Self>,
        link: Arc<Link>,
        open: RelayOpen,
        given: &Given,
        watch: ends::Watch,
    ) {
        let stream = open.stream;
        let key = (link.id, stream, false);
        // A sender that gave up gets no answer.
        let refuse = |reason: RelayRefusal, message: String| {
            if given.is_up() {
                return;
            }
            let _ = link.post(&Frame::RelayRefused(RelayRefused {
                stream,
                reason,
                message,
            }));
        };
        if !link.is_member() {
            return refuse(
                RelayRefusal::Denied,
                "a worker relays only for admitted members of its group".into(),
            );
        }
        let leaving = self.with_membership(|m| m.has_left()).unwrap_or(true);
        if leaving {
            return refuse(
                RelayRefusal::Unreachable,
                "this worker is leaving its group".into(),
            );
        }
        let (Some(to), Some(from)) = (peer_of(&open.to), peer_of(&open.from)) else {
            return refuse(RelayRefusal::Invalid, "a peer ID is 32 bytes".into());
        };
        // An end of the stream that this worker has not heard of yet. Its
        // view lags the sender's, and membership brings the end here. The
        // open waits for it, and the sender hears so.
        let (from_worker, end) = (worker_id(&from), to == self.key.peer_id());
        let named: Vec<WorkerId> = match end {
            true => vec![from_worker],
            false => vec![from_worker, worker_id(&to)],
        };
        let (mut watch, mut told) = (watch, false);
        if !self.heard_all(&named) {
            told = true;
            match self.hold_open(&link, stream, given, watch, &named).await {
                Ok(heard) => watch = heard,
                Err((reason, message)) => return refuse(reason, message),
            }
        }
        // Not in the view now, it is dead or gone by membership's verdict.
        let view = self.view();
        if !view.contains(from_worker) {
            return refuse(
                RelayRefusal::Denied,
                format!("worker {from_worker} is not in the view"),
            );
        }
        if end {
            // This worker is the end: the session's handshake proves that
            // the other end is `from`, and admission decides on its hello.
            if given.is_up() {
                return;
            }
            let session = match self.relay_session() {
                Ok(session) => session,
                Err(f) => return refuse(RelayRefusal::Unreachable, f.message),
            };
            let carrier = self.stream_end(&link, key, 0);
            let _ = link.post(&Frame::RelayOpened(RelayOpened {
                stream,
                credit: self.relays.limits.window as u64,
            }));
            // A test may have the stream close as soon as it opened.
            #[cfg(test)]
            if self.relays.probes.closes_at_once() {
                return;
            }
            let handshake = session.accept(Box::new(carrier), Some(from));
            // The stream shows that `from` and the sender are alive.
            let shown = vec![worker_id(&from), link.worker];
            let ends = Ends::new(watch, vec![&link], Vec::new(), shown, Some(given));
            // On the heap, so that an open that waits takes little.
            if let Ok(conn) = Box::pin(self.shake(handshake, &ends)).await {
                let hop = Hop {
                    via: link.worker,
                    opened: false,
                };
                let _ = self.adopt_with(conn, hop.opened, Some(hop));
                #[cfg(test)]
                super::greet::RELAYED.lock().unwrap().push((to, from));
            }
            return;
        }

        let to_worker = worker_id(&to);
        if open.hops == 0 {
            return refuse(
                RelayRefusal::HopLimit,
                "the stream may pass through no more relays".into(),
            );
        }
        if !view.contains(to_worker) {
            return refuse(
                RelayRefusal::Unreachable,
                format!("no worker {to_worker} in the view"),
            );
        }
        // A place of the sender's connection, and two windows. Past this
        // worker's total the open waits for a stream to end here, and the
        // sender hears so.
        let place = (self.relays.streams.lock().expect("streams lock")).place(link.id);
        match place {
            Place::Taken => {}
            Place::Busy(why) => return refuse(RelayRefusal::Busy, why),
            Place::Waits(number, served) => {
                if !std::mem::replace(&mut told, true) {
                    let _ = link.post(&Frame::RelayHeld(RelayHeld { stream }));
                }
                match self.wait_place(&link, given, watch, (number, served)).await {
                    Ok(placed) => watch = placed,
                    Err((reason, message)) => return refuse(reason, message),
                }
            }
        }
        // Each candidate in turn, until its link or stream closes, or
        // membership doubts it or the end, or the opener since the stream
        // came; or the opener gives up. No deadline decides it.
        let ends = Ends::new(
            watch,
            vec![&link],
            vec![to_worker],
            vec![worker_id(&from)],
            Some(given),
        );
        let hops = open.hops - 1;
        let mut last = (
            RelayRefusal::Unreachable,
            format!("no path to worker {to_worker}"),
        );
        let mut opened = None;
        // A link it holds to the end first; then its candidates, those it
        // holds links to before any it would dial; then a dial to the end,
        // unless a direct link to it failed lately. The end comes last: a
        // stream comes here because its opener could not link to the end,
        // which may accept no links, and a dial to it would then hang. A
        // next hop that holds the open is told back once, and the next
        // candidate is tried meanwhile.
        // A next hop with no place for one more stream of this worker frees
        // one as a stream of this worker through it ends. Then the
        // candidates are asked again, each round within the limits above.
        loop {
            let freed = self.relays.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            let mut busy = false;
            let held = self.held_link(to_worker).filter(|next| next.peer == to);
            let mut candidates = match hops {
                0 => Vec::new(),
                _ => self.relay_candidates(to_worker, &[link.worker, from_worker], hops),
            }
            .into_iter()
            .peekable();
            let mut end = Some(held);
            let mut budget = Budget::default();
            let mut race = Race::new();
            let mut current = to_worker;
            loop {
                if race.free() {
                    // Once the open has ended, no candidate is asked any more.
                    if self.ended(&ends) {
                        break;
                    }
                    let next =
                        match end.take_if(|held| held.is_some() || candidates.peek().is_none()) {
                            Some(Some(next)) => Some(Next::Held(next)),
                            Some(None) if self.unlinked().contains(&to_worker) => None,
                            Some(None) => Some(Next::Dial(to_worker)),
                            None => match candidates.next() {
                                Some(c) if budget.admits(&c) => Some(Next::Dial(c.worker)),
                                Some(_) => continue,
                                None => None,
                            },
                        };
                    match next {
                        Some(next) => {
                            current = match &next {
                                Next::Held(link) => link.worker,
                                Next::Dial(worker) => *worker,
                            };
                            let (held, notice) = oneshot::channel();
                            let tried = self.try_onward(next, (&to, &from), hops, &ends, held);
                            race.start(current, tried, notice);
                        }
                        None if race.is_empty() => {
                            match end.is_none() && candidates.peek().is_none() {
                                true => break,
                                false => continue,
                            }
                        }
                        // The held opens may still answer.
                        None => {}
                    }
                }
                let (relay, was_held, got) = match race.next().await {
                    Step::Held => {
                        budget.opened += usize::from(current != to_worker);
                        if !told {
                            told = true;
                            let _ = link.post(&Frame::RelayHeld(RelayHeld { stream }));
                        }
                        continue;
                    }
                    Step::Done { relay, held, got } => (relay, held, got),
                };
                let counts = usize::from(relay != to_worker && !was_held);
                match got {
                    Onward::Opened(next, next_key, credit) => {
                        opened = Some((next, next_key, credit));
                        break;
                    }
                    Onward::Refused(next, refusal, sent) => {
                        budget.opened += counts;
                        busy |= sent && refusal.0 == RelayRefusal::Busy;
                        if sent && next.worker != to_worker {
                            self.no_path_through(next.worker, to_worker, hops, &refusal);
                        }
                        last = refusal;
                    }
                    Onward::Unlinked(Some(message)) => last = (RelayRefusal::Unreachable, message),
                    Onward::Unlinked(None) | Onward::GivenUp => {}
                    Onward::Ended => break,
                }
            }
            // The opens still under way are given up, each with `relay-close`.
            drop(race);
            if opened.is_some() || !busy || self.ended(&ends) {
                break;
            }
            if !std::mem::replace(&mut told, true) {
                let _ = link.post(&Frame::RelayHeld(RelayHeld { stream }));
            }
            if self.unless(&ends, freed).await.is_none() {
                break;
            }
        }
        // A test may hold the stream here until its next hop closed it.
        #[cfg(test)]
        let held = match &opened {
            Some((_, next_key, _)) => {
                (self.relays.probes.held(to, *next_key).await).map(|over| (over, *next_key))
            }
            None => None,
        };
        let mut streams = self.relays.streams.lock().expect("streams lock");
        // The next hop may have closed it as soon as it opened it. Then the
        // stream is refused here, and its opener tries its next candidate.
        let open =
            (opened.as_ref()).is_none_or(|(_, next_key, _)| streams.take_answered(*next_key));
        if !open {
            last = (
                RelayRefusal::Unreachable,
                format!("the next hop to worker {to_worker} closed the stream"),
            );
        }
        match opened {
            // Given up meanwhile, the stream is not used. The lock orders
            // this with a `relay-close` for it.
            Some((next, next_key, credit))
                if open && !link.is_closed() && !next.is_closed() && !given.is_up() =>
            {
                // A window each way, reserved above: the previous hop may
                // send a window towards `to`, the next hop one back.
                let window = streams.limits.window;
                streams.entries.insert(
                    key,
                    Entry::Bridge {
                        link: next.clone(),
                        key: next_key,
                    },
                );
                streams.entries.insert(
                    next_key,
                    Entry::Bridge {
                        link: link.clone(),
                        key,
                    },
                );
                streams
                    .flows
                    .insert(key, Flow::new(link.clone(), window, 0));
                streams
                    .flows
                    .insert(next_key, Flow::new(next.clone(), window, credit));
                let _ = link.post(&Frame::RelayOpened(RelayOpened {
                    stream,
                    credit: window as u64,
                }));
                let _ = next.post(&Frame::RelayCredit(RelayCredit {
                    stream: next_key.1,
                    opener: next_key.2,
                    bytes: window as u64,
                }));
            }
            other => {
                streams.release(link.id);
                drop(streams);
                if let Some((next, next_key, _)) = other {
                    let _ = next.post(&Frame::RelayClose(RelayClose {
                        stream: next_key.1,
                        opener: true,
                    }));
                }
                refuse(last.0, last.1);
            }
        }
        #[cfg(test)]
        if let Some((over, next_key)) = held {
            let _ = over.send((key, next_key));
        }
    }
}

/// The place a held open takes, of its connection's, until it goes on or
/// ends.
struct Reserved<'a> {
    mesh: &'a Mesh,
    link: u64,
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        let mut streams = self.mesh.relays.streams.lock().expect("streams lock");
        streams.unhold_place(self.link);
    }
}

impl Mesh {
    /// The open through `next`, as far as its answer. `held` hears that
    /// the next hop holds it.
    async fn try_onward(
        self: &Arc<Self>,
        next: Next,
        (to, from): (&PeerId, &PeerId),
        hops: u8,
        ends: &Ends<'_>,
        held: oneshot::Sender<()>,
    ) -> Onward {
        let next = match next {
            Next::Held(next) => next,
            Next::Dial(worker) => {
                let end = worker == worker_id(to);
                match self.relay_link(worker, ends).await {
                    Some(Ok(next)) if !end || next.peer == *to => next,
                    Some(Ok(_)) => return Onward::Unlinked(None),
                    Some(Err(f)) => return Onward::Unlinked(end.then_some(f.message)),
                    None => return Onward::Ended,
                }
            }
        };
        // A link held already comes at once, even after the end.
        if self.ended(ends) {
            return Onward::Ended;
        }
        let through = ends.and(Some(&next), next.worker);
        // Nor is a candidate asked that is given up already.
        if self.ended(&through) {
            return Onward::GivenUp;
        }
        let answer = self
            .open_stream(&next, (to, from), hops, &through, held)
            .await;
        // It hears membership no longer.
        drop(through);
        match answer {
            Ok((next_key, credit)) => Onward::Opened(next, next_key, credit),
            Err((refusal, sent)) => Onward::Refused(next, refusal, sent),
        }
    }

    /// Whether membership holds each of `workers` in the view, or holds a
    /// verdict on it that it is dead or gone, as then the open is answered at
    /// once.
    fn heard_all(&self, workers: &[WorkerId]) -> bool {
        let view = self.view();
        workers.iter().all(|&w| {
            view.contains(w)
                || self
                    .with_membership(|m| m.member(w).map(|r| !r.status.in_view()))
                    .flatten()
                    .unwrap_or(false)
        })
    }

    /// Holds an open that came in on `link`, past this worker's total,
    /// until a stream that this worker passes on ends and its turn comes.
    /// It holds a place of its connection meanwhile, and no windows. It
    /// ends too when the sender gives up, or membership doubts it. Then
    /// the place and windows it was given go back.
    async fn wait_place(
        &self,
        link: &Arc<Link>,
        given: &Given,
        watch: ends::Watch,
        (number, served): (u64, oneshot::Receiver<()>),
    ) -> Result<ends::Watch, Refusal> {
        #[cfg(test)]
        self.relays.probes.held_open();
        let ends = Ends::new(
            watch,
            vec![link],
            Vec::new(),
            vec![link.worker],
            Some(given),
        );
        let got = self.unless(&ends, served).await;
        let watch = ends.into_watch();
        let mut streams = self.relays.streams.lock().expect("streams lock");
        let placed = streams.settle(link.id, number);
        match got {
            Some(Ok(())) if placed => Ok(watch),
            _ => {
                if placed {
                    streams.release(link.id);
                }
                Err((RelayRefusal::Unreachable, given_up(Some(given))))
            }
        }
    }

    /// Holds the open of `stream`, which came in on `link`, until
    /// membership brought every one of `named` here, as it holds the view
    /// of the worker that sent it. It takes one of the places of its
    /// connection while it waits, and no windows. It ends
    /// too when the sender gives up, with `relay-close` or as its link
    /// closes, or when membership doubts the sender since the stream came.
    /// A `from` that is never admitted holds the place only as long as
    /// the link of its sender, an admitted member, holds the stream.
    async fn hold_open(
        &self,
        link: &Arc<Link>,
        stream: u64,
        given: &Given,
        watch: ends::Watch,
        named: &[WorkerId],
    ) -> Result<ends::Watch, Refusal> {
        let place = (self.relays.streams.lock().expect("streams lock")).hold_place(link.id);
        if let Err(why) = place {
            return Err((RelayRefusal::Busy, why));
        }
        let _reserved = Reserved {
            mesh: self,
            link: link.id,
        };
        let _ = link.post(&Frame::RelayHeld(RelayHeld { stream }));
        #[cfg(test)]
        self.relays.probes.held_open();
        let ends = Ends::new(
            watch,
            vec![link],
            Vec::new(),
            vec![link.worker],
            Some(given),
        );
        let heard = self.unless(&ends, self.hears_of(named)).await;
        let watch = ends.into_watch();
        match heard {
            Some(()) => Ok(watch),
            None => Err((RelayRefusal::Unreachable, given_up(Some(given)))),
        }
    }

    /// Completes once membership brought every one of `workers` here, or a
    /// verdict on one of them. Each step of the core may bring it.
    async fn hears_of(&self, workers: &[WorkerId]) {
        loop {
            let stepped = self.stepped.notified();
            tokio::pin!(stepped);
            stepped.as_mut().enable();
            if self.heard_all(workers) {
                return;
            }
            stepped.await;
        }
    }
}
