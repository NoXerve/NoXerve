//! The door of a worker that is starting: what drives its
//! [`join`](crate::machines::join) state machine.
//!
//! A worker listens before it joins, so that others can ask it meanwhile.
//! Until it has joined there is no mesh, and the door serves its listeners:
//! it takes in links, admits or refuses their hellos as the mesh does, and
//! answers the workers that ask to join with `joining` and the reports of
//! what it depends on (docs/protocol.md, section 9.7). Only they get its
//! hello: any other link opens once the worker runs, so that nobody takes a
//! worker that joins for one that takes calls. It asks the worker's
//! own join addresses, several at once, and checks whoever answers the same
//! way before it believes a report.
//!
//! Once the worker runs, the mesh takes over the listeners and the links,
//! with the frames they have carried, so that it answers those that wait. A
//! start that fails closes them all and frees its addresses.
//!
//! A member that knows a later start of the worker refuses it. The worker
//! then takes a later incarnation ([`Taken::raise`](incarnation::Taken::raise))
//! and goes on with its join: it greets those that asked it again, as that
//! start, before it tells them more.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use noxerve_net::{Connection, LinkAddr, LinkError, Listener, PeerId};
use noxerve_placement::WorkerId;
use tokio::sync::{mpsc, oneshot};

use crate::credentials::Credentials;
use crate::driver::{DialError, Driver, Running};
use crate::incarnation::{self, KnownStarts, passes};
use crate::machines::join::{self, ASK_TICKS, ATTEMPTS, Join, PAUSE_TICKS};
use crate::mesh::limbo::Limbo;
use crate::mesh::starts;
use crate::secret::{SharedSecret, Side};
use crate::serve::worker_id;
use crate::wire::{self, Admitted, Frame, Hello, Joining, RefusedReason, Report, Start};
use crate::worker::{Admit, Decision, Founder, Founding, JoinError, WorkerError};

mod gate;
mod replayed;
pub(crate) use gate::{Gate, other_version};
use replayed::Replayed;

/// The frames that may wait for one worker that asked before its link is
/// closed: it reads nothing.
const UNREAD: usize = 64;

/// How a worker joins, and whom it lets in meanwhile.
#[derive(Clone)]
pub(crate) struct Config {
    pub(crate) driver: Arc<Driver>,
    /// The worker's own hello: its service, digest, address and start.
    pub(crate) hello: Hello,
    pub(crate) peer: PeerId,
    pub(crate) admit: Admit,
    pub(crate) secret: Option<SharedSecret>,
    pub(crate) credentials: Option<Credentials>,
    pub(crate) founding: Founding,
    /// The record of the group that the data directory holds membership
    /// of, if it does: the worker resumes that group rather than fail or
    /// found (docs/protocol.md, section 2.5).
    pub(crate) stored: Option<crate::stored::Record>,
    /// The addresses to join through: those the program gave, then those of
    /// the record that it did not, which are asked only once the others
    /// cannot admit.
    pub(crate) addrs: Vec<String>,
    /// How many of the addresses, at their end, are the record's.
    pub(crate) remembered: usize,
    /// The group's placement seed, the record's if there is one: it ranks
    /// the starts that resume (protocol.md, section 2.5).
    pub(crate) seed: Vec<u8>,
    pub(crate) founder: Founder,
    /// Draws the order they are asked in.
    pub(crate) draw: u64,
    /// The starts of other workers it knows: it takes in those that the
    /// members it asks name in their hellos.
    pub(crate) starts: Arc<KnownStarts>,
}

/// What a worker that asks to join, and holds stored membership of the
/// group, is to the join machine: its worker id, and, if this worker's
/// record of the group does not hold it, the place of the address its
/// hello named, added to the addresses if it is new (protocol.md, section
/// 2.5).
pub(crate) fn holder(config: &mut Arc<Config>, worker: u64, listen: Option<&str>) -> join::Holder {
    let recorded = (config.stored.as_ref()).is_none_or(|r| r.addresses.contains_key(&worker));
    let at = listen.filter(|_| !recorded).map(|addr| {
        match config.addrs.iter().position(|a| a == addr) {
            Some(at) => at,
            None => {
                let config = Arc::make_mut(config);
                config.addrs.push(addr.to_owned());
                config.addrs.len() - 1
            }
        }
    });
    join::Holder { worker, at }
}

