//! Relayed links: how a worker reaches a member of its group that it has
//! no link to, through members that link to both.
//!
//! **Reachability.** A worker learns that it cannot link to a member when
//! opening the link opens no connection, to reach the member or to use it
//! as a relay. Its `links` state machine marks the member unlinked until
//! the next membership round, news of the member, or a direct link to it
//! that opens: the worker reaches it through relays meanwhile, and does
//! not dial it as a relay. Each worker
//! advertises, in its membership metadata (`via`), up to
//! [`relays::VIA_COUNT`] members that hold a direct link to it, or up to
//! [`relays::VIA_ALONE`] if it dialled every one of those links: a few
//! worker ids, whatever the size of the group.
//!
//! **Path choice.** [`noxerve_placement::relays::order`] ranks the
//! candidate relays for a destination from the `via` lists and this
//! worker's own links: those the destination lists that this worker links
//! to first, then those it links to that a listed link joins to one of
//! them, then its other links, and only then any it would dial. Whenever a listed path exists,
//! the first stream goes along it, however long a dial would take. One
//! attempt opens at most [`RELAY_TRIES`] streams and dials at most
//! [`DIALS`] members; a relay that passes the stream on orders its own
//! candidates alike, and dials the destination only after all of them.
//!
//! **The stream.** The worker sends [`Frame::RelayOpen`] to the relay,
//! naming the destination and the source by peer ID, and a hop limit. A
//! relay that links directly to the destination opens a
//! stream on that link; one that does not, and may still pass the stream
//! through another relay, does so through its own candidates. Each relay
//! joins the two streams and passes their bytes on. The two ends run the
//! end-to-end session of `noxerve_net::RelaySession` (TLS 1.3, pinned peer
//! IDs) inside the stream, then the frames of any link, hello and
//! admission first: the result is a [`Link`] like any other, pooled for the
//! destination, carrying calls, invocations, callables and state.
//!
//! **Giving up.** No deadline bounds an open. Each candidate is given up,
//! for the next, only on an event: its link or the stream closes, or
//! membership suspects it, declares it dead or sees it leave; the whole
//! attempt when membership does so of the destination, and, at a relay,
//! when the opener sends `relay-close` or its link closes. An open given
//! up before its answer sends `relay-close`, so the next hop gives up too
//! (`ends`).
//!
//! **Failover.** When a relay fails, the streams through it end, and so
//! does the relayed link: its open requests fail with `unavailable`. A call
//! whose function's law is `read-only` or `idempotent` is sent again,
//! through the next relay ([`Mesh::call_member`]); a `once` call is not.
//!
//! **Limits.** A worker relays only for admitted members of its group, to
//! members of its view, at most [`MAX_STREAMS`] streams at once and
//! [`MAX_STREAMS_PER_LINK`] from one link. Relay frames travel on direct
//! links only.
//!
//! **Flow control.** On each connection a stream crosses, the side that
//! receives its bytes grants the sender credit ([`Frame::RelayCredit`], and
//! the first grant in [`Frame::RelayOpened`]); the sender never has more
//! bytes out than it was granted, and a receiver closes a stream whose
//! sender sends more. A relay grants, for each direction of each stream it
//! passes on, only what its [`RelayLimits::window`] leaves after the bytes
//! of that direction it already holds: granted and not yet received,
//! waiting for the next hop's credit, or queued on the next hop's link and
//! not yet written. It reserves those two windows when it accepts a stream,
//! and refuses a stream with `busy` when the reservation would pass
//! [`RelayLimits::total`]. So a relay never holds more than a window per
//! direction and the total in all, and a fast sender behind a slow hop
//! waits for credit instead of filling the relay's memory. Every stream has
//! windows of its own, so one stream never waits for another's.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Weak;

use async_trait::async_trait;
use noxerve_net::{Carrier, RelaySession};
use noxerve_placement::relays::{self, Candidate, DIALS, RELAY_TRIES};

use self::ends::{Ends, Given, Opening, Pending, doubted, given_up};
use super::*;
use crate::wire::{
    META_PEER, META_VIA, META_VIA_DIALLED, RelayClose, RelayCredit, RelayData, RelayOpen,
    RelayOpened, RelayRefusal, RelayRefused,
};

/// How many relays a stream may pass through, by default.
pub(crate) const HOP_LIMIT: u8 = 2;

/// How often, at most, a worker announces a new `via` list.
const VIA_EVERY: Duration = Duration::from_secs(1);

/// How many streams a worker passes on at once.
pub(crate) const MAX_STREAMS: usize = 256;

/// How many of those may come from one link.
pub(crate) const MAX_STREAMS_PER_LINK: usize = 32;

/// The smallest window a worker accepts in [`RelayLimits`].
const MIN_WINDOW: usize = 1 << 10;

/// What a worker buffers for relayed streams, in bytes.
///
/// For each direction of each stream it passes on, a relay holds at most
/// `window` bytes, and it accepts a stream only while its two windows fit
/// in `total` next to the streams it passes on already. An end of a
/// relayed link holds at most `window` bytes it received and has not read.
/// By default, a window of 128 KiB and 64 MiB in all: room for every one
/// of the [`MAX_STREAMS`] streams a worker passes on at most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayLimits {
    pub(crate) window: usize,
    pub(crate) total: usize,
}

impl Default for RelayLimits {
    fn default() -> Self {
        RelayLimits {
            window: 128 << 10,
            total: 64 << 20,
        }
    }
}

impl RelayLimits {
    /// The default limits.
    pub fn new() -> Self {
        Self::default()
    }

    /// The most bytes of one direction of one stream that a relay holds,
    /// and that an end holds unread: 1 KiB at least. A stream moves at
    /// most a window per round trip of each hop.
    pub fn window(mut self, bytes: usize) -> Self {
        self.window = bytes;
        self
    }

    /// The most bytes a relay holds for all the streams it passes on: at
    /// least two windows, for one stream.
    pub fn total(mut self, bytes: usize) -> Self {
        self.total = bytes;
        self
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        if self.window < MIN_WINDOW {
            return Err(format!(
                "a relay window of {} bytes is below the minimum of {MIN_WINDOW}",
                self.window
            ));
        }
        if self.total < 2 * self.window {
            return Err(format!(
                "a relay total of {} bytes does not hold the two windows of one stream",
                self.total
            ));
        }
        Ok(())
    }
}

/// How a relayed link runs: over the direct link to `via`, opened by this
/// worker or by the other end.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hop {
    pub(crate) via: WorkerId,
    pub(crate) opened: bool,
}

/// A stream on a link: the link's id, the stream id its opener chose, and
/// whether this worker opened it.
type Key = (u64, u64, bool);

/// Why a stream was not opened.
type Refusal = (RelayRefusal, String);

/// What this worker does with a stream's bytes.
enum Entry {
    /// It ends the stream: the bytes go to the end-to-end session.
    End {
        tx: mpsc::UnboundedSender<Bytes>,
        end: Arc<EndShared>,
    },
    /// It passes the stream on: the bytes go to this other stream.
    Bridge { link: Arc<Link>, key: Key },
}

/// What [`Streams::remove`] took out.
enum Removed {
    Nothing,
    /// The end of a stream, to tell its session.
    End(Arc<EndShared>),
    /// The other half of a stream this worker passed on, to close.
    Bridge(Arc<Link>, Key),
}

/// The flow of bytes on one stream this worker passes on, on one of the
/// connections it crosses: the bytes that arrive there, and the bytes that
/// leave there.
struct Flow {
    /// The connection.
    link: Arc<Link>,
    /// Credit this worker gave the peer, not used yet.
    granted: usize,
    /// Credit the peer gave this worker, not used yet.
    credit: usize,
    /// Bytes that came in on the other half and wait for credit here.
    queue: VecDeque<Bytes>,
    queued: usize,
    /// Bytes queued on the link and not yet written to the connection.
    unwritten: usize,
}

impl Flow {
    fn new(link: Arc<Link>, granted: usize, credit: usize) -> Self {
        Flow {
            link,
            granted,
            credit,
            queue: VecDeque::new(),
            queued: 0,
            unwritten: 0,
        }
    }
}

struct Streams {
    entries: BTreeMap<Key, Entry>,
    /// The flows of the streams this worker passes on, by stream.
    flows: BTreeMap<Key, Flow>,
    /// Streams this worker opened and waits to hear about, and the credit
    /// the answer grants.
    opening: BTreeMap<Key, oneshot::Sender<Result<usize, Refusal>>>,
    /// Streams that came in and are not passed on yet: a `relay-close`
    /// from their opener ends the attempt.
    pending: BTreeMap<Key, Arc<Given>>,
    /// Streams passed on, and reserved for opens in progress.
    bridges: usize,
    /// The same, by the link the stream came in on.
    per_link: BTreeMap<u64, usize>,
    /// The bytes reserved for the windows of those streams.
    reserved: usize,
    limits: RelayLimits,
    /// The most bytes one direction of one stream held at once, and the
    /// most this worker reserved (tests only).
    #[cfg(test)]
    high: (usize, usize),
}

