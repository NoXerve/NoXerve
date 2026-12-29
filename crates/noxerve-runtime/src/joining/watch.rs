//! A worker in limbo watches, through its addresses, the start that
//! admitted it (protocol.md, section 9.7); a later start of that worker,
//! joining or not, answers at once.

use super::*;

/// Asks the worker at `addr` to say once `start` leaves its view, and
/// gives what ends the watch: [`Answer::Gone`], a refusal, or nothing, as
/// when the link closes. It waits on the link alone, however long.
pub(crate) async fn watch(config: &Config, addr: &str, start: Start) -> Answer {
    let parsed: LinkAddr = match addr.parse() {
        Ok(parsed) => parsed,
        Err(e) => return Answer::None(format!("{e}")),
    };
    let conn = match config.driver.dial(&parsed).await {
        Ok(conn) => conn,
        Err(DialError::Link(e)) => return Answer::None(e.to_string()),
        Err(DialError::Timeout) => return Answer::None("the link did not open".into()),
    };
    if conn.peer_id() == config.peer {
        return Answer::None("this is its own address".into());
    }
    // Its hello proves the group's shared secret, if it has one, on this
    // connection: the peer admits it first, then answers.
    let hello = match config.hello_on(&*conn, Side::Opened, Some(wire::Asks::Watch), &[]) {
        Ok(hello) => hello,
        Err(e) => return Answer::None(e.to_string()),
    };
    for frame in [
        Frame::Hello(hello),
        Frame::WatchStart(wire::WatchStart { id: 1, start }),
    ] {
        let sent = match wire::encode(&frame) {
            Ok(bytes) => conn.send(bytes).await.map_err(|e| e.to_string()),
            Err(f) => Err(f.message),
        };
        if let Err(why) = sent {
            return Answer::None(why);
        }
    }
    let mut from = None;
    let answer = loop {
        match next_answer(config, &*conn, &mut from).await {
            Ok(answer @ (Answer::Gone(_) | Answer::Refused(_))) => break answer,
            Ok(_) => {}
            Err(e) => break Answer::None(e.why),
        }
    };
    conn.abort();
    answer
}

/// The answer of a start of worker `me` with incarnation `own` to `watch`,
/// if it is a later start of the worker watched: one that counts more
/// starts than the one watched. An equal incarnation is that start, and a
/// tie or a lower count shows nothing.
pub(crate) fn successor(
    me: WorkerId,
    own: u64,
    watch: &wire::WatchStart,
) -> Option<wire::StartGone> {
    let start = watch.start;
    let later = start.worker == me && incarnation::succeeds(own, start.incarnation);
    later.then_some(wire::StartGone {
        id: watch.id,
        start,
        later: Some(own),
    })
}

impl Task {
    /// A worker of this group, admitted on `link`, watches a start: if it is
    /// an earlier start of this worker that this one ties with, this one
    /// learns of it, and goes on as the start after it, stored first, as on
    /// a refusal that names it. A start that comes after the one watched
    /// says so at once, with its hello; any other watch waits for the mesh.
    pub(super) fn watched(&mut self, link: u64, watch: wire::WatchStart) {
        let me = worker_id(&self.config.peer);
        let mut own = self.config.hello.incarnation;
        if let Some(now) = own
            && watch.start.worker == me
            && incarnation::ties(watch.start.incarnation, now)
        {
            match self.raise_past(watch.start.incarnation) {
                Ok(raised) => {
                    own = Some(raised);
                    let raised = join::Input::Raised {
                        at: None,
                        incarnation: raised,
                    };
                    self.step(raised);
                }
                Err(e) => {
                    self.end(Err(e.into()));
                    return self.step(join::Input::Stopped);
                }
            }
        }
        match own.and_then(|own| successor(me, own, &watch)) {
            Some(gone) => {
                self.greet(link);
                self.post(link, &Frame::StartGone(gone));
            }
            None => {
                if let Some(l) = self.links.get_mut(&link) {
                    l.stage = Stage::Held;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a start of the worker watched that counts more starts than the
    /// one watched answers: not that start itself, not one that ties with
    /// it, as a start without its state does, and not an earlier one.
    #[test]
    fn only_a_start_that_counts_more_than_the_one_watched_answers() {
        let at = |count: u64, x: u64| count << 32 | x;
        let watch = |worker, incarnation| wire::WatchStart {
            id: 4,
            start: Start {
                worker,
                incarnation,
            },
        };
        let gone = successor(7, at(3, 1), &watch(7, at(2, 5)));
        assert_eq!(gone.map(|g| (g.id, g.later)), Some((4, Some(at(3, 1)))));
        for watched in [at(3, 1), at(3, 9), at(4, 1)] {
            assert!(successor(7, at(3, 1), &watch(7, watched)).is_none());
        }
        assert!(successor(7, at(3, 1), &watch(8, at(2, 5))).is_none());
    }
}