impl Config {
    /// What a link checks a hello by, from a peer on `peer_side` of it.
    fn gate(&self, peer_side: Side) -> Gate<'_> {
        Gate {
            me: worker_id(&self.peer),
            service: self.hello.service.as_deref().unwrap_or_default(),
            digest: self.hello.digest.as_deref().unwrap_or_default(),
            admit: &self.admit,
            credentials: self.credentials.as_ref(),
            secret: self.secret.as_ref(),
            peer_side,
            named: true,
        }
    }

    /// The worker's hello on `side` of `conn`: with the proof of its
    /// shared secret, if it has one, which is good on that connection only,
    /// and the one question the link is opened for, if any.
    fn hello_on(
        &self,
        conn: &dyn Connection,
        side: Side,
        asks: Option<wire::Asks>,
    ) -> Result<Hello, LinkError> {
        let mut hello = self.hello.clone();
        hello.asks = asks;
        if let Some(secret) = &self.secret {
            hello.proof = secret.prove(conn, side, &self.peer)?;
        }
        Ok(hello)
    }
}

/// A join that ended well.
pub(crate) struct Joined {
    /// The start the worker is now.
    pub(crate) taken: incarnation::Taken,
    /// The address that admitted the worker and its answer, `None` if the
    /// worker starts a group.
    pub(crate) through: Option<(String, Admitted)>,
    /// Admitted, the worker is in limbo until a worker of the group gives
    /// it the list: the mesh goes on with this join meanwhile.
    pub(crate) limbo: Option<Limbo>,
    /// The seed of its record, for a worker that resumes its group, or
    /// that holds a record and founds: the group goes on with its seed.
    pub(crate) resumed: Option<Vec<u8>>,
}

/// How a join ended, or why it did not end well.
type Outcome = Result<Joined, WorkerError>;

/// What the door hands on: the listeners, and the links taken in.
type Kept = (Vec<Box<dyn Listener>>, Vec<Box<dyn Connection>>);

/// The door of one starting worker. Dropped, it closes its links and stops
/// listening.
pub(crate) struct Door {
    driver: Arc<Driver>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<Running<Kept>>,
    outcome: Option<oneshot::Receiver<Outcome>>,
}

impl Door {
    /// Serves `listeners`, and joins as `config` says, as the start `taken`.
    pub(crate) fn open(
        config: Config,
        taken: incarnation::Taken,
        listeners: Vec<Box<dyn Listener>>,
    ) -> Self {
        let (stop, stopped) = oneshot::channel();
        let (outcome, ended) = oneshot::channel();
        let driver = config.driver.clone();
        let task = driver.run(Task::new(config, taken, outcome).run(listeners, stopped));
        Self {
            driver,
            stop: Some(stop),
            task: Some(task),
            outcome: Some(ended),
        }
    }

    /// Waits for the join to end.
    pub(crate) async fn joined(&mut self) -> Outcome {
        let ended = self.outcome.take().expect("a join ends once");
        ended.await.expect("the door serves until it is closed")
    }

    /// Stops serving: the mesh does from here on.
    pub(crate) async fn close(&mut self) -> Kept {
        drop(self.stop.take());
        match self.task.take() {
            Some(task) => task.join().await.unwrap_or_default(),
            None => Kept::default(),
        }
    }

    /// Closes every link and frees the addresses the worker listened on.
    pub(crate) async fn release(&mut self) {
        let (listeners, links) = self.close().await;
        drop(links);
        release(&self.driver, listeners).await;
    }
}

/// Where a worker listens: an address, or a UDP socket the program bound.
pub(crate) enum Listen {
    /// An address such as `quic://127.0.0.1:0`.
    Addr(String),
    /// A UDP socket, for QUIC.
    Socket(std::net::UdpSocket),
}

/// Listens on each of `on`, all or none.
pub(crate) async fn listen(
    driver: &Arc<Driver>,
    on: Vec<Listen>,
) -> Result<Vec<Box<dyn Listener>>, WorkerError> {
    let mut listeners = Vec::new();
    for listen in on {
        let listener = match listen {
            Listen::Addr(addr) => match addr.parse::<LinkAddr>() {
                Ok(parsed) => driver.listen(&parsed).await.map_err(WorkerError::from),
                Err(e) => Err(WorkerError::Invalid(format!("{addr}: {e}"))),
            },
            Listen::Socket(socket) => driver.listen_on(socket).map_err(WorkerError::from),
        };
        match listener {
            Ok(l) => listeners.push(l),
            Err(e) => {
                release(driver, listeners).await;
                return Err(e);
            }
        }
    }
    Ok(listeners)
}