impl Streams {
    fn new(limits: RelayLimits) -> Self {
        Streams {
            entries: BTreeMap::new(),
            flows: BTreeMap::new(),
            opening: BTreeMap::new(),
            pending: BTreeMap::new(),
            bridges: 0,
            per_link: BTreeMap::new(),
            reserved: 0,
            limits,
            #[cfg(test)]
            high: (0, 0),
        }
    }

    /// What one stream reserves: a window each way.
    fn reservation(&self) -> usize {
        2 * self.limits.window
    }

    /// Reserves room for a stream that came in on link `incoming`, or
    /// says why there is none.
    fn reserve(&mut self, incoming: u64) -> Result<(), String> {
        let here = self.per_link.get(&incoming).copied().unwrap_or(0);
        if self.bridges >= MAX_STREAMS || here >= MAX_STREAMS_PER_LINK {
            return Err("this worker relays as many streams as it allows".into());
        }
        if self.reserved + self.reservation() > self.limits.total {
            return Err("this worker holds as many bytes for relayed streams as it allows".into());
        }
        self.bridges += 1;
        *self.per_link.entry(incoming).or_default() += 1;
        self.reserved += self.reservation();
        #[cfg(test)]
        {
            self.high.1 = self.high.1.max(self.reserved);
        }
        Ok(())
    }

    fn release(&mut self, incoming: u64) {
        self.bridges = self.bridges.saturating_sub(1);
        self.reserved = self.reserved.saturating_sub(self.reservation());
        if let Some(n) = self.per_link.get_mut(&incoming) {
            *n -= 1;
            if *n == 0 {
                self.per_link.remove(&incoming);
            }
        }
    }

    /// Removes the stream `key`, and its other half if this worker passes
    /// it on.
    fn remove(&mut self, key: Key) -> Removed {
        match self.entries.remove(&key) {
            None => Removed::Nothing,
            Some(Entry::End { end, .. }) => Removed::End(end),
            Some(Entry::Bridge { link, key: other }) => {
                self.entries.remove(&other);
                self.flows.remove(&key);
                self.flows.remove(&other);
                let incoming = if key.2 { other.0 } else { key.0 };
                self.release(incoming);
                Removed::Bridge(link, other)
            }
        }
    }

    /// The bytes of the direction that leaves on `out` that this worker
    /// holds, and the stream they come in on.
    fn held(&self, out: Key) -> Option<(usize, Key)> {
        let Some(Entry::Bridge { key: inn, .. }) = self.entries.get(&out) else {
            return None;
        };
        let leaving = self.flows.get(&out)?;
        let coming = self.flows.get(inn)?;
        Some((coming.granted + leaving.queued + leaving.unwritten, *inn))
    }

    #[cfg(test)]
    fn note(&mut self, out: Key) {
        if let Some((held, _)) = self.held(out) {
            self.high.0 = self.high.0.max(held);
        }
    }
}

/// One worker's relay state.
pub(crate) struct Relays {
    next_stream: AtomicU64,
    streams: Mutex<Streams>,
    limits: RelayLimits,
    /// One relayed open at a time per destination, until membership's
    /// verdict on it.
    pub(super) gates: Mutex<BTreeMap<WorkerId, Arc<tokio::sync::Mutex<()>>>>,
    /// The `via` list last announced, whether it names all of this
    /// worker's direct links, and when.
    via: Mutex<(String, bool, Option<u64>)>,
    /// What each member lists, and the members that list each member.
    listing: Mutex<Listing>,
    /// The opens that wait for membership's doubt of a worker.
    pub(crate) doubts: ends::Doubts,
    session: OnceLock<Arc<RelaySession>>,
    /// Whether this worker changes the bytes it passes on, to test that
    /// the ends notice.
    #[cfg(test)]
    tamper: AtomicBool,
    /// Whether this worker, as an end, sends without waiting for credit,
    /// to test that relays refuse it.
    #[cfg(test)]
    greedy: Arc<AtomicBool>,
}

