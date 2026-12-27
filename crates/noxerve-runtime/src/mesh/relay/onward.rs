//! The relay's side of a relayed stream: a member asks this worker to open
//! a stream, and it ends the stream here or passes it on to the next hop
//! (docs/protocol.md, section 9.8, "At a relay" and "At the accepting
//! end").

use super::*;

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
        let view = self.view();
        if !view.contains(worker_id(&from)) {
            return refuse(
                RelayRefusal::Denied,
                format!("worker {} is not in the view", worker_id(&from)),
            );
        }
        if to == self.key.peer_id() {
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
            if let Ok(conn) = self.shake(handshake, &ends).await {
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
        let reserved = self
            .relays
            .streams
            .lock()
            .expect("streams lock")
            .reserve(link.id);
        if let Err(why) = reserved {
            return refuse(RelayRefusal::Busy, why);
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
        // unless a direct link to it failed lately or a candidate refused
        // it for now. The end comes last: a
        // stream comes here because its opener could not link to the end,
        // which may accept no links, and a dial to it would then hang.
        let held = self.held_link(to_worker).filter(|next| next.peer == to);
        let mut candidates = match hops {
            0 => Vec::new(),
            _ => self.relay_candidates(to_worker, &[link.worker, worker_id(&from)], hops),
        }
        .into_iter()
        .peekable();
        let mut end = Some(held);
        let mut budget = Budget::default();
        // Whether a candidate refused it for now, as one whose view does
        // not hold the opener yet: then no dial is tried, to a candidate or
        // to the end. The opener asks again on its own events, and a dial
        // that hangs would hold up the stream for good, while the paths
        // this worker holds may take it soon.
        let mut for_now = false;
        loop {
            // Once the open has ended, no candidate is asked any more.
            if self.ended(&ends) {
                break;
            }
            let next = if let Some(held) =
                end.take_if(|held| held.is_some() || candidates.peek().is_none())
            {
                match held {
                    Some(next) => next,
                    None if for_now || self.unlinked().contains(&to_worker) => continue,
                    None => match self.relay_link(to_worker, &ends).await {
                        Some(Ok(next)) if next.peer == to => next,
                        Some(Ok(_)) => continue,
                        Some(Err(f)) => {
                            last = (RelayRefusal::Unreachable, f.message);
                            continue;
                        }
                        None => break,
                    },
                }
            } else {
                let Some(c) = candidates.next() else {
                    break;
                };
                if (for_now && c.dial) || !budget.admits(&c) {
                    continue;
                }
                let next = match self.relay_link(c.worker, &ends).await {
                    Some(Ok(next)) => next,
                    Some(Err(_)) => continue,
                    None => break,
                };
                budget.opened += 1;
                next
            };
            // A link held already comes at once, even after the end.
            if self.ended(&ends) {
                break;
            }
            let through = ends.and(Some(&next), next.worker);
            // Nor is a candidate asked that is given up already.
            if self.ended(&through) {
                continue;
            }
            let answer = self.open_stream(&next, &to, &from, hops, &through).await;
            // It hears membership no longer.
            drop(through);
            match answer {
                Ok((next_key, credit)) => {
                    opened = Some((next, next_key, credit));
                    break;
                }
                Err((refusal, sent)) => {
                    for_now |= refusal.0 == RelayRefusal::Denied;
                    if sent && next.worker != to_worker {
                        self.no_path_through(next.worker, to_worker, hops, &refusal);
                    }
                    last = refusal;
                }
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
                #[cfg(test)]
                self.relays.probes.bridges(worker_id(&from), to_worker);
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