/// Stops listening, and returns once the addresses are free.
pub(crate) async fn release(driver: &Arc<Driver>, listeners: Vec<Box<dyn Listener>>) {
    let released: Vec<Running<()>> = listeners
        .into_iter()
        .map(|l| driver.run(async move { l.release().await }))
        .collect();
    for listener in released {
        listener.join().await;
    }
}

/// What a worker asked answered.
pub(crate) enum Answer {
    /// It is joining itself: its start, and the reports it sent.
    Joining(Start, Vec<Report>),
    /// Admitted, by this start if its hello named one.
    Admitted(Admitted, Option<Start>),
    Refused(wire::Refused),
    /// Nothing, or the link closed.
    None(String),
    /// Nothing within [`ASK_TICKS`]; the request goes on.
    Late,
    /// The start watched left the view of the worker asked, with the later
    /// start it knows, if one: [`wire::StartGone`].
    Gone(Option<u64>),
}

/// What happened to the door.
enum Event {
    /// The request numbered so, to this address, was answered.
    Answer(usize, u64, Answer),
    /// The pause before this address is asked again is over.
    Paused(usize),
    /// A frame arrived on this link.
    Frame(u64, Bytes),
    /// This link closed.
    Closed(u64),
}

/// How far a link taken in has come.
enum Stage {
    /// Its hello comes first.
    Hello,
    /// Admitted; whether it is a worker of this group.
    Admitted(bool),
    /// It asked to join, with this id.
    Asked(u64),
    /// Anything else waits for the mesh.
    Held,
}

/// A link taken in.
struct Taken {
    conn: Arc<dyn Connection>,
    /// The frames it carried.
    seen: VecDeque<Bytes>,
    out: mpsc::Sender<Bytes>,
    /// Sends what `out` gives, and ends after it.
    writer: Running<()>,
    /// Reads the next frame, if one is wanted.
    reader: Option<Running<()>>,
    stage: Stage,
    /// The listen address its hello named.
    listen: Option<String>,
}

/// The task behind a [`Door`].
struct Task {
    config: Arc<Config>,
    /// The start this worker is, until the join has ended.
    taken: Option<incarnation::Taken>,
    join: Join,
    events: mpsc::UnboundedSender<Event>,
    happened: mpsc::UnboundedReceiver<Event>,
    /// The requests under way, by address, each with its number.
    asks: BTreeMap<usize, (u64, Option<u64>, Running<()>)>,
    /// The pauses under way, by address.
    pauses: BTreeMap<usize, Running<()>>,
    links: BTreeMap<u64, Taken>,
    /// The number of the next request or link.
    next: u64,
    /// The admissions this start has, by address, until one counts, with
    /// the start that admitted it.
    admitted: BTreeMap<usize, (Admitted, Option<Start>)>,
    refusals: BTreeMap<usize, wire::Refused>,
    outcome: Option<oneshot::Sender<Outcome>>,
    /// Dropped with the task, when the door closes: a refusal still
    /// under way is cut then.
    open: tokio::sync::watch::Sender<()>,
}

impl Task {
    fn new(
        mut config: Config,
        taken: incarnation::Taken,
        outcome: oneshot::Sender<Outcome>,
    ) -> Self {
        config.hello.incarnation = Some(taken.get());
        // Spread newcomers over the members, in the order the draw gives;
        // the record's addresses come after those the program gave.
        let given = config.addrs.len() - config.remembered;
        let mut order: Vec<usize> = (0..given).collect();
        let mut rng = noxerve_placement::balance::Rng::new(config.draw);
        for i in (1..order.len()).rev() {
            order.swap(i, rng.index(i + 1));
        }
        order.extend(given..config.addrs.len());
        let record = (config.stored.iter())
            .flat_map(|r| r.addresses.iter())
            .filter_map(|(&worker, addr)| {
                let at = config.addrs.iter().position(|a| a == addr)?;
                Some((at, worker))
            })
            .collect();
        let join = Join::new(
            join::Config {
                me: Start {
                    worker: worker_id(&config.peer),
                    incarnation: taken.get(),
                },
                founding: config.founding,
                stored: config.stored.is_some(),
                record,
                given,
                seed: config.seed.clone(),
                bound: wire::MAX_REPORTS,
                attempts: ATTEMPTS,
                #[cfg(test)]
                rule: join::model::Rule::Closed,
            },
            order,
        );
        let (events, happened) = mpsc::unbounded_channel();
        Self {
            config: Arc::new(config),
            taken: Some(taken),
            join,
            events,
            happened,
            asks: BTreeMap::new(),
            pauses: BTreeMap::new(),
            links: BTreeMap::new(),
            next: 0,
            admitted: BTreeMap::new(),
            refusals: BTreeMap::new(),
            outcome: Some(outcome),
            open: tokio::sync::watch::Sender::new(()),
        }
    }