impl Relays {
    pub(crate) fn new(limits: RelayLimits) -> Self {
        Relays {
            next_stream: AtomicU64::new(0),
            streams: Mutex::new(Streams::new(limits)),
            limits,
            gates: Mutex::new(BTreeMap::new()),
            via: Mutex::new((String::new(), false, None)),
            listing: Mutex::new(Listing::default()),
            doubts: ends::Doubts::default(),
            session: OnceLock::new(),
            #[cfg(test)]
            tamper: AtomicBool::new(false),
            #[cfg(test)]
            greedy: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The `via` list this worker announces, and whether it names all of
    /// its direct links.
    pub(crate) fn via(&self) -> (String, bool) {
        let via = self.via.lock().expect("via lock");
        (via.0.clone(), via.1)
    }

    /// Records that member `id` lists `via`: none once it is gone.
    pub(crate) fn list(&self, id: WorkerId, via: Vec<WorkerId>) {
        let mut l = self.listing.lock().expect("listing lock");
        for old in l.lists.remove(&id).unwrap_or_default() {
            if let Some(by) = l.by.get_mut(&old) {
                by.remove(&id);
                if by.is_empty() {
                    l.by.remove(&old);
                }
            }
        }
        for &to in &via {
            l.by.entry(to).or_default().insert(id);
        }
        if !via.is_empty() {
            l.lists.insert(id, via);
        }
    }

    /// The members that list `id`.
    fn listing(&self, id: WorkerId) -> Vec<WorkerId> {
        let l = self.listing.lock().expect("listing lock");
        l.by.get(&id)
            .map_or_else(Vec::new, |by| by.iter().copied().collect())
    }

    /// Makes this worker change the bytes it passes on (tests only).
    #[cfg(test)]
    pub(crate) fn set_tamper(&self, on: bool) {
        self.tamper.store(on, Ordering::Relaxed);
    }

    /// Makes this worker, as an end, send without waiting for credit
    /// (tests only).
    #[cfg(test)]
    pub(crate) fn set_greedy(&self, on: bool) {
        self.greedy.store(on, Ordering::Relaxed);
    }
}

/// Pairs of workers that refuse direct links with each other, to test
/// relaying.
#[cfg(test)]
static FORBIDDEN: Mutex<Vec<(PeerId, PeerId)>> = Mutex::new(Vec::new());

/// Makes `a` and `b` refuse direct links with each other (tests only).
#[cfg(test)]
pub(crate) fn forbid_direct(a: PeerId, b: PeerId) {
    FORBIDDEN.lock().expect("forbidden lock").push((a, b));
}

/// Lets `a` and `b` open direct links with each other again (tests only).
#[cfg(test)]
pub(crate) fn allow_direct(a: PeerId, b: PeerId) {
    let pair = |&(x, y): &(PeerId, PeerId)| (x, y) == (a, b) || (y, x) == (a, b);
    FORBIDDEN
        .lock()
        .expect("forbidden lock")
        .retain(|p| !pair(p));
}

/// Pairs of workers whose dials to each other never end, to test relaying.
#[cfg(test)]
static HUNG: Mutex<Vec<(PeerId, PeerId)>> = Mutex::new(Vec::new());

/// Makes every dial between `a` and `b` hang until whoever waits for it
/// gives up or the worker leaves, and refuses the link it opened (tests
/// only).
#[cfg(test)]
pub(crate) fn hang_direct(a: PeerId, b: PeerId) {
    HUNG.lock().expect("hung lock").push((a, b));
}

/// How many relays the streams some workers open may pass through, by
/// peer ID, to test relaying.
#[cfg(test)]
static HOP_LIMITS: Mutex<Vec<(PeerId, u8)>> = Mutex::new(Vec::new());

/// Sets how many relays the streams the worker `peer` opens may pass
/// through, from now on, and from its start if it has not started (tests
/// only).
#[cfg(test)]
pub(crate) fn set_hop_limit(peer: PeerId, hops: u8) {
    let mut limits = HOP_LIMITS.lock().expect("hop limits lock");
    limits.retain(|(p, _)| *p != peer);
    limits.push((peer, hops));
}

fn not_in_view(id: WorkerId) -> Failure {
    Failure::new(FailureKind::NotFound, format!("no worker {id} in the view"))
}

/// The failure a caller sees when no relay opened a stream.
fn refusal_failure((reason, message): Refusal, relay: WorkerId) -> Failure {
    let kind = match reason {
        RelayRefusal::Denied => FailureKind::Denied,
        RelayRefusal::Invalid => FailureKind::Invalid,
        _ => FailureKind::Unavailable,
    };
    Failure::new(
        kind,
        format!("worker {relay} did not relay ({reason}): {message}"),
    )
}

fn peer_of(bytes: &[u8]) -> Option<PeerId> {
    Some(PeerId(bytes.try_into().ok()?))
}

impl Mesh {
    /// How many relays the streams this worker opens may pass through.
    fn hop_limit(&self) -> u8 {
        #[cfg(test)]
        {
            let me = self.key.peer_id();
            let limits = HOP_LIMITS.lock().expect("hop limits lock");
            if let Some(&(_, hops)) = limits.iter().find(|(p, _)| *p == me) {
                return hops;
            }
        }
        HOP_LIMIT
    }

    /// Whether this worker refuses a direct link with `peer`. Only tests
    /// refuse any.
    pub(super) fn refuses_direct(&self, peer: &PeerId) -> bool {
        #[cfg(test)]
        {
            let me = self.key.peer_id();
            let pair = |&(a, b): &(PeerId, PeerId)| (a, b) == (me, *peer) || (b, a) == (me, *peer);
            FORBIDDEN.lock().expect("forbidden lock").iter().any(pair) || self.hangs_direct(peer)
        }
        #[cfg(not(test))]
        {
            let _ = peer;
            false
        }
    }

    /// Whether a dial from this worker to `peer` hangs (tests only).
    pub(super) fn hangs_direct(&self, peer: &PeerId) -> bool {
        #[cfg(test)]
        {
            let me = self.key.peer_id();
            (HUNG.lock().expect("hung lock").iter())
                .any(|&(a, b)| (a, b) == (me, *peer) || (b, a) == (me, *peer))
        }
        #[cfg(not(test))]
        {
            let _ = peer;
            false
        }
    }

    /// A link to worker `id` of this service: the pooled one, a direct
    /// one, or one through relays when no direct link can be opened. Fails
    /// at once for a worker that membership declared dead or gone: nobody
    /// is asked for a way to it.
    pub(crate) async fn member_link(self: &Arc<Self>, id: WorkerId) -> Result<Arc<Link>, Failure> {
        if let Some(link) = self.pool.lock().expect("pool lock").get(&id)
            && !link.is_closed()
        {
            return Ok(link.clone());
        }
        let status = self.with_membership(|m| m.status(id)).flatten();
        if status.is_some_and(|s| !s.in_view()) {
            return Err(not_in_view(id));
        }
        let tries = matches!(
            self.step_links(links::Input::Direct(id))[..],
            [links::Output::Direct(_, true)]
        );
        let direct = if !tries {
            Failure::new(
                FailureKind::Unavailable,
                format!("no direct link to worker {id}"),
            )
        } else {
            match self.reach_member(id).await {
                Ok(link) => {
                    self.step_links(links::Input::DirectFailed(id, false));
                    return Ok(link);
                }
                Err(u) if u.failure.kind == FailureKind::NotFound => return Err(u.failure),
                Err(u) => {
                    if u.unreachable {
                        self.step_links(links::Input::DirectFailed(id, true));
                    }
                    u.failure
                }
            }
        };
        self.relayed_link(id, direct).await
    }

    /// Calls `function` on worker `target` of this service, with no key.
    /// If the link is relayed and a relay fails during the call, a
    /// function whose law allows it (`repeat`) is called again through the
    /// next relay; a `once` function is not. `sent` is set as soon as the
    /// call goes out on a link: until then it has surely not run.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call_member(
        self: &Arc<Self>,
        target: WorkerId,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        presenting: Option<&crate::credentials::Presenting>,
        deadline: Deadline,
        repeat: bool,
        pedigree: Option<&crate::pedigree::Pedigree>,
        sent: &mut bool,
    ) -> Answer {
        let mut handles = Some(handles);
        let mut tries = 0;
        loop {
            let link = match self.driver.within(deadline, self.member_link(target)).await {
                Ok(link) => link?,
                Err(_) => {
                    return Err(Failure::new(
                        FailureKind::Timeout,
                        format!("the deadline passed before a link to worker {target} opened"),
                    ));
                }
            };
            *sent = true;
            tries += 1;
            let again = repeat && link.relayed && tries < RELAY_TRIES;
            // Callables in the arguments go with the last attempt; the
            // others pass copies.
            let these = if again {
                handles
                    .as_ref()
                    .map(|h| h.iter().map(Handle::duplicate).collect())
            } else {
                handles.take()
            }
            .unwrap_or_default();
            let answer = link
                .call(
                    function,
                    args.clone(),
                    these,
                    None,
                    presenting,
                    deadline,
                    repeat,
                    pedigree,
                )
                .await;
            match answer {
                Err(f)
                    if again
                        && f.kind == FailureKind::Unavailable
                        && link.is_closed()
                        && !self.driver.passed(deadline) => {}
                other => return other,
            }
        }
    }

    /// The peer ID that membership gives for worker `id`.
    fn member_peer(&self, id: WorkerId) -> Option<PeerId> {
        let peer: PeerId = self
            .with_membership(|m| m.member(id)?.meta.get(META_PEER).cloned())
            .flatten()?
            .parse()
            .ok()?;
        (worker_id(&peer) == id).then_some(peer)
    }

    /// The members that worker `id` lists as holding a direct link to it.
    fn member_via(&self, id: WorkerId) -> Vec<WorkerId> {
        self.with_membership(|m| m.member(id)?.meta.get(META_VIA).cloned())
            .flatten()
            .map(|via| via.split(' ').filter_map(|w| w.parse().ok()).collect())
            .unwrap_or_default()
    }

    /// The relays to try for `to`, best first, leaving out `exclude`, for a
    /// path that may still pass through `relays` of them
    /// ([`relays::order`]).
    fn relay_candidates(&self, to: WorkerId, exclude: &[WorkerId], relays: u8) -> Vec<Candidate> {
        let domain = [self.service.as_bytes(), b"/relay"].concat();
        let known = Known {
            mesh: self,
            linked: self.direct_links(),
            unlinked: self.unlinked(),
            no_path: self.no_path(to, relays),
        };
        let view = self.view();
        relays::order(
            &self.salt, &domain, &view, self.me, to, exclude, relays, &known,
        )
    }

    /// Marks `relay` as having no path to `to` over `hops` relays if it
    /// answered a stream for `to` with those hops that `to` is unreachable:
    /// the next attempt tries it after the other relays. The mark holds
    /// while what `to` lists stays as it is now.
    fn no_path_through(&self, relay: WorkerId, to: WorkerId, hops: u8, refusal: &Refusal) {
        if refusal.0 == RelayRefusal::Unreachable {
            let via = self.member_via(to);
            self.step_links(links::Input::NoPath {
                relay,
                to,
                hops,
                via,
            });
        }
    }

    /// What membership said of member `id`: a mark of a relay with no path
    /// to it ends once it lists other members.
    pub(super) fn relay_member_news(&self, id: WorkerId) {
        let via = self.member_via(id);
        self.relays.list(id, via.clone());
        self.step_links(links::Input::Via(id, via));
        // News of the member: a direct link to it is worth a try again.
        self.step_links(links::Input::News(id));
    }

    /// Whether member `id` says its `via` names all its direct links.
    fn member_dialled(&self, id: WorkerId) -> bool {
        self.with_membership(|m| m.member(id)?.meta.get(META_VIA_DIALLED).cloned())
            .flatten()
            .is_some_and(|all| all == "1")
    }

    /// The members this worker holds an open direct link to, pooled or not.
    fn direct_links(&self) -> BTreeSet<WorkerId> {
        let open = |l: &&Arc<Link>| !l.relayed && !l.is_closed() && l.is_member();
        let mut held: BTreeSet<WorkerId> = (self.pool.lock().expect("pool lock").values())
            .filter(open)
            .map(|l| l.worker)
            .collect();
        held.extend(
            (self.links.lock().expect("links lock").values())
                .filter(open)
                .map(|l| l.worker),
        );
        held
    }

    /// The direct link to `relay`, to pass a stream through it: `None` if
    /// one of `ends` came first, and the attempt is over. A member that
    /// cannot be reached is unlinked; one that membership doubts meanwhile
    /// is passed over.
    async fn relay_link(
        self: &Arc<Self>,
        relay: WorkerId,
        ends: &Ends<'_>,
    ) -> Option<Result<Arc<Link>, Failure>> {
        match self
            .unless(&ends.and(None, relay), self.reach_member(relay))
            .await
        {
            Some(Ok(link)) => Some(Ok(link)),
            Some(Err(u)) => {
                if u.unreachable {
                    self.step_links(links::Input::DirectFailed(relay, true));
                }
                Some(Err(u.failure))
            }
            None if self.ended(ends) => None,
            None => Some(Err(doubted(relay))),
        }
    }

    /// An open direct link to worker `id`, pooled or not: never a relayed
    /// one, and no dial.
    fn held_link(&self, id: WorkerId) -> Option<Arc<Link>> {
        let open = |l: &Arc<Link>| l.worker == id && !l.relayed && !l.is_closed();
        if let Some(link) = self.pool.lock().expect("pool lock").get(&id)
            && open(link)
        {
            return Some(link.clone());
        }
        (self.links.lock().expect("links lock").values())
            .find(|l| open(l) && l.is_member())
            .cloned()
    }

    /// A direct link to worker `id`: one that is open, or a new one, never
    /// a relayed one (tests only).
    #[cfg(test)]
    pub(crate) async fn direct_link(self: &Arc<Self>, id: WorkerId) -> Result<Arc<Link>, Failure> {
        self.reach_member(id).await.map_err(|u| u.failure)
    }

    /// A direct link to worker `id`: one that is open, or a new one, never
    /// a relayed one. A failure says whether the member cannot be reached.
    async fn reach_member(self: &Arc<Self>, id: WorkerId) -> Result<Arc<Link>, Unreached> {
        if let Some(link) = self.held_link(id) {
            return Ok(link);
        }
        let not_now = |failure| Unreached {
            failure,
            unreachable: false,
        };
        let addr = self
            .with_membership(|m| {
                m.member(id)
                    .filter(|m| m.status.in_view())
                    .map(|m| m.addr.to_string())
            })
            .flatten();
        let addr = addr.ok_or_else(|| not_now(not_in_view(id)))?;
        let link = self.reach(&addr).await?;
        if link.worker != id {
            return Err(not_now(Failure::new(
                FailureKind::Unavailable,
                format!("{addr} is now worker {}, not {id}", link.worker),
            )));
        }
        Ok(link)
    }

    fn relay_session(&self) -> Result<Arc<RelaySession>, Failure> {
        if let Some(session) = self.relays.session.get() {
            return Ok(session.clone());
        }
        let session = RelaySession::new(&self.key)
            .map_err(|e| Failure::new(FailureKind::Failed, e.to_string()))?;
        Ok(self
            .relays
            .session
            .get_or_init(|| Arc::new(session))
            .clone())
    }

    /// Opens a relayed link to worker `to`; `direct` is why no direct link
    /// could be opened.
    async fn relayed_link(
        self: &Arc<Self>,
        to: WorkerId,
        direct: Failure,
    ) -> Result<Arc<Link>, Failure> {
        let Some(peer) = self.member_peer(to) else {
            return Err(direct);
        };
        let gate = self
            .relays
            .gates
            .lock()
            .expect("gates lock")
            .entry(to)
            .or_default()
            .clone();
        let _turn = gate.lock().await;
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
            budget.opened += 1;
            let through = ends.and(Some(&first), relay);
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
                    match self.greeted(&link).await {
                        Ok(()) => return Ok(link),
                        Err(f) => answered = Some(f),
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
    async fn shake(
        &self,
        handshake: impl Future<Output = Result<Box<dyn Connection>, LinkError>>,
        ends: &Ends<'_>,
    ) -> Result<Box<dyn Connection>, LinkError> {
        match self.unless(ends, handshake).await {
            Some(result) => result,
            None => Err(LinkError::Handshake(given_up(ends.given))),
        }
    }

    /// Pools `link` as the link to its member. Of two relayed links
    /// between the same two workers, both keep the one opened by the
    /// worker with the smaller peer ID, so that both use the same path.
    pub(crate) fn pool_member(&self, link: &Arc<Link>) {
        // A direct link opened, whichever side opened it: the member is
        // linked again.
        if !link.relayed {
            self.step_links(links::Input::DirectFailed(link.worker, false));
        }
        self.step_links(links::Input::Linked(link.worker));
        let opener = |l: &Link| if l.opened { self.key.peer_id() } else { l.peer };
        let mut pool = self.pool.lock().expect("pool lock");
        let replace = match pool.get(&link.worker) {
            Some(old) if Arc::ptr_eq(old, link) => false,
            // Two relayed links between the same pair: both ends keep the
            // one the smaller peer ID opened.
            Some(old) if old.relayed && link.relayed && !old.is_closed() => {
                opener(link) < opener(old)
            }
            // Otherwise the newest link serves the worker.
            _ => true,
        };
        if replace {
            let old = pool.insert(link.worker, link.clone());
            drop(pool);
            // An old link from another start of the worker leads to a
            // process that is gone, after a restart with the same key: it
            // closes at once. One from the same start stays open.
            if let Some(old) = old.filter(|o| {
                !Arc::ptr_eq(o, link) && !o.is_closed() && o.incarnation() != link.incarnation()
            }) {
                old.conn.abort();
            }
        }
    }

    /// Registers this worker as the end of stream `key` on `link`, with
    /// `credit` from the peer. It grants the peer a window, which the
    /// caller announces.
    fn stream_end(self: &Arc<Self>, link: &Arc<Link>, key: Key, credit: usize) -> StreamEnd {
        let (tx, rx) = mpsc::unbounded_channel();
        let window = self.relays.limits.window;
        let end = Arc::new(EndShared {
            link: link.clone(),
            key,
            window,
            flow: Mutex::new(EndFlow {
                granted: window,
                unread: 0,
                credit,
                outbox: VecDeque::new(),
                closed: false,
            }),
            drained: Notify::new(),
            #[cfg(test)]
            greedy: self.relays.greedy.clone(),
        });
        self.relays
            .streams
            .lock()
            .expect("streams lock")
            .entries
            .insert(
                key,
                Entry::End {
                    tx,
                    end: end.clone(),
                },
            );
        StreamEnd {
            mesh: Arc::downgrade(self),
            end,
            rx: tokio::sync::Mutex::new(rx),
        }
    }

    /// Opens a stream towards `to` on `link` and waits for the answer: the
    /// stream, and the credit the next hop granted; or until one of `ends`
    /// comes first. A refusal says whether the next hop sent it: one made
    /// here, for a link that closed or an attempt given up, says nothing of
    /// its paths. An open given up, here or by whoever waits for it, sends
    /// `relay-close`, so that the next hop gives up too.
    async fn open_stream(
        &self,
        link: &Arc<Link>,
        to: &PeerId,
        from: &PeerId,
        hops: u8,
        ends: &Ends<'_>,
    ) -> Result<(Key, usize), (Refusal, bool)> {
        let stream = self.relays.next_stream.fetch_add(1, Ordering::Relaxed) + 1;
        let key = (link.id, stream, true);
        let (tx, rx) = oneshot::channel();
        self.relays
            .streams
            .lock()
            .expect("streams lock")
            .opening
            .insert(key, tx);
        let open = Frame::RelayOpen(RelayOpen {
            stream,
            to: to.as_bytes().to_vec(),
            from: from.as_bytes().to_vec(),
            hops,
        });
        let mut opening = Opening {
            mesh: self,
            link,
            key,
            answered: false,
        };
        let answer = match link.post(&open) {
            Err(f) => Err(((RelayRefusal::Unreachable, f.message), false)),
            Ok(()) => match self.unless(ends, rx).await {
                Some(Ok(answer)) => {
                    opening.answered = true;
                    answer.map_err(|refusal| (refusal, true))
                }
                Some(Err(_)) => Err(((RelayRefusal::Unreachable, "the link closed".into()), false)),
                // Whatever the answer, the stream is not used.
                None => Err(((RelayRefusal::Unreachable, given_up(ends.given)), false)),
            },
        };
        drop(opening);
        answer.map(|credit| (key, credit))
    }

    /// Handles a relay frame that arrived on `link`.
    pub(super) fn relay_frame(self: &Arc<Self>, link: &Arc<Link>, frame: Frame) {
        // Relay frames travel on direct links only.
        if link.relayed {
            return;
        }
        match frame {
            Frame::RelayOpen(open) => {
                // Until it is passed on or refused, the open ends when its
                // opener gives up: with `relay-close`, which may come
                // before the open is under way, or as its link closes.
                let given = Arc::new(Given::default());
                let key = (link.id, open.stream, false);
                (self.relays.streams.lock().expect("streams lock"))
                    .pending
                    .insert(key, given.clone());
                let mesh = self.clone();
                let link = link.clone();
                self.driver.spawn(async move {
                    let _pending = Pending { mesh: &mesh, key };
                    if link.is_closed() {
                        given.up();
                    }
                    mesh.relay_open(link, open, &given).await;
                });
            }
            Frame::RelayOpened(RelayOpened { stream, credit }) => {
                let credit = usize::try_from(credit).unwrap_or(usize::MAX);
                self.answer_open((link.id, stream, true), Ok(credit));
            }
            Frame::RelayRefused(RelayRefused {
                stream,
                reason,
                message,
            }) => {
                self.answer_open((link.id, stream, true), Err((reason, message)));
            }
            Frame::RelayData(RelayData {
                stream,
                opener,
                data,
            }) => self.relay_data((link.id, stream, !opener), data),
            Frame::RelayCredit(RelayCredit {
                stream,
                opener,
                bytes,
            }) => {
                let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
                self.relay_credit((link.id, stream, !opener), bytes);
            }
            Frame::RelayClose(RelayClose { stream, opener }) => {
                self.close_stream((link.id, stream, !opener));
            }
            _ => {}
        }
    }

    fn answer_open(&self, key: Key, answer: Result<usize, Refusal>) {
        let waiter = self
            .relays
            .streams
            .lock()
            .expect("streams lock")
            .opening
            .remove(&key);
        if let Some(waiter) = waiter {
            let _ = waiter.send(answer);
        }
    }

    /// Bytes of stream `key`: to the session, or on to the other stream,
    /// within the credit this worker granted.
    fn relay_data(self: &Arc<Self>, key: Key, data: Vec<u8>) {
        let mut streams = self.relays.streams.lock().expect("streams lock");
        let other = match streams.entries.get(&key) {
            None => return,
            Some(Entry::End { tx, end }) => {
                let (tx, end) = (tx.clone(), end.clone());
                drop(streams);
                if end.arrive(&tx, data).is_err() {
                    self.abort_stream(key);
                }
                return;
            }
            Some(Entry::Bridge { key: other, .. }) => *other,
        };
        let Some(coming) = streams.flows.get_mut(&key) else {
            return;
        };
        if data.len() > coming.granted {
            // More than this worker granted: the sender broke the rules.
            drop(streams);
            return self.abort_stream(key);
        }
        coming.granted -= data.len();
        #[cfg(test)]
        let data = {
            let mut data = data;
            if self.relays.tamper.load(Ordering::Relaxed)
                && let Some(last) = data.last_mut()
            {
                *last ^= 1;
            }
            data
        };
        if data.is_empty() {
            return;
        }
        let Some(leaving) = streams.flows.get_mut(&other) else {
            return;
        };
        leaving.queued += data.len();
        leaving.queue.push_back(Bytes::from(data));
        #[cfg(test)]
        streams.note(other);
        if !self.pump(&mut streams, other) {
            drop(streams);
            self.abort_stream(key);
        }
    }

    /// Credit for stream `key`: more bytes may leave on it.
    fn relay_credit(self: &Arc<Self>, key: Key, bytes: usize) {
        let mut streams = self.relays.streams.lock().expect("streams lock");
        match streams.entries.get(&key) {
            None => {}
            Some(Entry::End { end, .. }) => {
                let end = end.clone();
                drop(streams);
                if end.add_credit(bytes).is_err() {
                    self.abort_stream(key);
                }
            }
            Some(Entry::Bridge { .. }) => {
                if let Some(flow) = streams.flows.get_mut(&key) {
                    flow.credit = flow.credit.saturating_add(bytes);
                }
                if !self.pump(&mut streams, key) {
                    drop(streams);
                    self.abort_stream(key);
                }
            }
        }
    }

    /// Passes on, on stream `key`, as many of the bytes waiting there as
    /// its credit allows. False if the link is closed.
    fn pump(self: &Arc<Self>, streams: &mut Streams, key: Key) -> bool {
        let Some(flow) = streams.flows.get_mut(&key) else {
            return true;
        };
        while flow.credit > 0
            && let Some(front) = flow.queue.front_mut()
        {
            let n = front.len().min(flow.credit);
            let piece = front.split_to(n);
            if front.is_empty() {
                flow.queue.pop_front();
            }
            flow.credit -= n;
            flow.queued -= n;
            flow.unwritten += n;
            let mesh = Arc::downgrade(self);
            let written: Written = Box::new(move || {
                if let Some(mesh) = mesh.upgrade() {
                    mesh.relay_written(key, n);
                }
            });
            let frame = Frame::RelayData(RelayData {
                stream: key.1,
                opener: key.2,
                data: piece.to_vec(),
            });
            if flow.link.post_then(&frame, Some(written)).is_err() {
                return false;
            }
        }
        true
    }

    /// `n` bytes that left on stream `key` were written: the sender on the
    /// other half may send that many more, once they add up to half a
    /// window.
    fn relay_written(&self, key: Key, n: usize) {
        let mut streams = self.relays.streams.lock().expect("streams lock");
        let Some(flow) = streams.flows.get_mut(&key) else {
            return;
        };
        flow.unwritten = flow.unwritten.saturating_sub(n);
        let window = streams.limits.window;
        let Some((held, inn)) = streams.held(key) else {
            return;
        };
        let more = window.saturating_sub(held);
        if more == 0 || more < window / 2 {
            return;
        }
        let Some(coming) = streams.flows.get_mut(&inn) else {
            return;
        };
        coming.granted += more;
        let _ = coming.link.post(&Frame::RelayCredit(RelayCredit {
            stream: inn.1,
            opener: inn.2,
            bytes: more as u64,
        }));
    }

    /// Stream `key` broke the rules: close it on both sides.
    fn abort_stream(&self, key: Key) {
        let link = self.links.lock().expect("links lock").get(&key.0).cloned();
        if let Some(link) = link {
            let _ = link.post(&Frame::RelayClose(RelayClose {
                stream: key.1,
                opener: key.2,
            }));
        }
        self.close_stream(key);
    }

    /// Stream `key` ended: forget it, and close its other half.
    fn close_stream(&self, key: Key) {
        let removed = {
            let mut streams = self.relays.streams.lock().expect("streams lock");
            // The opener gave up on a stream still being passed on.
            if let Some(given) = streams.pending.remove(&key) {
                given.up();
            }
            streams.remove(key)
        };
        finish_removed(removed);
    }

    /// Link `id` closed: every stream on it ends, and the streams it was
    /// joined to close.
    pub(super) fn relay_closed(&self, id: u64) {
        let removed = {
            let mut streams = self.relays.streams.lock().expect("streams lock");
            streams.opening.retain(|key, _| key.0 != id);
            streams.pending.retain(|key, given| {
                // Its opener's link closed: as from a `relay-close`.
                if key.0 == id {
                    given.up();
                }
                key.0 != id
            });
            let keys: Vec<Key> = streams
                .entries
                .keys()
                .filter(|key| key.0 == id)
                .copied()
                .collect();
            keys.into_iter()
                .map(|key| streams.remove(key))
                .collect::<Vec<_>>()
        };
        for removed in removed {
            finish_removed(removed);
        }
    }

    /// A member asks this worker to open a stream: end it here, or pass it
    /// on.
    async fn relay_open(self: &Arc<Self>, link: Arc<Link>, open: RelayOpen, given: &Given) {
        let stream = open.stream;
        let key = (link.id, stream, false);
        let refuse = |reason: RelayRefusal, message: String| {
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
            let handshake = session.accept(Box::new(carrier), Some(from));
            let ends = Ends {
                links: vec![&link],
                doubts: vec![worker_id(&from), link.worker],
                given: Some(given),
            };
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
        // membership doubts it, the end or the opener; or the opener gives
        // up. No deadline decides it.
        let ends = Ends {
            links: vec![&link],
            doubts: vec![worker_id(&from), to_worker],
            given: Some(given),
        };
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
        loop {
            let next = if let Some(held) =
                end.take_if(|held| held.is_some() || candidates.peek().is_none())
            {
                match held {
                    Some(next) => next,
                    None if self.unlinked().contains(&to_worker) => continue,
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
                if !budget.admits(&c) {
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
            let through = ends.and(Some(&next), next.worker);
            match self.open_stream(&next, &to, &from, hops, &through).await {
                Ok((next_key, credit)) => {
                    opened = Some((next, next_key, credit));
                    break;
                }
                Err((refusal, sent)) => {
                    if sent && next.worker != to_worker {
                        self.no_path_through(next.worker, to_worker, hops, &refusal);
                    }
                    last = refusal;
                }
            }
        }
        let mut streams = self.relays.streams.lock().expect("streams lock");
        match opened {
            // Given up meanwhile, the stream is not used. The lock orders
            // this with a `relay-close` for it.
            Some((next, next_key, credit))
                if !link.is_closed() && !next.is_closed() && !given.is_up() =>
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
    }

    /// Recomputes the `via` list, and announces it when it changed: up to
    /// [`relays::VIA_COUNT`] members with a direct link to this worker, chosen by a
    /// rendezvous score keyed by this worker; up to [`relays::VIA_ALONE`]
    /// if this worker dialled every one of those links.
    pub(super) fn refresh_via(self: &Arc<Self>) {
        let view = self.view();
        let (direct, accepted) = {
            let pool = self.pool.lock().expect("pool lock");
            let direct: Vec<&Arc<Link>> = (pool.values())
                .filter(|l| {
                    !l.relayed && !l.is_closed() && l.is_member() && view.contains(l.worker)
                })
                .collect();
            let accepted = direct.iter().any(|l| l.dialed.get().is_none());
            (
                direct.iter().map(|l| l.worker).collect::<Vec<_>>(),
                accepted,
            )
        };
        let n = relays::via_count(direct.len(), accepted);
        // Whether it dialled every link it holds; the flag goes in the
        // same announce as the list.
        let all = !accepted;
        let domain = [self.service.as_bytes(), b"/via"].concat();
        let mut chosen = noxerve_placement::place(
            &self.salt,
            &View::new(0, direct),
            &domain,
            &self.me.to_be_bytes(),
            n,
        );
        chosen.sort_unstable();
        let text = chosen
            .iter()
            .map(|w| w.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        {
            let mut via = self.relays.via.lock().expect("via lock");
            let now = self.driver.now();
            let every = crate::machines::pacer::ticks(VIA_EVERY);
            if (via.0 == text && via.1 == all) || via.2.is_some_and(|t| now - t < every) {
                return;
            }
            *via = (text, all, Some(now));
        }
        self.publish_meta();
    }
}

/// What one attempt to open a relayed stream has spent: streams opened, and
/// members dialled to pass it through.
#[derive(Default)]
struct Budget {
    opened: usize,
    dials: usize,
}

impl Budget {
    /// Whether `c` may still be tried; a dial it needs counts.
    fn admits(&mut self, c: &Candidate) -> bool {
        if self.opened == RELAY_TRIES || (c.dial && self.dials == DIALS) {
            return false;
        }
        self.dials += usize::from(c.dial);
        true
    }
}

/// What a worker knows of links as it orders relays.
struct Known<'a> {
    mesh: &'a Mesh,
    linked: BTreeSet<WorkerId>,
    unlinked: BTreeSet<WorkerId>,
    /// The relays that answered lately that they have no path to the
    /// member the order is for.
    no_path: BTreeSet<WorkerId>,
}

impl relays::Links for Known<'_> {
    fn via(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.mesh.member_via(worker)
    }
    fn linked(&self, worker: WorkerId) -> bool {
        self.linked.contains(&worker)
    }
    fn unlinked(&self, worker: WorkerId) -> bool {
        self.unlinked.contains(&worker)
    }
    fn no_path(&self, relay: WorkerId, _: WorkerId) -> bool {
        self.no_path.contains(&relay)
    }
    fn held(&self) -> Vec<WorkerId> {
        self.linked.iter().copied().collect()
    }
    fn dialled(&self, worker: WorkerId) -> bool {
        self.mesh.member_dialled(worker)
    }
    fn listing(&self, worker: WorkerId) -> Vec<WorkerId> {
        self.mesh.relays.listing(worker)
    }
}

/// What each member lists, and the members that list each member, kept as
/// membership announces them, so that an order finds the members that list
/// its end without reading every member's records.
#[derive(Default)]
struct Listing {
    lists: BTreeMap<WorkerId, Vec<WorkerId>>,
    by: BTreeMap<WorkerId, BTreeSet<WorkerId>>,
}

/// Tells whatever `remove` took out that its stream ended.
fn finish_removed(removed: Removed) {
    match removed {
        Removed::Nothing => {}
        Removed::End(end) => end.close(),
        Removed::Bridge(link, other) => {
            let _ = link.post(&Frame::RelayClose(RelayClose {
                stream: other.1,
                opener: other.2,
            }));
        }
    }
}

/// The flow of bytes at this worker's end of a relayed stream.
struct EndFlow {
    /// Credit this worker gave the peer, not used yet.
    granted: usize,
    /// Bytes received that the session has not read.
    unread: usize,
    /// Credit the peer gave this worker, not used yet.
    credit: usize,
    /// The session's bytes that wait for credit.
    outbox: VecDeque<Bytes>,
    /// The stream ended.
    closed: bool,
}

/// This worker's end of a relayed stream, as the mesh and the session's
/// carrier share it.
struct EndShared {
    link: Arc<Link>,
    key: Key,
    window: usize,
    flow: Mutex<EndFlow>,
    /// Woken when the outbox empties or the stream ends.
    drained: Notify,
    /// Sends without waiting for credit (tests only).
    #[cfg(test)]
    greedy: Arc<AtomicBool>,
}

impl EndShared {
    /// Bytes from the peer, within the credit this worker granted.
    fn arrive(&self, tx: &mpsc::UnboundedSender<Bytes>, data: Vec<u8>) -> Result<(), ()> {
        let mut flow = self.flow.lock().expect("flow lock");
        if data.len() > flow.granted {
            return Err(());
        }
        flow.granted -= data.len();
        flow.unread += data.len();
        let _ = tx.send(Bytes::from(data));
        Ok(())
    }

    /// The session read `n` bytes: grant them again, once they add up to
    /// half a window.
    fn read(&self, n: usize) {
        let mut flow = self.flow.lock().expect("flow lock");
        flow.unread = flow.unread.saturating_sub(n);
        let more = self.window.saturating_sub(flow.granted + flow.unread);
        if flow.closed || more == 0 || more < self.window / 2 {
            return;
        }
        flow.granted += more;
        let _ = self.link.post(&Frame::RelayCredit(RelayCredit {
            stream: self.key.1,
            opener: self.key.2,
            bytes: more as u64,
        }));
    }

    fn add_credit(&self, bytes: usize) -> Result<(), ()> {
        let mut flow = self.flow.lock().expect("flow lock");
        flow.credit = flow.credit.saturating_add(bytes);
        self.pump(&mut flow)
    }

    /// Sends as much of the outbox as the credit allows.
    fn pump(&self, flow: &mut EndFlow) -> Result<(), ()> {
        #[cfg(test)]
        if self.greedy.load(Ordering::Relaxed) {
            flow.credit = usize::MAX;
        }
        while flow.credit > 0
            && let Some(front) = flow.outbox.front_mut()
        {
            let n = front.len().min(flow.credit);
            let piece = front.split_to(n);
            if front.is_empty() {
                flow.outbox.pop_front();
            }
            flow.credit -= n;
            let frame = Frame::RelayData(RelayData {
                stream: self.key.1,
                opener: self.key.2,
                data: piece.to_vec(),
            });
            if self.link.post(&frame).is_err() {
                flow.closed = true;
                self.drained.notify_waiters();
                return Err(());
            }
        }
        if flow.outbox.is_empty() {
            self.drained.notify_waiters();
        }
        Ok(())
    }

    /// The stream ended.
    fn close(&self) {
        self.flow.lock().expect("flow lock").closed = true;
        self.drained.notify_waiters();
    }
}

/// This worker's end of a relayed stream, as the session's carrier.
struct StreamEnd {
    mesh: Weak<Mesh>,
    end: Arc<EndShared>,
    rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Bytes>>,
}

impl StreamEnd {
    fn finish(&self) {
        {
            let mut flow = self.end.flow.lock().expect("flow lock");
            if flow.closed {
                return;
            }
            flow.closed = true;
        }
        self.end.drained.notify_waiters();
        if let Some(mesh) = self.mesh.upgrade() {
            mesh.relays
                .streams
                .lock()
                .expect("streams lock")
                .entries
                .remove(&self.end.key);
        }
        let _ = self.end.link.post(&Frame::RelayClose(RelayClose {
            stream: self.end.key.1,
            opener: self.end.key.2,
        }));
    }
}

#[async_trait]
impl Carrier for StreamEnd {
    fn send(&self, chunk: Bytes) -> Result<(), LinkError> {
        let mut flow = self.end.flow.lock().expect("flow lock");
        if flow.closed {
            return Err(LinkError::Closed);
        }
        flow.outbox.push_back(chunk);
        self.end.pump(&mut flow).map_err(|()| LinkError::Closed)
    }

    async fn ready(&self) {
        loop {
            let drained = self.end.drained.notified();
            tokio::pin!(drained);
            drained.as_mut().enable();
            {
                let flow = self.end.flow.lock().expect("flow lock");
                if flow.closed || flow.outbox.is_empty() {
                    return;
                }
            }
            drained.await;
        }
    }

    async fn recv(&self) -> Option<Bytes> {
        let chunk = self.rx.lock().await.recv().await?;
        self.end.read(chunk.len());
        Some(chunk)
    }

    fn close(&self) {
        self.finish();
    }
}

impl Drop for StreamEnd {
    fn drop(&mut self) {
        self.finish();
    }
}

mod ends;
#[cfg(test)]
mod listed;
#[cfg(test)]
mod probes;

#[cfg(test)]
// The tests act as programs do: they start tasks and wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests {
    use std::sync::atomic::AtomicI64;

    use super::*;
    use crate::{Functions, Law, Reply, Worker};

    mod admission;

    /// How many times each worker ran each counted function.
    #[derive(Default)]
    struct Counts {
        charges: AtomicI64,
        slow: AtomicI64,
        slow_once: AtomicI64,
    }

    fn functions(counts: Arc<Counts>) -> Functions {
        let (c1, c2, c3) = (counts.clone(), counts.clone(), counts);
        Functions::new()
            .add_with("t.whoami", Law::ReadOnly, |req| async move {
                Ok(Reply::new(Value::Int(req.worker.id() as i64)))
            })
            .add_with("t.echo", Law::ReadOnly, |req| async move {
                Ok(Reply::new(req.arg(0)?.clone()))
            })
            .add("t.charge", move |_req| {
                let counts = c1.clone();
                async move {
                    let n = counts.charges.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(Reply::new(Value::Int(n)))
                }
            })
            .add_with("t.slow", Law::ReadOnly, move |req| {
                let counts = c2.clone();
                async move {
                    counts.slow.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    Ok(Reply::new(Value::Int(req.worker.id() as i64)))
                }
            })
            .add("t.slow-once", move |req| {
                let counts = c3.clone();
                async move {
                    counts.slow_once.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    Ok(Reply::new(Value::Int(req.worker.id() as i64)))
                }
            })
            .add_with("t.counter", Law::Idempotent, |req| async move {
                let count = Arc::new(AtomicI64::new(0));
                let callable = req.worker.callable(move |_| {
                    let count = count.clone();
                    async move {
                        Ok(Reply::new(Value::Int(
                            count.fetch_add(1, Ordering::SeqCst) + 1,
                        )))
                    }
                })?;
                Ok(Reply::callable(callable))
            })
    }

    pub(super) struct Member {
        pub(super) worker: Worker,
        counts: Arc<Counts>,
    }

    pub(super) async fn start(key: PeerKey, join: Option<&Worker>) -> Member {
        start_with(key, join, RelayLimits::default()).await
    }

    async fn start_with(key: PeerKey, join: Option<&Worker>, limits: RelayLimits) -> Member {
        let counts = Arc::new(Counts::default());
        let mut builder = Worker::builder("org.test.relay")
            .admit_any()
            .key(key)
            .relay_limits(limits)
            .functions(functions(counts.clone()));
        if let Some(other) = join {
            builder = builder.join(other.addrs()[0].clone());
        }
        let worker = builder.start().await.unwrap();
        if join.is_some() {
            // Others may join through it once it is in the group.
            sees(&worker, |n| n > 1).await;
        }
        Member { worker, counts }
    }

    /// Waits until the number of workers in `worker`'s view passes
    /// `enough`: it looks again at each view the worker announces.
    async fn sees(worker: &Worker, enough: impl Fn(usize) -> bool) {
        use tokio::sync::broadcast::error::RecvError;
        let mut events = worker.events();
        let mut seen = worker.peers().len();
        while !enough(seen) {
            seen = match events.recv().await {
                Ok(Event::ViewChanged(view) | Event::ViewComplete(view)) => view.members().len(),
                Ok(_) | Err(RecvError::Lagged(_)) => worker.peers().len(),
                Err(RecvError::Closed) => panic!("the worker stopped"),
            };
        }
    }

    pub(super) fn keys<const N: usize>() -> [PeerKey; N] {
        std::array::from_fn(|_| PeerKey::generate().unwrap())
    }

    pub(super) async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
        for _ in 0..300 {
            if done().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting until {what}");
    }

    pub(super) async fn all_see(members: &[&Member]) {
        let n = members.len();
        for m in members {
            sees(&m.worker, |seen| seen == n).await;
        }
    }

    pub(super) async fn whoami(from: &Member, to: &Member) -> Result<Value, Failure> {
        from.worker
            .call(to.worker.id(), "t.whoami", vec![], vec![])
            .await
            .map(|r| r.value)
    }

    pub(super) fn pooled(from: &Member, to: &Member) -> Option<Arc<Link>> {
        from.worker
            .mesh()
            .pool
            .lock()
            .unwrap()
            .get(&to.worker.id())
            .cloned()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_and_a_callable_reach_a_member_through_a_relay() {
        let [ka, kb, kc] = keys();
        forbid_direct(ka.peer_id(), kc.peer_id());
        let a = start(ka, None).await;
        let b = start(kb, Some(&a.worker)).await;
        let c = start(kc, Some(&b.worker)).await;
        all_see(&[&a, &b, &c]).await;

        // A has no direct link to C: the call goes through B.
        let expected = Value::Int(c.worker.id() as i64);
        until("a reaches c", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;
        let link = pooled(&a, &c).expect("a pooled link to c");
        assert!(link.relayed, "the link from a to c is direct");
        assert_eq!(link.peer, c.worker.mesh().key.peer_id());
        // And back: C calls A over the relayed link too.
        assert_eq!(
            whoami(&c, &a).await.unwrap(),
            Value::Int(a.worker.id() as i64)
        );

        // A callable that C lends over the relayed link works as over any
        // link, and is freed when A lets go.
        let counter = a
            .worker
            .call(c.worker.id(), "t.counter", vec![], vec![])
            .await
            .unwrap()
            .into_callable()
            .unwrap();
        assert_eq!(counter.name().owner, c.worker.id());
        for n in 1..=2 {
            let got = a.worker.invoke(&counter, Value::Null, vec![]).await;
            assert_eq!(got.unwrap().value, Value::Int(n));
        }
        drop(counter);
        until("c frees the callable", async || {
            c.worker.table_sizes().1 == 0
        })
        .await;

        // B relays without seeing a frame: it holds no link to C on A's
        // behalf other than its own, and no stream in the clear.
        let streams = b.worker.mesh().relays.streams.lock().unwrap().bridges;
        assert!(streams >= 1, "b passes on no stream");

        for m in [c, b, a] {
            m.worker.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_blob_travels_through_a_relay() {
        let [ka, kb, kc] = keys();
        forbid_direct(ka.peer_id(), kc.peer_id());
        // B relays but keeps no blobs: whatever C reads comes from A,
        // through B.
        let opts = crate::BlobOptions::new().replicas(1).chunk_size(256 << 10);
        let start = async |key: PeerKey, join: Option<&Worker>, blobs: bool| {
            let mut builder = Worker::builder("org.test.relay").admit_any().key(key);
            if blobs {
                builder = builder.blob_with("files", opts.clone());
            }
            if let Some(other) = join {
                builder = builder.join(other.addrs()[0].clone());
            }
            builder.start().await.unwrap()
        };
        let a = start(ka, None, true).await;
        let b = start(kb, Some(&a), false).await;
        until("b is in the group", async || b.peers().len() > 1).await;
        let c = start(kc, Some(&b), true).await;
        until("every worker sees every other", async || {
            [&a, &b, &c].iter().all(|w| w.peers().len() == 3)
        })
        .await;
        let d: Vec<u8> = (0..(3 << 20) + 7).map(|i| (i * 7 % 251) as u8).collect();
        let id = a.blob("files").unwrap().put(&d).await.unwrap().id();
        let got = c
            .blob("files")
            .unwrap()
            .get(id)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert!(got == d, "C read other bytes than A wrote");
        let link = c.mesh().pool.lock().unwrap().get(&a.id()).cloned();
        assert!(link.expect("a link from c to a").relayed);
        for w in [c, b, a] {
            w.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn keyed_calls_and_calls_by_load_go_through_relays() {
        let [ka, kb, kc] = keys();
        forbid_direct(ka.peer_id(), kc.peer_id());
        let a = start(ka, None).await;
        let b = start(kb, Some(&a.worker)).await;
        let c = start(kc, Some(&b.worker)).await;
        all_see(&[&a, &b, &c]).await;
        let expected = Value::Int(c.worker.id() as i64);

        // A key that placement gives to C, called on A.
        let key = (0..)
            .map(|i| format!("k{i}").into_bytes())
            .find(|k| a.worker.place(k, 1) == [c.worker.id()])
            .unwrap();
        until("a's keyed call reaches c", async || {
            let got = a.worker.call_key(&key, "t.whoami", vec![], vec![]).await;
            got.ok().map(|r| r.value) == Some(expected.clone())
        })
        .await;
        assert!(pooled(&a, &c).unwrap().relayed);

        // A call that any worker may answer, chosen by load: with B busy as
        // A sees it, the choice is C, reached through B.
        let mesh = a.worker.mesh().clone();
        for _ in 0..50 {
            mesh.step_calls(calls::Input::Began(b.worker.id()));
        }
        for _ in 0..3 {
            let deadline = mesh.driver.deadline(CALL_DEADLINE);
            let got = mesh
                .route_any(
                    "t.whoami".into(),
                    vec![],
                    vec![],
                    deadline,
                    Origin::default(),
                    false,
                )
                .await;
            assert_eq!(got.unwrap().0, expected);
        }

        for m in [c, b, a] {
            m.worker.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn calls_fail_over_to_the_next_relay_by_their_law() {
        let [ka, kc, k1, k2, k3] = keys();
        forbid_direct(ka.peer_id(), kc.peer_id());
        let a = start(ka, None).await;
        let r1 = start(k1, Some(&a.worker)).await;
        let r2 = start(k2, Some(&a.worker)).await;
        let r3 = start(k3, Some(&a.worker)).await;
        let c = start(kc, Some(&r1.worker)).await;
        let mut relays = vec![r1, r2, r3];
        all_see(&[&a, &c, &relays[0], &relays[1], &relays[2]]).await;
        let expected = Value::Int(c.worker.id() as i64);
        until("a reaches c", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;
        assert!(pooled(&a, &c).unwrap().relayed);

        // The relay in use.
        let take = |relays: &mut Vec<Member>| {
            let via = pooled(&a, &c).unwrap().via.expect("a relayed link");
            let i = relays
                .iter()
                .position(|r| r.worker.id() == via)
                .expect("the link runs through a relay");
            relays.remove(i)
        };
        let in_use = take(&mut relays);

        // A read-only call survives its relay's end: it is sent again
        // through the next relay.
        let call = {
            let worker = a.worker.clone();
            let to = c.worker.id();
            tokio::spawn(async move { worker.call(to, "t.slow", vec![], vec![]).await })
        };
        until("c runs the call", async || {
            c.counts.slow.load(Ordering::SeqCst) == 1
        })
        .await;
        in_use.worker.shutdown().await;
        let got = call.await.unwrap();
        assert_eq!(got.unwrap().value, expected);
        assert_eq!(c.counts.slow.load(Ordering::SeqCst), 2);
        assert!(pooled(&a, &c).unwrap().relayed);

        // A `once` call is never sent again: it fails with its relay.
        let in_use = take(&mut relays);
        let call = {
            let worker = a.worker.clone();
            let to = c.worker.id();
            tokio::spawn(async move { worker.call(to, "t.slow-once", vec![], vec![]).await })
        };
        until("c runs the call", async || {
            c.counts.slow_once.load(Ordering::SeqCst) == 1
        })
        .await;
        in_use.worker.shutdown().await;
        let got = call.await.unwrap();
        assert!(
            matches!(&got, Err(f) if f.kind == FailureKind::Unavailable),
            "{got:?}"
        );
        tokio::time::sleep(Duration::from_millis(1600)).await;
        assert_eq!(c.counts.slow_once.load(Ordering::SeqCst), 1);

        // The last relay carries the next calls.
        until("a reaches c through the last relay", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;

        c.worker.shutdown().await;
        for r in relays {
            r.worker.shutdown().await;
        }
        a.worker.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_end_rejects_bytes_a_relay_changed() {
        let [ka, kb, kc] = keys();
        forbid_direct(ka.peer_id(), kc.peer_id());
        let a = start(ka, None).await;
        let b = start(kb, Some(&a.worker)).await;
        let c = start(kc, Some(&b.worker)).await;
        all_see(&[&a, &b, &c]).await;
        let expected = Value::Int(c.worker.id() as i64);
        until("a reaches c", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;

        // B flips a bit of everything it passes on. C's session refuses
        // the record: the call never runs, and the relayed link ends.
        b.worker.mesh().relays.set_tamper(true);
        let charged = a
            .worker
            .call(c.worker.id(), "t.charge", vec![], vec![])
            .await;
        assert!(charged.is_err(), "{charged:?}");
        assert_eq!(c.counts.charges.load(Ordering::SeqCst), 0);
        // A new session cannot be set up through B either.
        let again = whoami(&a, &c).await;
        assert!(again.is_err(), "{again:?}");
        assert_eq!(c.counts.charges.load(Ordering::SeqCst), 0);

        b.worker.mesh().relays.set_tamper(false);
        until("a reaches c again", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;
        let charged = a
            .worker
            .call(c.worker.id(), "t.charge", vec![], vec![])
            .await;
        assert_eq!(charged.unwrap().value, Value::Int(1));

        for m in [c, b, a] {
            m.worker.shutdown().await;
        }
    }

    /// A worker's hop limit bounds the paths of the links it opens. A link
    /// between two workers serves both, whichever opened it, so C, which
    /// could otherwise open one to A through two relays first, has a limit
    /// of one: every link between A and C is one A opens.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hop_limit_bounds_the_relays_on_a_path() {
        // A links only to B, B to A and D, D to B and C: the path from A
        // to C passes through two relays.
        let [ka, kb, kd, kc] = keys();
        let (pa, pc) = (ka.peer_id(), kc.peer_id());
        forbid_direct(pa, pc);
        forbid_direct(pa, kd.peer_id());
        forbid_direct(kb.peer_id(), pc);
        set_hop_limit(pa, 0);
        set_hop_limit(pc, 1);
        let a = start(ka, None).await;
        let b = start(kb, Some(&a.worker)).await;
        let d = start(kd, Some(&b.worker)).await;
        let c = start(kc, Some(&d.worker)).await;
        all_see(&[&a, &b, &d, &c]).await;

        // C cannot reach A through one relay.
        let got = whoami(&c, &a).await;
        assert!(got.is_err(), "{got:?}");
        // With no relay allowed, every relay refuses the stream.
        let got = whoami(&a, &c).await;
        assert!(
            matches!(&got, Err(f) if f.message.contains("hop limit")),
            "{got:?}"
        );
        // With one, B cannot pass it on to D.
        set_hop_limit(pa, 1);
        a.worker.mesh().forget_direct_failures();
        let got = whoami(&a, &c).await;
        assert!(got.is_err(), "{got:?}");
        // With two, the stream goes through B and D.
        set_hop_limit(pa, 2);
        let got = whoami(&a, &c).await;
        assert_eq!(got.ok(), Some(Value::Int(c.worker.id() as i64)));
        let link = pooled(&a, &c).unwrap();
        assert!(link.relayed && link.opened, "a did not open its link to c");
        assert!(b.worker.mesh().relays.streams.lock().unwrap().bridges >= 1);
        assert!(d.worker.mesh().relays.streams.lock().unwrap().bridges >= 1);

        for m in [c, d, b, a] {
            m.worker.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_holds_no_more_than_its_window() {
        let [ka, kb, kc] = keys();
        forbid_direct(ka.peer_id(), kc.peer_id());
        // B relays with a small window: what A and C send each other in
        // large calls passes through it a few KiB at a time.
        let window = 4 << 10;
        let limits = RelayLimits::new().window(window).total(64 * window);
        let a = start(ka, None).await;
        let b = start_with(kb, Some(&a.worker), limits).await;
        let c = start(kc, Some(&b.worker)).await;
        all_see(&[&a, &b, &c]).await;
        let expected = Value::Int(c.worker.id() as i64);
        until("a reaches c", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;

        let big = Value::Bytes((0..200_000).map(|i| (i % 251) as u8).collect());
        let calls = (0..4).map(|_| {
            let worker = a.worker.clone();
            let to = c.worker.id();
            let big = big.clone();
            tokio::spawn(async move { worker.call(to, "t.echo", vec![big], vec![]).await })
        });
        for call in calls.collect::<Vec<_>>() {
            assert_eq!(call.await.unwrap().unwrap().value, big);
        }
        assert!(pooled(&a, &c).unwrap().relayed);
        let (held, reserved) = b.worker.mesh().relays.streams.lock().unwrap().high;
        assert!(held > 0, "b held no bytes");
        assert!(held <= window, "b held {held} bytes of one direction");
        assert!(reserved <= 64 * window, "b reserved {reserved} bytes");

        for m in [c, b, a] {
            m.worker.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_closes_a_stream_whose_sender_ignores_credit() {
        let [ka, kb, kc] = keys();
        forbid_direct(ka.peer_id(), kc.peer_id());
        let window = 4 << 10;
        let limits = RelayLimits::new().window(window).total(64 * window);
        let a = start(ka, None).await;
        let b = start_with(kb, Some(&a.worker), limits).await;
        let c = start(kc, Some(&b.worker)).await;
        all_see(&[&a, &b, &c]).await;
        let expected = Value::Int(c.worker.id() as i64);
        until("a reaches c", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;

        // A sends a large call without waiting for B's credit: B closes
        // the stream rather than hold the bytes, and the call fails.
        let big = Value::Bytes(vec![7; 64 << 10]);
        a.worker.mesh().relays.set_greedy(true);
        let got = a
            .worker
            .call(c.worker.id(), "t.echo", vec![big.clone()], vec![])
            .await;
        assert!(got.is_err(), "{got:?}");
        let (held, _) = b.worker.mesh().relays.streams.lock().unwrap().high;
        assert!(held <= window, "b held {held} bytes of one direction");

        // Within the credit, the same call goes through.
        a.worker.mesh().relays.set_greedy(false);
        until("a reaches c again", async || {
            whoami(&a, &c).await.ok() == Some(expected.clone())
        })
        .await;
        let got = a
            .worker
            .call(c.worker.id(), "t.echo", vec![big.clone()], vec![])
            .await;
        assert_eq!(got.unwrap().value, big);

        for m in [c, b, a] {
            m.worker.shutdown().await;
        }
    }

    #[test]
    fn a_relay_reserves_two_windows_per_stream_within_its_total() {
        let limits = RelayLimits::new().window(4 << 10).total(20 << 10);
        let mut streams = Streams::new(limits);
        // 20 KiB holds two streams of two 4 KiB windows, not three.
        assert!(streams.reserve(1).is_ok());
        assert!(streams.reserve(2).is_ok());
        let busy = streams.reserve(3).unwrap_err();
        assert!(busy.contains("bytes"), "{busy}");
        streams.release(1);
        assert!(streams.reserve(3).is_ok());
        assert_eq!(streams.reserved, 16 << 10);

        // The stream count caps as well, per link and in all.
        let mut streams = Streams::new(RelayLimits::new().window(1 << 10).total(1 << 30));
        for _ in 0..MAX_STREAMS_PER_LINK {
            streams.reserve(7).unwrap();
        }
        assert!(streams.reserve(7).is_err());
        for link in 0..(MAX_STREAMS - MAX_STREAMS_PER_LINK) as u64 {
            streams.reserve(100 + link).unwrap();
        }
        assert!(streams.reserve(8).is_err());
    }

    #[tokio::test]
    async fn relay_limits_are_checked_at_start() {
        for limits in [
            RelayLimits::new().window(100),
            RelayLimits::new().window(64 << 10).total(64 << 10),
        ] {
            let refused = Worker::builder("org.test.relay")
                .admit_any()
                .relay_limits(limits)
                .start()
                .await
                .unwrap_err();
            assert!(
                matches!(&refused, crate::WorkerError::Invalid(why) if why.contains("relay")),
                "{refused}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_relay_refuses_a_stream_for_a_stranger() {
        let [ka, kb] = keys();
        let a = start(ka, None).await;
        let b = start(kb, Some(&a.worker)).await;
        all_see(&[&a, &b]).await;
        // A client is admitted, but is no member: B relays nothing for it.
        let key = Arc::new(PeerKey::generate().unwrap());
        let conn = crate::serve::connect(key.clone(), &b.worker.addrs()[0].parse().unwrap(), None)
            .await
            .unwrap();
        let send = |frame: Frame| conn.send(wire::encode(&frame).unwrap());
        send(Frame::Hello(Hello::client())).await.unwrap();
        let to = a.worker.mesh().key.peer_id();
        send(Frame::RelayOpen(RelayOpen {
            stream: 1,
            to: to.as_bytes().to_vec(),
            from: key.peer_id().as_bytes().to_vec(),
            hops: 2,
        }))
        .await
        .unwrap();
        let refused = loop {
            let bytes = conn.recv().await.unwrap().unwrap();
            if let Frame::RelayRefused(r) = wire::decode(&bytes).unwrap() {
                break r;
            }
        };
        assert_eq!(refused.reason, RelayRefusal::Denied);
        conn.close().await;
        for m in [b, a] {
            m.worker.shutdown().await;
        }
    }
}
