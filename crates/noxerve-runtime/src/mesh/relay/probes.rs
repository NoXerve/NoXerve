//! What tests of other modules read of relaying, and do to it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use noxerve_placement::WorkerId;
use tokio::sync::{Notify, oneshot};

use super::{Key, Link, Mesh, PeerId};
use crate::{Failure, FailureKind};

/// What tells a test the two halves of a stream it held.
type Told = oneshot::Sender<(Key, Key)>;

/// What tests set of this worker's relaying, and read of it.
#[derive(Default)]
pub(crate) struct Probes {
    /// The hop limit of this worker's opens, if a test sets one.
    pub(crate) hops: Mutex<Option<u8>>,
    /// The streams each of this worker's relayed opens opened, by the
    /// number of the open.
    opens: Mutex<BTreeMap<u64, u64>>,
    /// Whether the next relayed open panics.
    panics: AtomicBool,
    /// Each doubt membership came to, in the order of the world's events
    /// ([`crate::sim::order`]).
    doubted: Mutex<Vec<(WorkerId, u64)>>,
    /// Each `relay-open` this worker posted, as it posted it, in the same
    /// order, with the peer it opens a stream to.
    posted: Mutex<Vec<(u64, PeerId)>>,
    /// The members a direct link failed to, ever.
    unlinked: Mutex<BTreeSet<WorkerId>>,
    /// How often a relayed open or a relay dialled each worker it held no
    /// direct link to.
    relay_dials: Mutex<BTreeMap<WorkerId, u64>>,
    /// Whether the next stream this worker ends closes as soon as it
    /// answered that it opened it.
    closes_next_end: AtomicBool,
    /// Told once the next stream this worker passes on to the peer named
    /// is bridged or refused, with the stream's two halves. The stream
    /// waits between its next hop's answer and that, until a `relay-close`
    /// for its next half came.
    gap: Mutex<Option<(PeerId, Told)>>,
    /// The streams a `relay-close` came for, and how many came for each.
    closes: Mutex<BTreeMap<Key, u64>>,
    /// Woken as one comes.
    closed: Notify,
    /// Each relayed open begun beside a dial: to whom, in which round of
    /// membership the call came, and in which it began.
    begun_beside: Mutex<Vec<(WorkerId, u64, u64)>>,
    /// To whom each direct dial beside a relayed open ended, opened or not.
    dials_ended: Mutex<Vec<WorkerId>>,
    /// The workers whose news membership does not hear, as if it came
    /// late, every membership message from one or that names one.
    deaf: Mutex<BTreeSet<WorkerId>>,
    /// The opens this worker held until its view held their ends.
    held_opens: Mutex<u64>,
    /// The most bytes the task of one open that came took.
    pub(super) task_bytes: std::sync::atomic::AtomicUsize,
}

impl Probes {
    /// Membership hears no news of `id` until [`Probes::hear`].
    pub(crate) fn deafen(&self, id: WorkerId) {
        self.deaf.lock().expect("probes lock").insert(id);
    }

    /// Membership hears news of `id` again.
    pub(crate) fn hear(&self, id: WorkerId) {
        self.deaf.lock().expect("probes lock").remove(&id);
    }

    /// Whether membership does not hear `message`, which `from` sent.
    pub(crate) fn deaf_to(&self, from: WorkerId, message: &noxerve_membership::Message) -> bool {
        let deaf = self.deaf.lock().expect("probes lock");
        let text = format!("{message:?}");
        deaf.iter()
            .any(|&w| w == from || text.contains(&w.to_string()))
    }

    /// A relayed open to `id` began beside a dial in round `now`, for a
    /// call in round `called`.
    pub(super) fn begun_beside(&self, id: WorkerId, called: u64, now: u64) {
        let mut begun = self.begun_beside.lock().expect("probes lock");
        begun.push((id, called, now));
    }

    /// A direct dial to `id` beside a relayed open ended.
    pub(super) fn dial_ended(&self, id: WorkerId) {
        self.dials_ended.lock().expect("probes lock").push(id);
    }

    /// This worker holds an open until its view holds the ends.
    pub(super) fn held_open(&self) {
        *self.held_opens.lock().expect("probes lock") += 1;
    }