    async fn run(
        mut self,
        listeners: Vec<Box<dyn Listener>>,
        mut stopped: oneshot::Receiver<()>,
    ) -> Kept {
        self.step(join::Input::Start);
        let mut open = vec![true; listeners.len()];
        loop {
            tokio::select! {
                biased;
                _ = &mut stopped => break,
                Some(event) = self.happened.recv() => self.take(event),
                () = self.config.founder.forced() => self.step(join::Input::Force),
                (i, accepted) = accept(&listeners, &open) => match accepted {
                    Ok(conn) => self.adopt(conn),
                    Err(LinkError::Closed) => open[i] = false,
                    Err(_) => {}
                },
            }
        }
        self.asks.clear();
        self.pauses.clear();
        // Then a frame that was read is in `happened`, and any other still
        // in its link.
        for link in self.links.values_mut() {
            if let Some(reader) = link.reader.take() {
                reader.stop().await;
            }
        }
        while let Ok(event) = self.happened.try_recv() {
            match event {
                Event::Frame(link, bytes) => {
                    if let Some(l) = self.links.get_mut(&link) {
                        l.seen.push_back(bytes);
                    }
                }
                Event::Closed(link) => {
                    self.links.remove(&link);
                }
                Event::Answer(..) | Event::Paused(_) => {}
            }
        }
        let links = std::mem::take(&mut self.links)
            .into_values()
            .map(|l| {
                Box::new(Replayed {
                    conn: l.conn,
                    seen: Mutex::new(l.seen),
                    unsent: tokio::sync::Mutex::new(Some(l.writer)),
                }) as Box<dyn Connection>
            })
            .collect();
        (listeners, links)
    }

    /// The number of the next request or link.
    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Answer(at, number, answer) => {
                let Some(&(asked, by, _)) = self.asks.get(&at) else {
                    return;
                };
                if asked != number {
                    return;
                }
                if !matches!(answer, Answer::Joining(..) | Answer::Late) {
                    self.asks.remove(&at);
                }
                let input = match answer {
                    Answer::Joining(from, reports) => join::Input::Joining { at, from, reports },
                    Answer::Admitted(admitted, from) => {
                        // One of a start before this one counts for nothing.
                        if by == self.config.hello.incarnation {
                            self.admitted.insert(at, (admitted, from));
                        }
                        join::Input::Admitted(at)
                    }
                    Answer::Refused(refused) => match self.raise(&refused) {
                        Ok(Some(incarnation)) => join::Input::Raised {
                            at: Some(at),
                            incarnation,
                        },
                        Ok(None) => {
                            let denied = refused.reason == RefusedReason::Denied;
                            self.refusals.insert(at, refused);
                            join::Input::Refused { at, denied }
                        }
                        Err(e) => {
                            self.end(Err(e.into()));
                            join::Input::Stopped
                        }
                    },
                    Answer::None(why) => join::Input::Unanswered(at, why),
                    Answer::Late => join::Input::Late(at),
                    Answer::Gone(_) => join::Input::Unanswered(at, "no answer to a join".into()),
                };
                self.step(input);
            }
            Event::Paused(at) => {
                self.pauses.remove(&at);
                self.step(join::Input::Paused(at));
            }
            Event::Frame(link, bytes) => self.frame(link, bytes),
            Event::Closed(link) => self.hang_up(link),
        }
    }

    /// Takes a later incarnation, if the member that refused this start knows
    /// a later one, and greets those that asked as that start.
    fn raise(&mut self, refused: &wire::Refused) -> std::io::Result<Option<u64>> {
        let (Some(known), Some(taken)) = (refused.incarnation, &mut self.taken) else {
            return Ok(None);
        };
        if refused.reason != RefusedReason::Superseded || !passes(known, taken.get()) {
            return Ok(None);
        }
        self.raise_past(known).map(Some)
    }

    /// Goes on as the start after `known`, a start of this worker that
    /// another worker knows and this one does not pass, and greets those
    /// that asked as that start.
    fn raise_past(&mut self, known: u64) -> std::io::Result<u64> {
        let Some(taken) = &mut self.taken else {
            return Ok(self.config.hello.incarnation.unwrap_or_default());
        };
        // It blocks, as taking the first one did: until it is stored, this
        // worker has nothing to say.
        taken.raise(self.config.driver.platform(), known)?;
        let incarnation = taken.get();
        let config = Arc::make_mut(&mut self.config);
        config.hello.incarnation = Some(incarnation);
        // What the line of starts stored was set aside with its state.
        config.stored = None;
        // Those of the start before count for nothing.
        self.admitted.clear();
        let asked = |l: &Taken| matches!(l.stage, Stage::Asked(_));
        let links = self.links.iter().filter(|(_, l)| asked(l));
        for link in links.map(|(&link, _)| link).collect::<Vec<_>>() {
            self.greet(link);
        }
        Ok(incarnation)
    }

    /// Feeds the join, and carries out what it gives.
    fn step(&mut self, input: join::Input) {
        use noxerve_machine::Machine;
        let mut out = Vec::new();
        self.join.step(input, &mut out);
        for o in out {
            match o {
                join::Output::Ask(at) => {
                    let (number, events) = (self.number(), self.events.clone());
                    let config = self.config.clone();
                    let ask = self.config.driver.run(async move {
                        ask(&config, &config.addrs[at], |answer| {
                            let _ = events.send(Event::Answer(at, number, answer));
                        })
                        .await;
                    });
                    let by = self.config.hello.incarnation;
                    self.asks.insert(at, (number, by, ask));
                }
                join::Output::Drop(at) => {
                    self.asks.remove(&at);
                }
                join::Output::Pause(at) => {
                    let (driver, events) = (self.config.driver.clone(), self.events.clone());
                    let pause = self.config.driver.run(async move {
                        driver.until(driver.after(PAUSE_TICKS)).await;
                        let _ = events.send(Event::Paused(at));
                    });
                    self.pauses.insert(at, pause);
                }
                join::Output::Answer(link, reports) => {
                    if let Some(Stage::Asked(id)) = self.links.get(&link).map(|l| &l.stage) {
                        let id = *id;
                        self.post(link, &Frame::Joining(Joining { id, reports }));
                    }
                }
                join::Output::Joined(at) => {
                    let (admitted, from) = self.admitted.remove(&at).expect("the answer");
                    self.ended(Some((self.config.addrs[at].clone(), admitted)), from);
                }
                join::Output::Found | join::Output::Resumed => {
                    let taken = self.taken.take().expect("a join ends once");
                    let resumed = self.config.stored.as_ref().map(|r| r.seed.clone());
                    self.end(Ok(Joined {
                        taken,
                        through: None,
                        limbo: None,
                        resumed,
                    }));
                }
                join::Output::Waits(on) => self.config.founder.tell(on, None),
                join::Output::Refused(at) => {
                    let refused = self.refusals.remove(&at).expect("the refusal");
                    self.end(Err(WorkerError::Join(JoinError::Refused {
                        addr: self.config.addrs[at].clone(),
                        reason: refused.reason,
                        message: refused.message,
                    })));
                }
                join::Output::Unreachable(tried) => {
                    let tried = tried
                        .into_iter()
                        .map(|(at, why)| (self.config.addrs[at].clone(), why))
                        .collect();
                    self.end(Err(JoinError::Unreachable { tried }.into()));
                }
            }
        }
    }

    /// The worker is in a group, through this address or as its founder.
    fn ended(&mut self, through: Option<(String, Admitted)>, admitter: Option<Start>) {
        let taken = self.taken.take().expect("a join ends once");
        let limbo = through.as_ref().map(|(addr, _)| Limbo {
            join: self.join.clone().handed(),
            config: self.config.clone(),
            admitter: (addr.clone(), admitter),
            // Known once the data directory is open.
            fresh: false,
        });
        self.end(Ok(Joined {
            taken,
            through,
            limbo,
            resumed: None,
        }));
    }

    /// The join is over: nothing is asked any more.
    fn end(&mut self, outcome: Outcome) {
        self.asks.clear();
        self.pauses.clear();
        if let Some(tx) = self.outcome.take() {
            let _ = tx.send(outcome);
        }
    }

    // ----- the links taken in ---------------------------------------------

    fn adopt(&mut self, conn: Box<dyn Connection>) {
        let conn: Arc<dyn Connection> = Arc::from(conn);
        let (out, mut outbox) = mpsc::channel::<Bytes>(UNREAD);
        let link = self.number();
        let sends = conn.clone();
        let writer = self.config.driver.run(async move {
            while let Some(bytes) = outbox.recv().await {
                if sends.send(bytes).await.is_err() {
                    break;
                }
            }
        });
        self.links.insert(
            link,
            Taken {
                conn,
                seen: VecDeque::new(),
                out,
                writer,
                reader: None,
                stage: Stage::Hello,
                listen: None,
            },
        );
        self.read(link);
    }

    /// Reads the next frame of a link: one at a time, so that what waits
    /// for the mesh waits in the link.
    fn read(&mut self, link: u64) {
        let Some(l) = self.links.get_mut(&link) else {
            return;
        };
        let (conn, events) = (l.conn.clone(), self.events.clone());
        l.reader = Some(self.config.driver.run(async move {
            let _ = events.send(match conn.recv().await {
                Ok(Some(bytes)) => Event::Frame(link, bytes),
                _ => Event::Closed(link),
            });
        }));
    }

    /// Sends the worker's hello on a link whose peer it has admitted.
    fn greet(&mut self, link: u64) {
        let Some(l) = self.links.get(&link) else {
            return;
        };
        match self.config.hello_on(&*l.conn, Side::Accepted, None) {
            Ok(hello) => self.post(link, &Frame::Hello(hello)),
            Err(_) => self.hang_up(link),
        }
    }

    fn post(&mut self, link: u64, frame: &Frame) {
        let Some(l) = self.links.get(&link) else {
            return;
        };
        let sent = wire::encode(frame).is_ok_and(|bytes| l.out.try_send(bytes).is_ok());
        if !sent {
            self.hang_up(link);
        }
    }

    /// Forgets a link, which closes it.
    fn hang_up(&mut self, link: u64) {
        if let Some(l) = self.links.remove(&link)
            && matches!(l.stage, Stage::Asked(_))
        {
            self.step(join::Input::Gone(link));
        }
    }

    /// Refuses the peer on a link: tells it why, then closes the link.
    fn refuse(&mut self, link: u64, id: u64, reason: RefusedReason, message: String) {
        let Some(l) = self.links.remove(&link) else {
            return;
        };
        let refused = Frame::Refused(wire::Refused {
            id,
            reason,
            message,
            incarnation: None,
        });
        if let Ok(bytes) = wire::encode(&refused) {
            let _ = l.out.try_send(bytes);
        }
        // The link closes once the peer has the refusal, or is cut when
        // the door closes: the peer then learns it from the link closing.
        let mut shut = self.open.subscribe();
        self.config.driver.spawn(async move {
            drop(l.out);
            let conn = l.conn.clone();
            tokio::select! {
                () = async {
                    l.writer.join().await;
                    conn.close().await;
                } => {}
                _ = shut.changed() => l.conn.abort(),
            }
        });
    }

    fn frame(&mut self, link: u64, bytes: Bytes) {
        let Some(l) = self.links.get_mut(&link) else {
            return;
        };
        l.seen.push_back(bytes.clone());
        let Ok(frame) = wire::decode(&bytes) else {
            self.hang_up(link);
            return;
        };
        match (&l.stage, frame) {
            (Stage::Hello, Frame::Hello(hello)) => {
                if let Some(message) = other_version(&hello) {
                    self.refuse(link, 0, RefusedReason::Denied, message);
                    return;
                }
                match self.config.gate(Side::Opened).decide(&*l.conn, &hello) {
                    (_, Decision::Deny(why)) => {
                        self.refuse(link, 0, RefusedReason::Denied, why);
                    }
                    (member, Decision::Allow) => {
                        l.stage = Stage::Admitted(member);
                        l.listen = hello.listen.clone();
                        // A client's calls wait for the worker to run.
                        if hello.service.is_some() {
                            self.read(link);
                        }
                    }
                }
            }
            (Stage::Admitted(true), Frame::Join(join)) => {
                l.stage = Stage::Asked(join.id);
                let worker = worker_id(&l.conn.peer_id());
                let listen = l.listen.clone();
                let holder =
                    (join.holds).then(|| holder(&mut self.config, worker, listen.as_deref()));
                self.greet(link);
                self.step(join::Input::Asked(link, holder));
                // Nothing follows but the end of the link.
                self.read(link);
            }
            (Stage::Admitted(false), Frame::Join(join)) => {
                let message = format!(
                    "this group runs {} with package {}",
                    self.config.gate(Side::Opened).service,
                    self.config.gate(Side::Opened).digest
                );
                self.refuse(link, join.id, RefusedReason::Denied, message);
            }
            (Stage::Admitted(true), Frame::WatchStart(watch)) => self.watched(link, watch),
            (Stage::Asked(_), _) => {}
            _ => l.stage = Stage::Held,
        }
    }
}