    /// How many opens this worker held until its view held their ends.
    pub(crate) fn held_opens(&self) -> u64 {
        *self.held_opens.lock().expect("probes lock")
    }

    /// Relayed open `number` opens a stream.
    pub(crate) fn opened_by(&self, number: u64) {
        *self
            .opens
            .lock()
            .expect("probes lock")
            .entry(number)
            .or_default() += 1;
    }

    /// Panics if a test asked the next relayed open to.
    pub(crate) fn may_panic(&self) {
        if self.panics.swap(false, Ordering::Relaxed) {
            panic!("a relayed open panics, as a test asked");
        }
    }

    /// This worker posts a `relay-open` to `to`: the link may write it
    /// later.
    pub(crate) fn posted(&self, to: PeerId) {
        let at = crate::sim::order();
        self.posted.lock().expect("probes lock").push((at, to));
    }

    /// Membership doubts `id`.
    pub(crate) fn doubted(&self, id: WorkerId) {
        let at = crate::sim::order();
        self.doubted.lock().expect("probes lock").push((id, at));
    }

    /// A relayed open or a relay dials `id`, to which it holds no direct
    /// link.
    pub(super) fn relay_dialled(&self, id: WorkerId) {
        *self
            .relay_dials
            .lock()
            .expect("probes lock")
            .entry(id)
            .or_default() += 1;
    }

    /// A direct link to `id` failed.
    pub(crate) fn unlinked(&self, id: WorkerId) {
        self.unlinked.lock().expect("probes lock").insert(id);
    }

    /// Whether a test asked the stream this worker ends now to close as
    /// soon as it answered that it opened it.
    pub(super) fn closes_at_once(&self) -> bool {
        self.closes_next_end.swap(false, Ordering::Relaxed)
    }

    /// A `relay-close` came for stream `key`.
    pub(super) fn close_came(&self, key: Key) {
        *self
            .closes
            .lock()
            .expect("probes lock")
            .entry(key)
            .or_default() += 1;
        self.closed.notify_waiters();
    }

    /// If a test holds the stream this worker passes on now to `to`, waits
    /// until a `relay-close` came for its next half, `next`, and gives what
    /// tells the test the stream was bridged or refused.
    pub(super) async fn held(&self, to: PeerId, next: Key) -> Option<Told> {
        let over = {
            let mut gap = self.gap.lock().expect("probes lock");
            gap.take_if(|(peer, _)| *peer == to)?.1
        };
        self.close_of(next).await;
        Some(over)
    }

    /// Waits until a `relay-close` came for stream `key`.
    async fn close_of(&self, key: Key) {
        loop {
            let came = self.closed.notified();
            tokio::pin!(came);
            came.as_mut().enable();
            if self.closes.lock().expect("probes lock").contains_key(&key) {
                return;
            }
            came.await;
        }
    }
}

impl Mesh {
    /// Membership hears no news of worker `id` until
    /// [`hears_of_again`](Self::hears_of_again) (tests only).
    pub(crate) fn deafen_to(&self, id: WorkerId) {
        self.relays.probes.deafen(id);
    }

    /// Membership hears news of worker `id` again (tests only).
    pub(crate) fn hears_of_again(&self, id: WorkerId) {
        self.relays.probes.hear(id);
    }

    /// How many opens this worker held until its view held their ends,
    /// or until a place came free (tests only).
    pub(crate) fn held_opens(&self) -> u64 {
        self.relays.probes.held_opens()
    }

    /// The most bytes the task of one open that came to this worker took,
    /// held or passed on (tests only).
    pub(crate) fn open_task_bytes(&self) -> usize {
        self.relays.probes.task_bytes.load(Ordering::Relaxed)
    }

    /// Gives each connection of this worker only `places` places for the
    /// streams it passes on (tests only).
    pub(crate) fn set_link_places(&self, places: usize) {
        let mut streams = self.relays.streams.lock().expect("streams lock");
        streams.places.per_link = Some(places);
    }