/// The next connection of any of `listeners` that is `open`.
async fn accept(
    listeners: &[Box<dyn Listener>],
    open: &[bool],
) -> (usize, Result<Box<dyn Connection>, LinkError>) {
    let mut accepts: Vec<_> = listeners
        .iter()
        .enumerate()
        .filter(|&(i, _)| open[i])
        .map(|(i, l)| (i, l.accept()))
        .collect();
    std::future::poll_fn(|cx| {
        for (i, accept) in &mut accepts {
            if let std::task::Poll::Ready(conn) = accept.as_mut().poll(cx) {
                return std::task::Poll::Ready((*i, conn));
            }
        }
        std::task::Poll::Pending
    })
    .await
}

/// Asks the worker at `addr` to admit this one, and gives each of its
/// answers to `answered`, up to the last. Without a first one within
/// [`ASK_TICKS`], it says so ([`Answer::Late`]) and goes on waiting, until
/// the link closes; a worker that is joining itself gives the next when it
/// has one, however long that takes.
pub(crate) async fn ask(config: &Config, addr: &str, answered: impl Fn(Answer)) {
    let driver = &config.driver;
    let open = async {
        let parsed: LinkAddr = addr.parse().map_err(|e| format!("{e}"))?;
        let conn = driver.dial(&parsed).await.map_err(|e| match e {
            DialError::Link(e) => e.to_string(),
            DialError::Timeout => "the link did not open".into(),
        })?;
        if conn.peer_id() == config.peer {
            let own = Answer::Refused(wire::Refused {
                id: 1,
                reason: RefusedReason::Unknown,
                message: "this is its own address".into(),
                incarnation: None,
            });
            return Ok((conn, None, Ok(own)));
        }
        let mut unsent = None;
        let hello = (config.hello_on(&*conn, Side::Opened, Some(wire::Asks::Join)))
            .map_err(|e| e.to_string())?;
        let holds = config.stored.is_some();
        for frame in [
            Frame::Hello(hello),
            Frame::Join(wire::Join { id: 1, holds }),
        ] {
            let bytes = wire::encode(&frame).map_err(|f| f.message)?;
            if let Err(e) = conn.send(bytes).await {
                unsent = Some(e.to_string());
                break;
            }
        }
        let mut from = None;
        let first = next_answer(config, &*conn, &mut from).await;
        // A worker that refused the hello closes the link only once this
        // end has the refusal (protocol.md, section 9.7): a send that found
        // it closed leaves the refusal to read, and it is the answer.
        if let Some(why) = unsent
            && !matches!(first, Ok(Answer::Refused(_)))
        {
            return Err(why);
        }
        Ok::<_, String>((conn, from, first))
    };
    let deadline = driver.after(ASK_TICKS);
    let mut open = std::pin::pin!(open);
    // Past the deadline the request goes on: whoever asked decides whether
    // to wait for it.
    let first = match driver.within(deadline, open.as_mut()).await {
        Ok(first) => first,
        Err(_) => {
            answered(Answer::Late);
            open.await
        }
    };
    let (conn, mut from, mut answer) = match first {
        Ok(first) => first,
        Err(why) => return answered(Answer::None(why)),
    };
    while let Ok(joining @ Answer::Joining(..)) = answer {
        answered(joining);
        answer = next_answer(config, &*conn, &mut from).await;
    }
    let told = answer.as_ref().is_err_and(|e| e.passed);
    answered(answer.unwrap_or_else(|e| Answer::None(e.why)));
    if told {
        // So that the passed start has the refusal: the link closes once
        // the peer acknowledges it, or is cut as the door closes, which
        // drops this request. Whoever asked has the answer already.
        conn.close().await;
    } else {
        // The peer read every frame sent here: it answered them.
        conn.abort();
    }
}

/// Why a link gave no answer that counts.
struct Unanswered {
    why: String,
    /// Its peer is a start that a known one passes, and was told so.
    passed: bool,
}

impl From<String> for Unanswered {
    fn from(why: String) -> Self {
        Unanswered { why, passed: false }
    }
}

impl From<&str> for Unanswered {
    fn from(why: &str) -> Self {
        why.to_string().into()
    }
}

/// The next answer on a link this worker asked on. `from` is the start at
/// its other end, once its hello was admitted: a report counts only from a
/// worker of this group that this worker admits. A later hello says that
/// the worker goes on as another start.
async fn next_answer(
    config: &Config,
    conn: &dyn Connection,
    from: &mut Option<Start>,
) -> Result<Answer, Unanswered> {
    loop {
        let Some(bytes) = conn.recv().await.map_err(|e| e.to_string())? else {
            return Err("the worker closed the link".into());
        };
        match wire::decode(&bytes).map_err(|f| f.message)? {
            Frame::Hello(hello) if other_version(&hello).is_none() => {
                let decided = config.gate(Side::Accepted).decide(conn, &hello);
                if let ((true, Decision::Allow), Some(incarnation)) = (decided, hello.incarnation) {
                    let worker = worker_id(&conn.peer_id());
                    // So that it refuses an earlier start of that worker
                    // from its first answer on (protocol.md, section 2.5).
                    // A store that fails is tried again, and reported, once
                    // the mesh runs.
                    let heard = starts::hear(&config.driver, &config.starts, worker, incarnation);
                    // What a start that a known one passes says counts for
                    // nothing. It is told, as the mesh tells it, and ends.
                    if let Err(newest) = heard {
                        let refused = Frame::Refused(wire::Refused {
                            id: 0,
                            reason: RefusedReason::Superseded,
                            message: format!("start {newest} of this worker is known"),
                            incarnation: Some(newest),
                        });
                        if let Ok(bytes) = wire::encode(&refused) {
                            let _ = conn.send(bytes).await;
                        }
                        let why = format!(
                            "it is start {incarnation} of worker {worker}, and start {newest} is known"
                        );
                        return Err(Unanswered { why, passed: true });
                    }
                    *from = Some(Start {
                        worker,
                        incarnation,
                    });
                }
            }
            Frame::Joining(joining) => {
                let Some(from) = *from else {
                    return Err("this worker does not admit the one that answered".into());
                };
                let bounded = |r: &Report| {
                    r.on.as_ref()
                        .is_none_or(|on| on.len() <= wire::MAX_JOIN_ADDRESSES)
                };
                if joining.reports.len() > wire::MAX_REPORTS || !joining.reports.iter().all(bounded)
                {
                    return Err("its reports break the protocol".into());
                }
                return Ok(Answer::Joining(from, joining.reports));
            }
            // Only a worker this one admitted may let it in, move its state
            // aside or teach it a start: whoever else answers is no member.
            Frame::Admitted(_) if from.is_none() => {
                return Err("this worker does not admit the one that answered".into());
            }
            Frame::Admitted(admitted) => return Ok(Answer::Admitted(admitted, *from)),
            Frame::Refused(refused)
                if refused.reason == RefusedReason::Superseded && from.is_none() =>
            {
                return Err("one it does not admit says it was passed".into());
            }
            Frame::StartGone(_) if from.is_none() => {
                return Err("one it does not admit says a start left".into());
            }
            Frame::Refused(refused) => return Ok(Answer::Refused(refused)),
            Frame::StartGone(gone) => return Ok(Answer::Gone(gone.later)),
            // A hello of another version answers nothing.
            Frame::Hello(_) => {}
            // This link carries only answers: what else the peer sends
            // here, this worker cannot take. The peer hears so, and closes
            // the link (protocol.md, section 9.7).
            _ => {
                let refused = Frame::Refused(wire::Refused {
                    id: 0,
                    reason: RefusedReason::NotAnnounced,
                    message: "this link carries only the answers to what this worker asked".into(),
                    incarnation: None,
                });
                if let Ok(bytes) = wire::encode(&refused) {
                    let _ = conn.send(bytes).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
mod watch;

pub(crate) use watch::{successor, watch};