    /// Gives the connections from worker `id` only `places` places for the
    /// streams this worker passes on (tests only).
    pub(crate) fn set_places_from(&self, id: WorkerId, places: usize) {
        let links: Vec<u64> = (self.links.lock().expect("links lock").values())
            .filter(|l| l.worker == id && !l.relayed)
            .map(|l| l.id)
            .collect();
        let mut streams = self.relays.streams.lock().expect("streams lock");
        for link in links {
            streams.places.per_link_of.insert(link, places);
        }
    }

    /// When this worker's view changed, its members or what they announce,
    /// in the order of the world's events (tests only).
    pub(crate) fn views_changed(&self) -> Vec<u64> {
        self.views_changed.lock().expect("views lock").clone()
    }

    /// When this worker's catch-up asked `id` for its pins, in the order of
    /// the world's events (tests only).
    pub(crate) fn pins_asked_of(&self, id: WorkerId) -> Vec<u64> {
        let asked = self.pins_asked.lock().expect("asked lock");
        (asked.iter()).filter(|a| a.1 == id).map(|a| a.0).collect()
    }

    /// Whether a next hop refused an open of this worker with `busy`, and
    /// no place came free there since (tests only).
    pub(crate) fn waits_for_a_place(&self) -> bool {
        let streams = self.relays.streams.lock().expect("streams lock");
        streams.places.waits()
    }

    /// How often this worker's relayed opens and the streams it passed on
    /// dialled worker `id` (tests only).
    pub(crate) fn relay_dials(&self, id: WorkerId) -> u64 {
        let dials = self.relays.probes.relay_dials.lock().expect("probes lock");
        dials.get(&id).copied().unwrap_or(0)
    }

    /// Sets the hop limit of this worker's relayed opens (tests only).
    pub(crate) fn set_hops(&self, hops: u8) {
        *self.relays.probes.hops.lock().expect("hops lock") = Some(hops);
    }

    /// The streams that relayed open `number` of this worker opened
    /// (tests only).
    pub(crate) fn opens_of(&self, number: u64) -> u64 {
        let opens = self.relays.probes.opens.lock().expect("probes lock");
        opens.get(&number).copied().unwrap_or(0)
    }

    /// Makes the next relayed open of this worker panic (tests only).
    pub(crate) fn panic_next_open(&self) {
        self.relays.probes.panics.store(true, Ordering::Relaxed);
    }

    /// When this worker posted each `relay-open` to `to`, in the order of
    /// the world's events (tests only).
    pub(crate) fn posted_to(&self, to: PeerId) -> Vec<u64> {
        let posted = self.relays.probes.posted.lock().expect("probes lock");
        (posted.iter()).filter(|p| p.1 == to).map(|p| p.0).collect()
    }

    /// When membership first doubted worker `id` after `since`, in the
    /// order of the world's events (tests only).
    pub(crate) fn doubted_since(&self, id: WorkerId, since: u64) -> Option<u64> {
        let doubted = self.relays.probes.doubted.lock().expect("probes lock");
        (doubted.iter())
            .find(|&&(w, at)| w == id && at >= since)
            .map(|&(_, at)| at)
    }

    /// Whether a direct link from this worker to `id` ever failed (tests
    /// only).
    pub(crate) fn was_unlinked(&self, id: WorkerId) -> bool {
        let unlinked = self.relays.probes.unlinked.lock().expect("probes lock");
        unlinked.contains(&id)
    }

    /// Each relayed open to `id` this worker began beside a dial: the
    /// round of membership of the call, and that in which it began (tests
    /// only).
    pub(crate) fn begun_beside(&self, id: WorkerId) -> Vec<(u64, u64)> {
        let begun = self.relays.probes.begun_beside.lock().expect("probes lock");
        (begun.iter())
            .filter(|b| b.0 == id)
            .map(|b| (b.1, b.2))
            .collect()
    }

    /// How many direct dials to `id` beside a relayed open ended so far,
    /// opened or not (tests only).
    pub(crate) fn dials_ended(&self, id: WorkerId) -> usize {
        let ended = self.relays.probes.dials_ended.lock().expect("probes lock");
        ended.iter().filter(|&&w| w == id).count()
    }

    /// Whether a relayed open to member `id` is under way (tests only).
    pub(crate) fn opens_relayed(&self, id: WorkerId) -> bool {
        (self.relays.attempts.lock().expect("attempts lock")).contains_key(&id)
    }

    /// Whether a call to member `id` would dial it now, beside a relayed
    /// open, rather than open a relayed link at once (tests only).
    pub(crate) fn dials(&self, id: WorkerId) -> bool {
        matches!(
            self.step_links(crate::machines::links::Input::Direct(id))[..],
            [crate::machines::links::Output::Direct(_, true)]
        )
    }

    /// This worker's rounds of membership so far, which change as each
    /// round is over and the links machine has had it (tests only).
    pub(crate) fn rounds(&self) -> tokio::sync::watch::Receiver<u64> {
        self.leaving.rounds.subscribe()
    }

    /// The relays a stream to `to` would try, best first (tests only).
    pub(crate) fn relay_order(&self, to: WorkerId) -> Vec<WorkerId> {
        let hops = self.hop_limit();
        (self.relay_candidates(to, &[], hops).into_iter())
            .map(|c| c.worker)
            .collect()
    }

    /// Opens a relayed link to worker `to`, as a call does once no direct
    /// link opens (tests only).
    pub(crate) async fn relay_to(self: &Arc<Self>, to: WorkerId) -> Result<Arc<Link>, Failure> {
        self.relay_to_counted(to).await.1
    }

    /// As [`relay_to`](Self::relay_to), and the number of the open whose
    /// outcome it is (tests only).
    pub(crate) async fn relay_to_counted(
        self: &Arc<Self>,
        to: WorkerId,
    ) -> (u64, Result<Arc<Link>, Failure>) {
        let direct = Failure::new(FailureKind::Unavailable, "no direct link");
        let (number, (got, _)) = self.shared_open(to, direct, &[]).await;
        (number, got)
    }

    /// The open link pooled for worker `id` (tests only).
    pub(crate) fn pooled_link(&self, id: WorkerId) -> Option<Arc<Link>> {
        let pool = self.pool.lock().expect("pool lock");
        pool.get(&id).filter(|l| !l.is_closed()).cloned()
    }

    /// The streams this worker passes on, ends or waits to pass on (tests
    /// only).
    pub(crate) fn relay_streams(&self) -> usize {
        let streams = self.relays.streams.lock().expect("streams lock");
        streams.entries.len() + streams.pending.len()
    }

    /// Makes the next stream this worker ends close as soon as it answered
    /// that it opened it (tests only).
    pub(crate) fn close_next_end(&self) {
        self.relays
            .probes
            .closes_next_end
            .store(true, Ordering::Relaxed);
    }

    /// Holds the next stream this worker passes on to `to` between its
    /// next hop's answer and its bridge, until a `relay-close` for it came
    /// from the next hop, and tells the stream's two halves once it was
    /// bridged or refused (tests only).
    pub(crate) fn hold_next_gap(&self, to: PeerId) -> oneshot::Receiver<(Key, Key)> {
        let (tell, told) = oneshot::channel();
        *self.relays.probes.gap.lock().expect("probes lock") = Some((to, tell));
        told
    }

    /// How many `relay-close` frames came for stream `key` (tests only).
    pub(crate) fn closes_of(&self, key: Key) -> u64 {
        let closes = self.relays.probes.closes.lock().expect("probes lock");
        closes.get(&key).copied().unwrap_or(0)
    }

    /// The `relay-data` frames that came for a stream this worker did not
    /// hold (tests only).
    pub(crate) fn stray_frames(&self) -> u64 {
        self.relays.streams.lock().expect("streams lock").strays.1
    }

    /// Whether this worker holds half of stream `key` (tests only).
    pub(crate) fn holds_stream(&self, key: Key) -> bool {
        let streams = self.relays.streams.lock().expect("streams lock");
        streams.entries.contains_key(&key) || streams.flows.contains_key(&key)
    }

    /// The streams this worker opened whose next hop answered and that
    /// nobody took yet (tests only).
    pub(crate) fn relay_answered(&self) -> usize {
        let streams = self.relays.streams.lock().expect("streams lock");
        streams.answered.len()
    }

    /// Ends the link pooled for worker `id` at once (tests only).
    pub(crate) fn abort_pooled(&self, id: WorkerId) {
        if let Some(link) = self.pooled_link(id) {
            link.conn.abort();
        }
    }
}
