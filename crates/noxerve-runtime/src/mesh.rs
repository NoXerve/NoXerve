//! The mesh: one worker's links to its peers, admission, membership, call
//! routing and callable tables. [`crate::Worker`] is its public face.
//!
//! Every connection, accepted or opened, becomes a [`Link`] with a reader
//! and a writer task. The frames are those of [`crate::wire`]. Links to the
//! other workers of the service are kept in a pool, one per worker, and are
//! opened again when needed.
//!
//! Admission comes first. Each side of a link sends a [`Hello`] with its
//! credential and detail, and each side asks its program's admission
//! decision about the other's (see [`crate::Admission`]). A refused peer
//! gets [`Frame::Refused`] and the link closes; nothing else it sends is
//! read.
//!
//! Membership (`noxerve-membership`) runs over these links: the mesh drives
//! it with the pacer's ticks, sends its messages as
//! [`Frame::Membership`], and keeps the live [`View`]. Only admitted workers
//! of the same service and package form a group: membership frames from any
//! other peer are ignored. Changes reach the program as [`Event`]s.
//!
//! Calls are routed here, by the `calls` state machine
//! ([`machines::calls`]), by load as this worker sees it
//! ([`noxerve_placement::balance`]): the mesh sends the attempts the
//! machine asks for, and gives back what they answered. A call with a key goes to the first
//! worker in placement's ranking that is not overloaded (bounded loads). A
//! call from a client without a key goes to the cheapest of two workers
//! drawn from the view and this one (the power of two choices). Either is
//! forwarded once if it goes to another worker, and a forwarded call runs
//! where it arrives. The worker itself runs one call at a time; the mesh
//! hands calls to it as [`Job`]s and keeps forwarding, membership and
//! replication going meanwhile.
//!
//! A member that this worker cannot link to directly is reached through
//! other members: see [`relay`].

pub(crate) mod relay;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use bytes::Bytes;
use noxerve_datatype::Value;
use noxerve_machine::Machine;
use noxerve_membership::{Config as MembershipConfig, Membership};
use noxerve_net::{Connection, LinkAddr, LinkError, Listener, LocalPeer, PeerId, PeerKey};
use noxerve_pkg::Law;
use noxerve_placement::balance::LoadConfig;
use noxerve_placement::draw::{self, DrawKey, NodeDraws, Purpose};
use noxerve_placement::{GroupSalt, View, WorkerId};
use noxerve_replication::Incarnation;
use noxerve_replication::effect::RequestId;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

use crate::blob::BlobRt;
use crate::callables::{Counts, ExportTarget, Exports, Handle, Imports, Route};
use crate::credentials::{self, Access, Asked, Caller, Credentials, Held, Presenting, Sent};
use crate::driver::{DIAL_TICKS, Deadline, DialError, Driver, Moment};
use crate::effects::{self, EFFECTS, EffectKey, Effects};
use crate::hold::HoldRt;
use crate::incarnation::Starts;
use crate::lend::Lending;
use crate::machines::pacer::Every;
use crate::machines::view::{self, ViewMachine};
use crate::machines::{self, calls, links};
use crate::pedigree::{KeptRoots, Pedigree, RootGuard, Roots};
use crate::replicas::Replicas;
use crate::serve::{Job, worker_id};
use crate::wire::{
    self, Admitted, BlobFrame, Call, DESCRIBE, DROP_SESSION, Desc, FUNCTIONS, Failure, FailureKind,
    Frame, Hello, HoldFrame, Invoke, LocalHold, LocalHoldAnswer, LocalHoldReply, MEMBERS, Refused,
    RefusedReason, Release, Reply, Returned, StateFrame, Target,
};
use crate::worker::{Admit, Decision, Detail, Event, OnEvent, PeerInfo, Presented, Role};

/// How long a call waits by default.
pub const CALL_DEADLINE: Duration = Duration::from_secs(10);

/// The pace of the membership loop: one round per second. It paces this
/// worker's own loop only. Every membership rule counts rounds and other
/// members' heartbeats, so a worker whose loop runs late or stalls delays
/// its own probes and accuses nobody for it.
pub(crate) const ROUND: Duration = view::ROUND;

/// The largest frame the mesh sends.
const MAX_FRAME: usize = noxerve_net::DEFAULT_MAX_FRAME_SIZE;

/// The most bytes a link's bulk queue holds; a large item beyond it is
/// refused, and its asker goes to another source.
const MAX_BULK: usize = 32 << 20;

/// On a relayed link, bulk frames wait while the direct link to the next
/// relay has more than this many bytes queued, so that the relay link's
/// other traffic does not wait behind them.
const RELAY_WINDOW: usize = 256 << 10;

/// A result with the callables it holds.
pub(crate) type Answer = Result<(Value, Vec<Handle>), Failure>;

/// Where the mesh reports [`Event`]s: subscribers, and the program's
/// callback.
#[derive(Clone)]
pub(crate) struct Events {
    pub(crate) channel: broadcast::Sender<Event>,
    pub(crate) callback: Option<OnEvent>,
}

impl Events {
    pub(crate) fn emit(&self, event: Event) {
        if let Some(f) = &self.callback {
            f(&event);
        }
        let _ = self.channel.send(event);
    }
}

/// What the mesh needs to know about its worker.
pub(crate) struct MeshConfig {
    /// The worker's peer key; its id is [`worker_id`] of the key's peer ID.
    pub key: Arc<PeerKey>,
    /// The service id.
    pub service: String,
    /// The package digest (hex), or another identity of the build. Only
    /// workers of the same service and digest form a group.
    pub digest: String,
    /// The group's placement seed; the salt derives from it.
    pub seed: Vec<u8>,
    /// How many replicas each piece of declared state has, at most
    /// (`[workers] replicas`).
    pub replicas: usize,
    /// How the worker weighs load when it routes calls.
    pub loads: LoadConfig,
    /// The declared state objects and their kinds.
    pub state: BTreeMap<String, noxerve_pkg::StateKind>,
    /// The declared holds.
    pub holds: BTreeMap<String, Arc<HoldRt>>,
    /// The declared `blob` objects.
    pub blobs: BTreeMap<String, (Arc<BlobRt>, machines::blobs::Blobs)>,
    /// The holds this worker lends to local clients.
    pub lending: BTreeMap<String, Arc<Lending>>,
    /// What this worker presents for admission.
    pub credential: Vec<u8>,
    /// Facts about this worker, gossiped to the group.
    pub detail: Detail,
    /// Metadata the runtime library announces besides the fixed entries,
    /// such as the worker's node.
    pub announced: BTreeMap<String, String>,
    /// The program's admission decision, asked on every link.
    pub admit: Admit,
    /// The trust set and policy that credentials are checked against, if
    /// the program gave them.
    pub credentials: Option<Credentials>,
    /// What the worker buffers for the relayed streams it passes on.
    pub relay_limits: relay::RelayLimits,
    /// Where events go.
    pub events: Events,
    /// This start's incarnation (protocol.md, section 2.5).
    pub incarnation: Incarnation,
    /// The newest start known of every other worker.
    pub starts: Arc<Starts>,
    /// The driver the worker acts through.
    pub driver: Arc<Driver>,
}

/// One worker's networking state. See the module documentation.
pub(crate) struct Mesh {
    me: WorkerId,
    incarnation: Incarnation,
    /// The newest start known of every other worker.
    starts: Arc<Starts>,
    key: Arc<PeerKey>,
    service: String,
    digest: String,
    seed: Vec<u8>,
    salt: GroupSalt,
    /// The key of every draw this worker takes: from the group's seed.
    draw_key: DrawKey,
    /// The draws of this worker's own anti-entropy rounds.
    entropy: Mutex<NodeDraws>,
    /// This start's roots and marks, and what it knows of other starts.
    pub(crate) roots: Arc<Roots>,
    /// The effect records this worker wrote.
    pub(crate) effects: Effects,
    credential: Vec<u8>,
    detail: Mutex<Detail>,
    announced: Mutex<BTreeMap<String, String>>,
    /// The calls and invocations this worker is running.
    pub(crate) in_flight: crate::nodes::InFlight,
    addrs: Mutex<Vec<String>>,
    admit: Admit,
    credentials: Option<Credentials>,
    /// Who may call each function.
    access: OnceLock<Access>,
    events: Events,
    tasks: Mutex<Vec<crate::driver::Task>>,
    /// The driver: the pacer, and the interfaces through which the worker
    /// acts on the process.
    pub(crate) driver: Arc<Driver>,
    replicas: usize,
    started: Moment,
    listen: OnceLock<String>,
    /// The view as the `view` state machine last gave it.
    view: RwLock<View>,
    /// The core: the state machines built so far.
    core: Mutex<machines::Core>,
    /// Told once the first view is complete.
    complete: OnceLock<Arc<tokio::sync::watch::Sender<bool>>>,
    /// Woken when this worker's own join completes or it leaves: joins it
    /// was asked to answer meanwhile wait for it.
    in_group: Notify,
    pool: Mutex<BTreeMap<WorkerId, Arc<Link>>>,
    links: Mutex<BTreeMap<u64, Arc<Link>>>,
    dials: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// A later start of this worker is known, and this one ends.
    over: AtomicBool,

    next_link: AtomicU64,
    jobs: Counts,
    functions: OnceLock<Vec<String>>,
    /// The service's description, for [`DESCRIBE`] requests.
    description: OnceLock<Value>,
    /// The law of each function, and its effect key if it names one, by
    /// every name a call may use.
    laws: OnceLock<BTreeMap<String, (Law, Option<EffectKey>)>>,
    /// Functions that take or return a session, by every name a call may
    /// use: they run on the worker the client is connected to.
    pinned: OnceLock<BTreeSet<String>>,
    pub(crate) state: Replicas,
    pub(crate) holds: BTreeMap<String, Arc<HoldRt>>,
    pub(crate) blobs: BTreeMap<String, Arc<BlobRt>>,
    lending: BTreeMap<String, Arc<Lending>>,
    pub(crate) relays: relay::Relays,
}

impl std::fmt::Debug for Mesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mesh")
            .field("me", &self.me)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl Mesh {
    /// A mesh that sees only its own worker until it joins others. The
    /// receiver gets the [`Job`]s for the worker.
    pub(crate) fn new(config: MeshConfig) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
        let me = worker_id(&config.key.peer_id());
        let (jobs, inbox) = mpsc::unbounded_channel();
        let draw_key = DrawKey::derive(&config.seed);
        let mut kinds = config.state;
        kinds.insert(EFFECTS.to_string(), noxerve_pkg::StateKind::Register);
        let (mut blobs, mut blob_machines) = (BTreeMap::new(), BTreeMap::new());
        for (name, (rt, machine)) in config.blobs {
            blobs.insert(name.clone(), rt);
            blob_machines.insert(name, machine);
        }
        let mesh = Arc::new(Mesh {
            me,
            incarnation: config.incarnation,
            starts: config.starts,
            key: config.key,
            service: config.service,
            digest: config.digest,
            salt: GroupSalt::derive(&config.seed),
            seed: config.seed,
            entropy: Mutex::new(NodeDraws::new(draw_key.clone(), me, config.incarnation)),
            draw_key: draw_key.clone(),
            roots: Roots::new(me, config.incarnation),
            effects: Effects::default(),
            credential: config.credential,
            detail: Mutex::new(config.detail),
            announced: Mutex::new(config.announced),
            in_flight: Default::default(),
            addrs: Mutex::new(Vec::new()),
            admit: config.admit,
            credentials: config.credentials,
            access: OnceLock::new(),
            events: config.events,
            tasks: Mutex::new(Vec::new()),
            driver: config.driver.clone(),
            replicas: config.replicas.max(1),
            started: config.driver.moment(),
            listen: OnceLock::new(),
            view: RwLock::new(View::new(0, [me])),
            core: Mutex::new(machines::Core::new(
                calls::Calls::new(draw_key.clone(), config.loads),
                blob_machines,
            )),
            complete: OnceLock::new(),
            in_group: Notify::new(),
            pool: Mutex::new(BTreeMap::new()),
            links: Mutex::new(BTreeMap::new()),
            dials: Mutex::new(BTreeMap::new()),
            over: AtomicBool::new(false),

            next_link: AtomicU64::new(0),
            jobs,
            functions: OnceLock::new(),
            description: OnceLock::new(),
            laws: OnceLock::new(),
            pinned: OnceLock::new(),
            state: Replicas::new(me, config.incarnation, kinds),
            holds: config.holds,
            blobs,
            lending: config.lending,
            relays: relay::Relays::new(config.relay_limits),
        });
        (mesh, inbox)
    }

    /// This worker's id.
    pub fn me(&self) -> WorkerId {
        self.me
    }

    /// The service id.
    pub fn service(&self) -> &str {
        &self.service
    }

    /// This worker's peer key, which signs its hold votes.
    pub(crate) fn peer_key(&self) -> &Arc<PeerKey> {
        &self.key
    }

    /// The current view of the service's workers.
    pub fn view(&self) -> View {
        self.view.read().expect("view lock").clone()
    }

    /// The `k` workers placement ranks first for `key` in `domain`.
    pub fn place_in(&self, domain: &[u8], key: &[u8], k: usize) -> Vec<WorkerId> {
        noxerve_placement::place(&self.salt, &self.view(), domain, key, k)
    }

    /// The `k` of `members` that placement ranks first for `key` in
    /// `domain`, in rank order.
    pub(crate) fn place_among(
        &self,
        members: impl IntoIterator<Item = WorkerId>,
        domain: &[u8],
        key: &[u8],
        k: usize,
    ) -> Vec<WorkerId> {
        let view = noxerve_placement::View::new(0, members);
        noxerve_placement::place(&self.salt, &view, domain, key, k)
    }

    /// The `k` workers responsible for `key`, as `group.place` answers.
    pub fn place(&self, key: &[u8], k: usize) -> Vec<WorkerId> {
        self.place_in(self.service.as_bytes(), key, k)
    }

    /// The placement salt.
    pub(crate) fn salt(&self) -> &GroupSalt {
        &self.salt
    }

    /// How many replicas a piece of state has in the current view.
    /// The number of replicas the service declares for each key.
    pub(crate) fn declared_replicas(&self) -> usize {
        self.replicas.max(1)
    }

    pub(crate) fn replica_count(&self) -> usize {
        self.replicas.min(self.view().members().len()).max(1)
    }

    pub(crate) fn counts(&self) -> &Counts {
        &self.jobs
    }

    /// Records the worker's functions, for [`FUNCTIONS`] requests, the law
    /// of each, by every name a call may use, and those that take or
    /// return a session. Routing reads the laws: they, not the caller,
    /// decide whether a call may be sent again.
    pub fn set_functions(
        &self,
        functions: Vec<String>,
        laws: Vec<(String, Law, Option<EffectKey>)>,
        pinned: Vec<String>,
    ) {
        let _ = self.functions.set(functions);
        let _ = self.laws.set(
            laws.into_iter()
                .map(|(name, law, key)| (name, (law, key)))
                .collect(),
        );
        let _ = self.pinned.set(pinned.into_iter().collect());
    }

    /// Records who may call each function.
    pub(crate) fn set_access(&self, access: Access) {
        let _ = self.access.set(access);
    }

    /// This worker's peer ID.
    pub(crate) fn peer_id(&self) -> PeerId {
        self.key.peer_id()
    }

    /// Records the service's description, a NoxDataType value, for
    /// [`DESCRIBE`] requests.
    pub(crate) fn set_description(&self, description: Value) {
        let _ = self.description.set(description);
    }

    /// Whether `function` takes or returns a session, and so runs on the
    /// worker its client is connected to.
    fn is_pinned(&self, function: &str) -> bool {
        self.pinned.get().is_some_and(|p| p.contains(function))
    }

    /// The law of `function` as this worker's service declares it: `once`
    /// for a function it does not know.
    pub(crate) fn law(&self, function: &str) -> Law {
        self.laws
            .get()
            .and_then(|laws| laws.get(function).map(|(law, _)| *law))
            .unwrap_or(Law::Once)
    }

    /// The effect key of `function`, if its service declares one.
    pub(crate) fn effect_key(&self, function: &str) -> Option<EffectKey> {
        self.laws
            .get()
            .and_then(|laws| laws.get(function))
            .and_then(|(_, key)| key.clone())
    }

    /// Whether a call of `function` may be sent more than once: by its
    /// law (`read-only` or `idempotent`), or because it names an effect
    /// key, so that the callee takes each key once.
    pub(crate) fn may_repeat(&self, function: &str) -> bool {
        self.law(function).may_repeat() || self.effect_key(function).is_some()
    }

    /// The pedigree of a call of `function` with `args` that this worker
    /// makes: a child of the call it runs in this task, or else a new
    /// root, which stays open while the guard lives.
    pub(crate) fn begin(
        &self,
        parent: Option<Pedigree>,
        function: &str,
        args: &[Value],
    ) -> (Pedigree, Option<RootGuard>) {
        match parent.or_else(crate::pedigree::current) {
            Some(p) => (self.roots.refresh(p.child(function, args)), None),
            None => {
                let (p, guard) = self.roots.open(None);
                (p, Some(guard))
            }
        }
    }

    fn now(&self) -> Duration {
        self.driver.since(self.started)
    }

    fn hello(&self) -> Hello {
        Hello {
            version: wire::VERSION,
            service: Some(self.service.clone()),
            digest: Some(self.digest.clone()),
            listen: self.listen.get().cloned(),
            incarnation: Some(self.incarnation),
            credential: self.credential.clone(),
            detail: self.detail.lock().expect("detail lock").clone(),
        }
    }

    /// The hello this worker sends, for a join handshake before the mesh
    /// starts.
    pub(crate) fn hello_from(
        service: &str,
        digest: &str,
        listen: &str,
        incarnation: Incarnation,
        credential: &[u8],
        detail: &Detail,
    ) -> Hello {
        Hello {
            version: wire::VERSION,
            service: Some(service.to_string()),
            digest: Some(digest.to_string()),
            listen: Some(listen.to_string()),
            incarnation: Some(incarnation),
            credential: credential.to_vec(),
            detail: detail.clone(),
        }
    }

    pub(crate) fn meta(&self) -> BTreeMap<String, String> {
        let mut meta = wire::member_meta(
            &self.service,
            &self.digest,
            &self.addrs.lock().expect("addrs lock"),
            &self.detail.lock().expect("detail lock"),
        );
        meta.extend(self.holds.values().filter_map(|l| l.advert()));
        meta.insert(wire::META_PEER.into(), self.key.peer_id().to_string());
        meta.insert(wire::META_START.into(), self.incarnation.to_string());
        let via = self.relays.via();
        if !via.is_empty() {
            meta.insert(wire::META_VIA.into(), via);
        }
        meta.extend(self.announced.lock().expect("announced lock").clone());
        meta
    }

    /// What this worker announces under the metadata key `key`, if anything.
    pub(crate) fn announced(&self, key: &str) -> Option<String> {
        self.announced
            .lock()
            .expect("announced lock")
            .get(key)
            .cloned()
    }

    /// Announces `value` under the metadata key `key` (removes it, with
    /// `None`), and gossips the new metadata.
    pub(crate) fn announce(self: &Arc<Self>, key: &str, value: Option<String>) {
        {
            let mut announced = self.announced.lock().expect("announced lock");
            match value {
                Some(v) => announced.insert(key.to_string(), v),
                None => announced.remove(key),
            };
        }
        self.publish_meta();
    }

    /// Gossips this worker's metadata again, after a change that the
    /// metadata reflects. Runs in a task, so the caller may hold locks.
    pub(crate) fn publish_meta(self: &Arc<Self>) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            let meta = mesh.meta();
            mesh.step_view(view::Input::SetMeta(meta));
        });
    }

    /// The value that each member in the view, other than this worker,
    /// gives the metadata key `key`, by worker.
    pub(crate) fn peer_meta_of(&self, key: &str) -> BTreeMap<WorkerId, String> {
        self.with_membership(|m| {
            m.members()
                .filter(|m| m.id != self.me && m.status.in_view())
                .filter_map(|m| Some((m.id, m.meta.get(key)?.clone())))
                .collect()
        })
        .unwrap_or_default()
    }

    /// Reports a fault to the program.
    pub(crate) fn fault(&self, message: String) {
        self.events.emit(Event::Fault(message));
    }

    /// The addresses this worker advertises: its member address first.
    pub(crate) fn addrs(&self) -> Vec<String> {
        self.listen
            .get()
            .into_iter()
            .cloned()
            .chain(self.addrs.lock().expect("addrs lock").iter().cloned())
            .collect()
    }

    /// Announces other addresses and a new detail to the group.
    pub(crate) fn update(self: &Arc<Self>, addrs: Vec<String>, detail: Detail) {
        *self.addrs.lock().expect("addrs lock") = addrs;
        *self.detail.lock().expect("detail lock") = detail;
        let meta = self.meta();
        self.step_view(view::Input::SetMeta(meta));
    }

    /// Runs `f` on the membership state machine, once it runs.
    pub(crate) fn with_membership<R>(&self, f: impl FnOnce(&Membership) -> R) -> Option<R> {
        self.core
            .lock()
            .expect("core lock")
            .view
            .as_ref()
            .map(|v| f(v.membership()))
    }

    /// What the group knows about worker `id`.
    pub(crate) fn peer_info(&self, id: WorkerId) -> Option<PeerInfo> {
        self.core
            .lock()
            .expect("core lock")
            .view
            .as_ref()?
            .peer_info(id)
    }

    // ----- links -----------------------------------------------------------

    /// Starts serving `listeners`: accepts connections, runs membership
    /// (joining through `join`, or starting a group of its own), and keeps
    /// the state replicas in sync. `addr` is the member address, which the
    /// first listener serves; the other listeners' addresses are advertised
    /// next to it. `listed` is the join answer's member list (`None` for a
    /// worker that starts a group), and `complete` is told once the first
    /// view is complete. Returns at once; the work runs in tasks.
    pub(crate) fn start(
        self: &Arc<Self>,
        listeners: Vec<Box<dyn Listener>>,
        addr: String,
        join: Vec<String>,
        listed: Option<Vec<WorkerId>>,
        complete: Arc<tokio::sync::watch::Sender<bool>>,
    ) {
        let addrs = listeners.iter().skip(1).map(|l| l.local_addr().to_string());
        *self.addrs.lock().expect("addrs lock") = addrs.collect();
        {
            // A link opened before now said hello as a client's: calls to
            // a member open another.
            let mut pool = self.pool.lock().expect("pool lock");
            let _ = self.listen.set(addr.clone());
            pool.retain(|_, l| l.named);
        }
        let _ = self.complete.set(complete);
        let membership = Membership::new(
            self.me,
            addr,
            self.meta(),
            MembershipConfig::default(),
            NodeDraws::new(self.draw_key.clone(), self.me, self.incarnation),
        );
        self.core.lock().expect("core lock").view = Some(ViewMachine::new(membership, listed));
        self.step_view_then(view::Input::Join(join), || self.in_group.notify_waiters());

        for listener in listeners {
            let mesh = Arc::downgrade(self);
            let task = self.driver.spawn(async move {
                loop {
                    let accepted = listener.accept().await;
                    let Some(m) = mesh.upgrade() else { break };
                    match accepted {
                        Ok(conn) if m.refuses_direct(&conn.peer_id()) => {
                            m.driver.spawn(async move { conn.close().await });
                        }
                        Ok(conn) => {
                            m.adopt(conn);
                        }
                        Err(LinkError::Closed) => break,
                        Err(_) => {}
                    }
                }
            });
            self.tasks.lock().expect("tasks lock").push(task);
        }
        self.pace();
        for hold in self.holds.values() {
            let task = self.driver.spawn(hold.clone().drive(Arc::downgrade(self)));
            self.tasks.lock().expect("tasks lock").push(task);
        }
        for lending in self.lending.values() {
            let task = self
                .driver
                .spawn(lending.clone().drive(Arc::downgrade(self)));
            self.tasks.lock().expect("tasks lock").push(task);
        }
    }

    /// Hands the pacer's ticks to the core and to the parts of the worker
    /// that still keep rounds of their own. Before the worker starts, the
    /// ticks only count: the waits of a program that calls from its start
    /// end, and nothing takes a round.
    fn pace(self: &Arc<Self>) {
        let mesh = Arc::downgrade(self);
        let mut entropy = Every::pace(crate::replicas::ANTI_ENTROPY);
        let mut holds: Vec<_> = self
            .holds
            .values()
            .map(|h| (h.clone(), Every::pace(h.pace())))
            .collect();
        let mut blobs: Vec<_> = self
            .blobs
            .values()
            .map(|b| (b.clone(), Every::pace(machines::blobs::ROUND)))
            .collect();
        self.driver.drive(move || {
            let Some(m) = mesh.upgrade() else {
                return false;
            };
            m.step_core_then(machines::Input::Tick, || {});
            if entropy.tick() {
                m.anti_entropy();
            }
            // Holds and blobs take no rounds once the worker leaves.
            if !m.driver.stopped() {
                for (hold, every) in &mut holds {
                    if every.tick() {
                        hold.round(&m);
                    }
                }
                for (blob, every) in &mut blobs {
                    if every.tick() {
                        blob.unreachable(&m);
                    }
                }
            }
            true
        });
    }

    /// Feeds `input` to the `links` state machine and gives its outputs.
    pub(crate) fn step_links(&self, input: links::Input) -> Vec<links::Output> {
        let mut out = Vec::new();
        self.core
            .lock()
            .expect("core lock")
            .step(machines::Input::Links(input), &mut out);
        out.into_iter()
            .filter_map(|o| match o {
                machines::Output::Links(o) => Some(o),
                _ => None,
            })
            .collect()
    }

    /// Feeds `input` to the `effects` state machine, and gives what it
    /// gives: the outputs of the attempt the input was for.
    pub(crate) fn step_effects(
        &self,
        input: machines::effects::EffectsInput,
    ) -> Vec<(u64, machines::effects::Output)> {
        let mut out = Vec::new();
        self.core
            .lock()
            .expect("core lock")
            .step(machines::Input::Effects(input), &mut out);
        out.into_iter()
            .filter_map(|o| match o {
                machines::Output::Effects(id, o) => Some((id, o)),
                _ => None,
            })
            .collect()
    }

    /// Forgets which members a direct link failed to (tests only).
    #[cfg(test)]
    pub(crate) fn forget_direct_failures(&self) {
        let ids: Vec<WorkerId> = self.view().members().to_vec();
        for id in ids {
            self.step_links(links::Input::DirectFailed(id, false));
        }
    }

    /// The count of the pacer's ticks, to wait on.
    pub(crate) fn pacer(&self) -> tokio::sync::watch::Receiver<u64> {
        self.driver.pacer()
    }

    /// Waits for `n` ticks of the pacer: `true`, or `false` as soon as the
    /// worker leaves.
    pub(crate) async fn ticks(&self, n: u64) -> bool {
        self.driver.ticks(n).await
    }

    /// Feeds `input` to the `view` state machine, if it runs, and carries
    /// out what it gives.
    pub(crate) fn step_view(self: &Arc<Self>, input: view::Input) {
        self.step_view_then(input, || {});
    }

    /// Feeds `input` to the `view` state machine and carries out what it
    /// gives, running `then` after the step and before the outputs. The
    /// view the machine gives is taken while it is locked, so that the
    /// worker's view follows the machine's steps in order.
    fn step_view_then(self: &Arc<Self>, input: view::Input, then: impl FnOnce()) {
        self.step_core_then(machines::Input::View(input), then);
    }

    /// Feeds `input` to the core and carries out what it gives, running
    /// `then` after the step and before the outputs. The view the core
    /// gives is taken while it is locked, so that the worker's view follows
    /// the core's steps in order.
    fn step_core_then(self: &Arc<Self>, input: machines::Input, then: impl FnOnce()) {
        let mut out = Vec::new();
        let mut blobs = Vec::new();
        {
            let mut core = self.core.lock().expect("core lock");
            core.step(input, &mut out);
            // What the `blobs` machines give is queued in the order of the
            // core's steps, and carried out once the core is free.
            let mut batches: BTreeMap<String, Vec<machines::blobs::Output>> = BTreeMap::new();
            let mut rest = Vec::with_capacity(out.len());
            for o in out.drain(..) {
                match o {
                    machines::Output::Blobs(name, o) => batches.entry(name).or_default().push(o),
                    o => rest.push(o),
                }
            }
            out = rest;
            for (name, outputs) in batches {
                if let Some(blob) = self.blobs.get(&name) {
                    blob.queue(outputs);
                    blobs.push(blob);
                }
            }
            if let Some(view) = out.iter().rev().find_map(|o| match o {
                machines::Output::View(view::Output::ViewChanged(v)) => Some(v),
                _ => None,
            }) {
                *self.view.write().expect("view lock") = view.clone();
            }
        }
        then();
        // What `links` gives answers the input that asked; a tick gives
        // nothing of it.
        let view = out
            .into_iter()
            .filter_map(|o| match o {
                machines::Output::View(o) => Some(o),
                _ => None,
            })
            .collect();
        self.apply_view(view);
        for blob in blobs {
            blob.carry(self);
        }
    }

    /// Asks the `blobs` state machine of the declared object `name`.
    pub(crate) fn with_blobs<R>(
        &self,
        name: &str,
        f: impl FnOnce(&machines::blobs::Blobs) -> R,
    ) -> R {
        let core = self.core.lock().expect("core lock");
        f(core.blobs.get(name).expect("a declared blob object"))
    }

    /// Feeds `input` to the `blobs` state machine of the object `name`, and
    /// hands what it gives to `queue` while the core is locked, so that it
    /// is queued in the order of the steps.
    pub(crate) fn step_blobs(
        &self,
        name: &str,
        input: machines::blobs::Input,
        queue: impl FnOnce(Vec<machines::blobs::Output>),
    ) {
        let mut out = Vec::new();
        let mut core = self.core.lock().expect("core lock");
        core.step(machines::Input::Blobs(name.to_string(), input), &mut out);
        let outputs = out
            .into_iter()
            .filter_map(|o| match o {
                machines::Output::Blobs(_, o) => Some(o),
                _ => None,
            })
            .collect();
        queue(outputs);
    }

    /// Takes in which start of a member its metadata names.
    fn hear_of(self: &Arc<Self>, event: &noxerve_membership::Event) {
        use noxerve_membership::Event as E;
        let (E::Joined(id) | E::Updated(id) | E::Recovered(id)) = *event else {
            return;
        };
        let start = self
            .with_membership(|m| m.member(id)?.meta.get(wire::META_START)?.parse().ok())
            .flatten();
        if let Some(incarnation) = start
            && id != self.me
        {
            // A worker that is behind learns it from a link's refusal.
            let _ = self.hear(id, incarnation);
        }
    }

    /// Takes in that `worker` started as `incarnation`; fails with the
    /// newest start known if that is a later one.
    fn hear(
        self: &Arc<Self>,
        worker: WorkerId,
        incarnation: Incarnation,
    ) -> Result<(), Incarnation> {
        if self.starts.hear(worker, incarnation)? && !self.driver.stopped() {
            let (mesh, starts) = (self.clone(), self.starts.clone());
            self.driver.spawn(async move {
                let stored = mesh.driver.block(move || starts.store()).await;
                if let Err(e) = stored.flatten() {
                    mesh.fault(format!("cannot store the starts of other workers: {e}"));
                }
            });
        }
        Ok(())
    }

    /// Another worker knows the start `newest` of this worker, later than
    /// this one: what this one answers may count for nothing, so it ends.
    /// The next start takes a later incarnation.
    fn superseded(self: &Arc<Self>, newest: Incarnation) {
        if self.over.swap(true, Ordering::Relaxed) {
            return;
        }
        let (mesh, starts) = (self.clone(), self.starts.clone());
        self.driver.spawn(async move {
            let stored = mesh.driver.block(move || starts.passed(newest)).await;
            if let Err(e) = stored.flatten() {
                mesh.fault(format!("cannot store the incarnation {newest}: {e}"));
            }
            mesh.halt();
            mesh.events.emit(Event::Superseded {
                incarnation: newest,
            });
            mesh.close_links().await;
        });
    }

    /// Stops every round, listener and hold, without a word to the group.
    fn halt(&self) {
        self.driver.stop();
        for task in self.tasks.lock().expect("tasks lock").drain(..) {
            task.abort();
        }
        for hold in self.holds.values() {
            hold.stop();
        }
    }

    /// Leaves the group, tells a few members, stops listening and closes
    /// every link.
    pub async fn leave(self: &Arc<Self>) {
        // Assigned holds move to their next candidate, and other holds this
        // worker has are released, while the holds' rounds still run.
        for hold in self.holds.values() {
            hold.hand_off(self).await;
        }
        self.halt();
        let running = self.core.lock().expect("core lock").view.is_some();
        self.step_view_then(view::Input::Leave, || self.in_group.notify_waiters());
        if running {
            // Let the announcements go out.
            self.driver
                .platform()
                .sleep(Duration::from_millis(200))
                .await;
        }
        self.close_links().await;
    }

    async fn close_links(&self) {
        let links: Vec<_> = self
            .links
            .lock()
            .expect("links lock")
            .values()
            .cloned()
            .collect();
        let closing: Vec<_> = links
            .into_iter()
            .map(|link| self.driver.run(async move { link.conn.close().await }))
            .collect();
        let closed = self.driver.deadline(Duration::from_secs(3));
        let all = async {
            for link in closing {
                link.join().await;
            }
        };
        let _ = self.driver.within(closed, all).await;
    }

    /// Takes in a new connection: hello first, then frames until it closes.
    fn adopt(self: &Arc<Self>, conn: Box<dyn Connection>) -> Arc<Link> {
        self.adopt_with(conn, None)
    }

    /// Takes in a new connection: direct, or relayed through `hop`.
    fn adopt_with(
        self: &Arc<Self>,
        conn: Box<dyn Connection>,
        hop: Option<relay::Hop>,
    ) -> Arc<Link> {
        let conn: Arc<dyn Connection> = Arc::from(conn);
        let (out, outbox) = mpsc::unbounded_channel::<Outgoing>();
        let (bulk, bulk_box) = mpsc::unbounded_channel::<Bulk>();
        let queues = Arc::new(Queues::default());
        let id = self.next_link.fetch_add(1, Ordering::Relaxed) + 1;
        let peer = conn.peer_id();
        let link = Arc::new(Link {
            driver: self.driver.clone(),
            id,
            peer,
            worker: worker_id(&peer),
            local: conn.local_peer(),
            relayed: hop.is_some(),
            opened: hop.is_some_and(|h| h.opened),
            via: hop.map(|h| h.via),
            gone: Notify::new(),
            named: self.listen.get().is_some(),
            hello: OnceLock::new(),
            greeted: tokio::sync::watch::Sender::new(None),
            dialed: OnceLock::new(),
            admitted: AtomicBool::new(false),
            member: AtomicBool::new(false),
            out,
            bulk,
            queues: queues.clone(),
            conn: conn.clone(),
            next_request: AtomicU64::new(0),
            pending: Mutex::new(BTreeMap::new()),
            exports: Mutex::new(Exports::default()),
            imports: Mutex::new(Imports::default()),
            presented: Mutex::default(),
            sent: Mutex::default(),
            closed: AtomicBool::new(false),
            counts: self.jobs.clone(),
            held: KeptRoots::new(self.roots.clone()),
        });
        self.links
            .lock()
            .expect("links lock")
            .insert(id, link.clone());
        let mut hello = self.hello();
        if !link.named {
            hello.listen = None;
        }
        let _ = link.post(&Frame::Hello(hello));

        // On a relayed link, bulk frames wait for the direct link they
        // travel over.
        let pressure: Option<Pressure> = hop.map(|h| {
            let mesh = Arc::downgrade(self);
            Box::new(move || {
                mesh.upgrade().is_some_and(|m| {
                    m.pool
                        .lock()
                        .expect("pool lock")
                        .get(&h.via)
                        .is_some_and(|l| l.queues.main.load(Ordering::Relaxed) > RELAY_WINDOW)
                })
            }) as Pressure
        });
        self.driver.spawn(write_loop(
            self.driver.clone(),
            conn.clone(),
            outbox,
            bulk_box,
            queues,
            pressure,
        ));
        let mesh = Arc::downgrade(self);
        let reader = link.clone();
        self.driver.spawn(async move {
            while let Ok(Some(bytes)) = reader.conn.recv().await {
                let Some(m) = mesh.upgrade() else { break };
                match wire::decode(&bytes) {
                    Ok(frame) => m.dispatch(&reader, frame),
                    Err(_) => break,
                }
            }
            if let Some(m) = mesh.upgrade() {
                m.closed(&reader);
            } else {
                reader.shut();
            }
        });
        link
    }

    /// A link closed: forget it, and everything it lent or borrowed.
    fn closed(self: &Arc<Self>, link: &Arc<Link>) {
        self.links.lock().expect("links lock").remove(&link.id);
        {
            let mut pool = self.pool.lock().expect("pool lock");
            if pool.get(&link.worker).is_some_and(|l| Arc::ptr_eq(l, link)) {
                pool.remove(&link.worker);
            }
        }
        link.shut();
        link.held.close();
        self.relay_closed(link.id);
        // A wait for an effect record sent over the link may be lost: the
        // attempts that wait read their record again, and ask again.
        if link.is_member() {
            self.effects.done.notify_waiters();
        }
        for lending in self.lending.values() {
            lending.closed(self, link.id);
        }
        let _ = self.jobs.send(Job::Closed(link.id));
    }

    /// Opens a link to the worker listening at `addr`, or gives the pooled
    /// one: to a member, or to a worker of another service that a
    /// kernel-mode worker calls.
    ///
    /// A link is open once the peer's hello has come: what a frame carries
    /// depends on who the peer is. The ticks a dial may take count for the
    /// hello too, so a peer that takes the connection and stays silent is
    /// one that did not answer.
    pub(crate) async fn dial(self: &Arc<Self>, addr: &str) -> Result<Arc<Link>, Failure> {
        let unavailable = |why: String| Failure::new(FailureKind::Unavailable, why);
        let gate = self
            .dials
            .lock()
            .expect("dials lock")
            .entry(addr.to_string())
            .or_default()
            .clone();
        let _turn = gate.lock().await;
        if let Some(link) = self.pooled_at(addr) {
            return Ok(link);
        }
        if let [links::Output::Refuse { .. }] = self.step_links(links::Input::Dial(addr.into()))[..]
        {
            return Err(unavailable(format!("{addr} did not answer just now")));
        }
        let parsed: LinkAddr = addr
            .parse()
            .map_err(|e| unavailable(format!("{addr}: {e}")))?;
        let limit = self.driver.after(DIAL_TICKS);
        let conn = match self.driver.dial(&parsed).await {
            Ok(conn) if self.refuses_direct(&conn.peer_id()) => {
                conn.close().await;
                self.step_links(links::Input::Failed(addr.into()));
                return Err(unavailable(format!("{addr}: no direct link")));
            }
            Ok(conn) => conn,
            Err(DialError::Link(e)) => {
                self.step_links(links::Input::Failed(addr.into()));
                return Err(unavailable(format!("{addr}: {e}")));
            }
            Err(DialError::Timeout) => {
                self.step_links(links::Input::Failed(addr.into()));
                return Err(Failure::new(
                    FailureKind::Timeout,
                    format!("{addr} did not answer"),
                ));
            }
        };
        let link = self.adopt(conn);
        link.dialed.set(addr.to_string()).ok();
        if let Err(f) = self.greeted(&link, limit).await {
            self.step_links(links::Input::Failed(addr.into()));
            return Err(Failure::new(f.kind, format!("{addr}: {}", f.message)));
        }
        self.step_links(links::Input::Opened(addr.into()));
        let mut pool = self.pool.lock().expect("pool lock");
        if link.named || self.listen.get().is_none() {
            pool.entry(link.worker).or_insert_with(|| link.clone());
        }
        drop(pool);
        Ok(link)
    }

    /// Waits until the peer of `link`, which this worker opened, has said
    /// hello and is admitted. A link that closes first, or whose peer says
    /// nothing until `limit`, fails, and is closed.
    async fn greeted(&self, link: &Arc<Link>, limit: Deadline) -> Result<(), Failure> {
        let mut greeted = link.greeted.subscribe();
        let failure = match self
            .driver
            .within(limit, greeted.wait_for(Option::is_some))
            .await
        {
            Ok(Ok(answer)) if *answer == Some(true) => return Ok(()),
            Ok(_) => Failure::new(
                FailureKind::Unavailable,
                "the link closed before the peer was admitted",
            ),
            Err(_) => Failure::new(FailureKind::Timeout, "the peer did not say hello"),
        };
        let conn = link.conn.clone();
        self.driver.spawn(async move { conn.close().await });
        Err(failure)
    }

    fn pooled_at(&self, addr: &str) -> Option<Arc<Link>> {
        self.pool
            .lock()
            .expect("pool lock")
            .values()
            .find(|l| l.dialed.get().is_some_and(|a| a == addr) && !l.is_closed())
            .cloned()
    }

    // ----- membership ------------------------------------------------------

    /// Carries out what the `view` state machine gave, in order.
    fn apply_view(self: &Arc<Self>, out: Vec<view::Output>) {
        for o in out {
            match o {
                view::Output::Send {
                    to,
                    addr,
                    via,
                    message,
                } => self.send_membership(to, addr, via, message),
                // The core's wiring gives the new view to `calls`.
                view::Output::ViewChanged(_) => {}
                view::Output::Member(event) => {
                    self.hear_of(&event);
                    for hold in self.holds.values() {
                        hold.member_event(self, &event);
                    }
                    // A claim's start may be over: the attempts that wait
                    // read their record again.
                    self.effects.done.notify_waiters();
                }
                view::Output::Gone(id) => {
                    self.effects.done.notify_waiters();
                    let gone = self.pool.lock().expect("pool lock").remove(&id);
                    if let Some(link) = gone {
                        self.driver.spawn(async move { link.conn.close().await });
                    }
                }
                view::Output::Event(e) => self.events.emit(e),
                view::Output::InGroup => self.in_group.notify_waiters(),
                view::Output::Round => self.refresh_via(),
                // Every few rounds, collect the effect records this worker
                // wrote.
                view::Output::Sweep => effects::sweep(self),
                view::Output::Complete(view) => {
                    self.events.emit(Event::ViewComplete(view));
                    if let Some(complete) = self.complete.get() {
                        complete.send_replace(true);
                    }
                }
            }
        }
    }

    /// Sends a membership message: to member `to` over its link, to the
    /// address `addr`, or back on link `via`.
    fn send_membership(
        self: &Arc<Self>,
        to: Option<WorkerId>,
        addr: Option<String>,
        via: Option<u64>,
        message: noxerve_membership::Message,
    ) {
        let frame = Frame::Membership(message);
        let via = via.and_then(|id| self.links.lock().expect("links lock").get(&id).cloned());
        match (addr, to, via) {
            (None, _, Some(link)) => {
                let _ = link.post(&frame);
            }
            (None, Some(id), None) => {
                let mesh = self.clone();
                self.driver.spawn(async move {
                    if let Ok(link) = mesh.member_link(id).await {
                        let _ = link.post(&frame);
                    }
                });
            }
            (None, None, None) => {}
            (Some(addr), to, _) => {
                let pooled = to.and_then(|id| {
                    self.pool
                        .lock()
                        .expect("pool lock")
                        .get(&id)
                        .filter(|l| !l.is_closed())
                        .cloned()
                });
                if let Some(link) = pooled {
                    let _ = link.post(&frame);
                    return;
                }
                let mesh = self.clone();
                self.driver.spawn(async move {
                    match mesh.dial(&addr).await {
                        Ok(link) if to.is_none_or(|id| id == link.worker) => {
                            let _ = link.post(&frame);
                        }
                        Ok(_) => {}
                        // A join request that could not go out: the join
                        // tries the next address at once.
                        Err(_) if to.is_none() => mesh.step_view(view::Input::Unreachable(addr)),
                        Err(_) => {}
                    }
                });
            }
        }
    }

    // ----- frames ----------------------------------------------------------

    fn dispatch(self: &Arc<Self>, link: &Arc<Link>, frame: Frame) {
        match frame {
            Frame::Hello(hello) => {
                if link.hello.get().is_some() {
                    return;
                }
                if hello.version != wire::VERSION {
                    let message = format!(
                        "this worker speaks envelope version {}, not {}",
                        wire::VERSION,
                        hello.version
                    );
                    self.refuse(link, 0, RefusedReason::Unknown, message);
                    return;
                }
                let member = link.named
                    && hello.service.as_deref() == Some(self.service.as_str())
                    && hello.digest.as_deref() == Some(self.digest.as_str())
                    && hello.listen.is_some()
                    && link.worker != self.me;
                let role = match (&hello.service, &hello.listen) {
                    (Some(service), Some(_)) => Role::Worker {
                        service: service.clone(),
                        same_group: member,
                    },
                    _ => Role::Client,
                };
                // The hello's credential, checked as an admission
                // credential: for the peer's service, or for a client this
                // worker's, from the peer ID the link proved.
                let admission = match &self.credentials {
                    Some(c) if !hello.credential.is_empty() => {
                        let service = match &role {
                            Role::Worker { service, .. } => service.as_str(),
                            Role::Client => self.service.as_str(),
                        };
                        let request =
                            noxerve_credential::Request::admit(service).with_peer(link.peer.0);
                        Some(c.check(&hello.credential, &request))
                    }
                    _ => None,
                };
                let decision = (self.admit)(&Presented {
                    peer: link.peer,
                    worker: link.worker,
                    role: &role,
                    credential: &hello.credential,
                    admission: admission.as_ref(),
                    detail: &hello.detail,
                    local: link.local,
                });
                let incarnation = hello.incarnation.filter(|_| member);
                let _ = link.hello.set(hello);
                if let Decision::Deny(why) = decision {
                    self.refuse(link, 0, RefusedReason::Denied, why);
                    return;
                }
                // A start older than one this worker knows is over.
                if let Some(incarnation) = incarnation {
                    if let Err(newest) = self.hear(link.worker, incarnation) {
                        self.refuse_older(link, newest);
                        return;
                    }
                    // The hold voters learn which lifetime of the worker
                    // runs.
                    for hold in self.holds.values() {
                        hold.lifetime(link.worker, incarnation);
                    }
                    self.roots.lifetime(link.worker, incarnation);
                }
                link.admitted.store(true, Ordering::Relaxed);
                link.member.store(member, Ordering::Relaxed);
                if member {
                    self.pool_member(link);
                }
                link.greeted.send_replace(Some(true));
            }
            Frame::Refused(refused) => {
                // The peer refused this worker. Requests waiting on the
                // link fail as it closes. Only a worker of the group knows
                // of a later start.
                if let Some(newest) = refused.incarnation
                    && refused.reason == RefusedReason::Superseded
                    && newest > self.incarnation
                    && link.is_member()
                {
                    self.superseded(newest);
                }
                link.shut();
                let conn = link.conn.clone();
                self.driver.spawn(async move { conn.close().await });
            }
            _ if !link.is_admitted() => {}
            Frame::Join(join) => {
                let mesh = self.clone();
                let link = link.clone();
                self.driver.spawn(async move {
                    let frame = match mesh.answer_join(&link).await {
                        Ok(mut admitted) => {
                            admitted.id = join.id;
                            Frame::Admitted(admitted)
                        }
                        Err((reason, message)) => Frame::Refused(Refused {
                            id: join.id,
                            reason,
                            message,
                            incarnation: None,
                        }),
                    };
                    let _ = link.post(&frame);
                });
            }
            Frame::Admitted(_) => {}
            Frame::Membership(message) => {
                if !link.is_member() {
                    return;
                }
                self.step_view(view::Input::Receive {
                    from: link.worker,
                    link: link.id,
                    message,
                });
            }
            Frame::Call(mut call) => {
                // In the order the calls came: a credential presented with
                // one call may be named by the next.
                let held = link
                    .presented
                    .lock()
                    .expect("presented lock")
                    .resolve(call.credential.take(), call.credential_ref);
                let held = match held {
                    Ok(h) => h,
                    Err(f) => {
                        link.reply(call.id, Err(f));
                        return;
                    }
                };
                let handles = match link.resolve_all(&call.callables) {
                    Ok(h) => h,
                    Err(f) => {
                        link.reply(call.id, Err(f));
                        return;
                    }
                };
                let caller_peer = call
                    .caller_peer
                    .take()
                    .and_then(|p| <[u8; 32]>::try_from(p).ok())
                    .map(PeerId);
                let (pedigree, root) = match self.pedigree_of(link, &call) {
                    Ok(p) => p,
                    Err(f) => {
                        link.reply(call.id, Err(f));
                        return;
                    }
                };
                let mesh = self.clone();
                let link = link.clone();
                self.driver.spawn(async move {
                    let deadline = mesh
                        .driver
                        .deadline(Duration::from_millis(call.deadline_ms));
                    let presented = CallCredential { held, caller_peer };
                    let answer = mesh
                        .run_call(
                            &link,
                            call.function,
                            call.args,
                            handles,
                            call.key,
                            call.any,
                            presented,
                            deadline,
                            pedigree,
                        )
                        .await;
                    drop(root);
                    link.reply(call.id, answer);
                });
            }
            Frame::Invoke(invoke) => {
                let handles = match link.resolve_all(&invoke.callables) {
                    Ok(h) => h,
                    Err(f) => {
                        link.reply(invoke.id, Err(f));
                        return;
                    }
                };
                let target = match invoke.target {
                    Target::Export(e) => link.exports.lock().expect("exports lock").target(e),
                    Target::Named(local) if link.is_member() => Ok(ExportTarget::Own(local)),
                    Target::Named(_) => Err(Failure::new(
                        FailureKind::Denied,
                        "only workers of the service invoke callables by name",
                    )),
                };
                let mesh = self.clone();
                let link = link.clone();
                self.driver.spawn(async move {
                    let deadline = mesh
                        .driver
                        .deadline(Duration::from_millis(invoke.deadline_ms));
                    let answer = match target {
                        Err(f) => Err(f),
                        Ok(ExportTarget::Own(local)) => {
                            mesh.invoke_local(local, invoke.args, handles, deadline)
                                .await
                        }
                        Ok(ExportTarget::Proxy(import)) => {
                            import
                                .link
                                .invoke(
                                    Target::Export(import.export),
                                    invoke.args,
                                    handles,
                                    deadline,
                                )
                                .await
                        }
                    };
                    link.reply(invoke.id, answer);
                });
            }
            Frame::Reply(reply) => {
                let waiter = link.pending.lock().expect("pending lock").remove(&reply.id);
                let answer = match reply.result {
                    Ok(Returned { value, callables }) => {
                        link.resolve_all(&callables).map(|handles| (value, handles))
                    }
                    Err(f) => Err(f),
                };
                if let Some(waiter) = waiter {
                    let _ = waiter.send(answer);
                }
            }
            Frame::Release(Release { export, count }) => {
                link.exports
                    .lock()
                    .expect("exports lock")
                    .release(export, count);
            }
            Frame::State(StateFrame { name, message }) => {
                if link.is_member() {
                    self.state.receive(self, link, name, message);
                }
            }
            Frame::EffectWait(wait) => {
                if link.is_member() {
                    effects::wait_for(self, link.worker, wait);
                }
            }
            Frame::EffectDone(_) => {
                if link.is_member() {
                    self.effects.done.notify_waiters();
                }
            }
            Frame::Hold(HoldFrame { name, key, message }) => {
                // Every declared hold has one instance per scope; a frame
                // for a per-key instance names none of them.
                if link.is_member()
                    && key.is_none()
                    && let Some(hold) = self.holds.get(&name)
                {
                    hold.receive(self, link, message);
                }
            }
            Frame::Blob(BlobFrame { name, message }) => {
                if link.is_member()
                    && let Some(blob) = self.blobs.get(&name)
                {
                    blob.receive(self, link, message);
                }
            }
            Frame::LocalHold(request) => {
                let mesh = self.clone();
                let link = link.clone();
                self.driver.spawn(async move {
                    let result = mesh.local_hold(&link, &request).await;
                    let _ = link.post(&Frame::LocalHoldReply(LocalHoldReply {
                        id: request.id,
                        result,
                    }));
                });
            }
            Frame::LocalHoldReply(_) | Frame::LocalHoldEvent(_) => {}
            frame @ (Frame::RelayOpen(_)
            | Frame::RelayOpened(_)
            | Frame::RelayRefused(_)
            | Frame::RelayData(_)
            | Frame::RelayCredit(_)
            | Frame::RelayClose(_)) => self.relay_frame(link, frame),
        }
    }

    /// Answers a client's request about a hold this worker lends: only a
    /// client on this node, whose process the kernel named.
    async fn local_hold(
        self: &Arc<Self>,
        link: &Arc<Link>,
        request: &LocalHold,
    ) -> Result<LocalHoldAnswer, Failure> {
        if link.is_member() || link.local.is_none() {
            return Err(Failure::new(
                FailureKind::Denied,
                "a hold is lent only to clients on this node, over a Unix socket",
            ));
        }
        let Some(lending) = self.lending.get(&request.name) else {
            return Err(Failure::new(
                FailureKind::NotFound,
                format!("this worker lends no hold {}", request.name),
            ));
        };
        lending.handle(self, link, request.id, request.op).await
    }

    /// Refuses the peer on `link`: tells it why, then closes the link.
    /// The pedigree of a call that arrived on `link`. A call from another
    /// member of the group carries its own, and the mark in it is taken
    /// in; a call from anyone else is a new root of this worker, which its
    /// connection keeps open a while after the call ends, and keeps the
    /// request id it came with.
    ///
    /// The two ends must agree on which it is: an effect record under a
    /// root of this worker would end with this start, while the caller's
    /// call goes on. So a member's call without its root, and any other
    /// call with one, is refused before anything of it runs.
    fn pedigree_of(
        &self,
        link: &Arc<Link>,
        call: &Call,
    ) -> Result<(Pedigree, Option<RootGuard>), Failure> {
        let request: Option<RequestId> = call
            .request
            .as_deref()
            .and_then(|r| <[u8; 16]>::try_from(r).ok());
        if link.is_member()
            && let (Some(request), Some(root), Some(mark)) = (request, call.root, call.mark)
        {
            let p = Pedigree {
                request,
                root: noxerve_replication::effect::Root {
                    worker: root.worker,
                    incarnation: root.incarnation,
                    number: root.number,
                },
                mark,
            };
            self.roots.learn(&p);
            return Ok((self.roots.refresh(p), None));
        }
        if link.is_member() || call.root.is_some() || call.mark.is_some() {
            return Err(Failure::new(
                FailureKind::Unavailable,
                "not run: a call carries its request, root and mark between two workers of one group, and only there",
            ));
        }
        let (p, guard) = self.roots.open(request);
        Ok((p, Some(guard.hold_in(link.held.clone()))))
    }

    fn refuse(&self, link: &Arc<Link>, id: u64, reason: RefusedReason, message: String) {
        let refused = Refused {
            id,
            reason,
            message,
            incarnation: None,
        };
        self.refuse_with(link, refused);
    }

    /// Refuses the hello of a start older than `newest`, which this worker
    /// knows.
    fn refuse_older(&self, link: &Arc<Link>, newest: Incarnation) {
        let refused = Refused {
            id: 0,
            reason: RefusedReason::Superseded,
            message: format!("start {newest} of this worker is known"),
            incarnation: Some(newest),
        };
        self.refuse_with(link, refused);
    }

    fn refuse_with(&self, link: &Arc<Link>, refused: Refused) {
        let _ = link.post(&Frame::Refused(refused));
        link.admitted.store(false, Ordering::Relaxed);
        link.greeted.send_replace(Some(false));
        let conn = link.conn.clone();
        let driver = self.driver.clone();
        self.driver.spawn(async move {
            // Let the refusal go out first.
            driver.platform().sleep(Duration::from_millis(200)).await;
            conn.close().await;
        });
    }

    /// Whether the newcomer on `link` may join, and if so what it needs.
    async fn answer_join(&self, link: &Arc<Link>) -> Result<Admitted, (RefusedReason, String)> {
        if !link.is_member() {
            return Err((
                RefusedReason::Denied,
                format!(
                    "this group runs {} with package {}",
                    self.service, self.digest
                ),
            ));
        }
        // A worker that is joining itself answers once its own join
        // completes, so that workers started together find each other
        // whatever the order; the newcomer gives up on it, and tries its
        // next address, if that takes too long.
        loop {
            let woken = self.in_group.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            let joined = self.with_membership(|m| (m.is_joined(), m.has_left()));
            match joined {
                Some((true, false)) => break,
                Some((_, true)) => {
                    return Err((
                        RefusedReason::NotAnnounced,
                        "this worker has left its group".into(),
                    ));
                }
                _ => {}
            }
            tokio::select! {
                biased;
                () = woken => {}
                () = link.gone() => {
                    return Err((
                        RefusedReason::NotAnnounced,
                        "this worker is not in a group yet".into(),
                    ));
                }
            }
        }
        // A start of a worker joins once, when it starts: links from the
        // same worker id with another incarnation lead to an earlier start,
        // which is gone. They close at once; links of this start stay.
        let start = link.incarnation();
        let earlier: Vec<Arc<Link>> = self
            .links
            .lock()
            .expect("links lock")
            .values()
            .filter(|l| {
                l.id != link.id
                    && l.worker == link.worker
                    && l.is_member()
                    && !l.is_closed()
                    && l.incarnation() != start
            })
            .cloned()
            .collect();
        for other in earlier {
            self.driver.spawn(async move { other.conn.close().await });
        }
        let view = self.view();
        Ok(Admitted {
            id: 0,
            worker: link.worker,
            epoch: view.epoch(),
            members: view.members().to_vec(),
            seed: self.seed.clone(),
        })
    }

    // ----- calls -----------------------------------------------------------

    /// Runs a call that arrived on `link`: with a key on the worker
    /// responsible for it, with `any` on a worker chosen by load, and
    /// otherwise here.
    #[allow(clippy::too_many_arguments)]
    async fn run_call(
        self: &Arc<Self>,
        link: &Arc<Link>,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        key: Option<Vec<u8>>,
        any: bool,
        presented: CallCredential,
        deadline: Deadline,
        pedigree: Pedigree,
    ) -> Answer {
        if function == FUNCTIONS {
            let names = self.functions.get().cloned().unwrap_or_default();
            return Ok((
                Value::List(names.into_iter().map(Value::Text).collect()),
                vec![],
            ));
        }
        if function == MEMBERS {
            return Ok((crate::nodes::members(self), vec![]));
        }
        if function == DESCRIBE {
            return match self.description.get() {
                Some(d) => Ok((d.clone(), vec![])),
                None => Err(Failure::new(
                    FailureKind::Unavailable,
                    "this worker has not started yet",
                )),
            };
        }
        // Sessions stay with the clients that open them directly, and so
        // does what the kernel says about a client's process.
        let mut from = Origin {
            sessions: (!link.is_member()).then_some(link.id),
            local: link.local.filter(|_| !link.is_member()),
            caller: None,
            pedigree: Some(pedigree),
        };
        if function != DROP_SESSION {
            // Who called, and whether the function may run for it: checked
            // where the call enters the group, and the credential again
            // wherever it runs.
            let from_group = link.is_member();
            let peer = match presented.caller_peer {
                Some(p) if from_group => p,
                _ => link.peer,
            };
            // Until the worker knows who may call its functions, nobody
            // may: access fails closed.
            let Some(access) = self.access.get() else {
                return Err(Failure::new(
                    FailureKind::Unavailable,
                    "this worker has not started yet: who may call its functions is not set",
                ));
            };
            from.caller = credentials::admit_call(
                self.credentials.as_ref(),
                access,
                Asked {
                    service: &self.service,
                    function: &function,
                    law: self.law(&function),
                    held: presented.held,
                    peer,
                    from_group,
                },
            )?;
        }
        if function == DROP_SESSION {
            // The worker that holds the caller's sessions closes it.
            return self
                .call_local(function, args, handles, from, deadline)
                .await;
        }
        let Some(key) = key else {
            // A call runs here unless its sender lets this worker choose.
            // Even then, a call from another member runs here, so that a
            // call is forwarded at most once; so does a call from a local
            // client, whose process the kernel named to this worker only,
            // and one that takes or returns a session, which stays with
            // the client's connection.
            if !any || link.is_member() || from.local.is_some() || self.is_pinned(&function) {
                return self
                    .call_local(function, args, handles, from, deadline)
                    .await;
            }
            return self
                .route_any(function, args, handles, deadline, from, true)
                .await;
        };
        self.route(function, args, handles, key, deadline, from)
            .await
    }

    /// Runs a call on the worker responsible for `key`: here, or
    /// forwarded once. That is the first worker in placement's ranking
    /// whose load, as this worker sees it, stays within the bound (bounded
    /// loads); with no worker overloaded, the first in rank. If the
    /// function's law allows it (`read-only` or `idempotent`), a failed
    /// attempt is tried on the next workers of that order. A `once`
    /// function is sent to one worker only, whatever the caller's hint
    /// says.
    pub(crate) async fn route(
        self: &Arc<Self>,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        key: Vec<u8>,
        deadline: Deadline,
        from: Origin,
    ) -> Answer {
        let how = calls::How::Key(self.ranked(&key, true));
        self.routed(how, function, args, handles, deadline, from)
            .await
    }

    /// Runs a call without a key on one worker chosen by load: the
    /// cheapest, by calls in flight and latency, of two workers drawn from
    /// the view and, when `here` is true, this one (the power of two
    /// choices). Forwarded once if that is another worker. If the
    /// function's law allows it, a failed attempt is tried on a new choice
    /// among the workers not tried yet; a `once` function is sent to one
    /// worker only.
    pub(crate) async fn route_any(
        self: &Arc<Self>,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        deadline: Deadline,
        from: Origin,
        here: bool,
    ) -> Answer {
        let (pedigree, _root) = match from.pedigree {
            Some(p) => (p, None),
            None => self.begin(None, &function, &args),
        };
        let how = calls::How::Any {
            here,
            request: pedigree.request,
            candidates: self.candidates(),
        };
        let from = Origin {
            pedigree: Some(pedigree),
            ..from
        };
        self.routed(how, function, args, handles, deadline, from)
            .await
    }

    /// Drives a call the `calls` state machine routes: each attempt it
    /// asks for, until it gives the answer.
    async fn routed(
        self: &Arc<Self>,
        how: calls::How,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        deadline: Deadline,
        from: Origin,
    ) -> Answer {
        let repeat = self.may_repeat(&function);
        let any = matches!(how, calls::How::Any { .. });
        let (pedigree, _root) = match from.pedigree {
            Some(p) => (p, None),
            None => self.begin(None, &function, &args),
        };
        let from = Origin {
            pedigree: Some(pedigree),
            ..from
        };
        let mut out = self.step_calls(calls::Input::Route {
            how,
            repeat,
            deadline: deadline.tick(),
            now: self.driver.now(),
        });
        let mut handles = Some(handles);
        let mut answer = None;
        loop {
            match out.pop() {
                Some(calls::Output::Send { id, target, more }) => {
                    let these = take_handles(&mut handles, more);
                    let got = self
                        .attempt(
                            target,
                            &function,
                            &args,
                            these,
                            from.clone(),
                            deadline,
                            repeat,
                        )
                        .await;
                    let failure = got.as_ref().err().cloned();
                    answer = Some(got);
                    out = self.step_calls(calls::Input::Attempted {
                        id,
                        failure,
                        now: self.driver.now(),
                        candidates: any.then(|| self.candidates()),
                    });
                }
                Some(calls::Output::Return(_)) => {
                    return answer.unwrap_or_else(|| {
                        Err(Failure::new(
                            FailureKind::Unavailable,
                            "no attempt was sent",
                        ))
                    });
                }
                Some(calls::Output::Fail(_, f)) => return Err(f),
                _ => {
                    return Err(Failure::new(
                        FailureKind::Unavailable,
                        "the call was not routed",
                    ));
                }
            }
        }
    }

    /// The health a worker announces, serving if it announced none.
    fn health_of(&self, id: WorkerId) -> crate::worker::Health {
        crate::nodes::info(self, id).map_or(crate::worker::Health::Serving, |p| p.health)
    }

    /// Placement's full ranking for `key` over the view (without this
    /// worker unless `here`), with each worker's health.
    fn ranked(&self, key: &[u8], here: bool) -> Vec<(WorkerId, crate::worker::Health)> {
        let view = self.view();
        let mut ranked = self.place(key, view.members().len());
        if !here {
            ranked.retain(|&w| w != self.me);
        }
        ranked.into_iter().map(|w| (w, self.health_of(w))).collect()
    }

    /// The workers a call without a key may go to, as they stand now.
    fn candidates(&self) -> calls::Candidates {
        calls::Candidates {
            members: self
                .view()
                .members()
                .iter()
                .map(|&w| (w, self.health_of(w)))
                .collect(),
            me: (self.me, self.health_of(self.me)),
            clock: self.now(),
        }
    }

    /// Where a call with `key` goes, and its retries: placement's full
    /// ranking over the view (without this worker unless `here`), the
    /// first worker within the load bound first, then the rest in rank
    /// order.
    pub(crate) fn key_order(&self, key: &[u8], here: bool) -> Vec<WorkerId> {
        let ranked = self.ranked(key, here);
        match self.step_calls(calls::Input::Order(ranked))[..] {
            [calls::Output::Order(ref order)] => order.clone(),
            _ => Vec::new(),
        }
    }

    /// Where attempt `attempt` of the call `request` goes, without a key:
    /// the power of two choices over the view's workers not in `tried`,
    /// with this worker as a third candidate when `here` is true; this
    /// worker is left out otherwise. The two are drawn at the call's
    /// request id and the attempt (protocol.md, section 6.10), so an
    /// attempt draws the same whatever other calls drew before it.
    pub(crate) fn choose_any(
        &self,
        here: bool,
        tried: &[WorkerId],
        request: &RequestId,
        attempt: u32,
    ) -> Option<WorkerId> {
        match self.step_calls(calls::Input::Choose {
            here,
            tried: tried.to_vec(),
            request: *request,
            attempt,
            candidates: self.candidates(),
        })[..]
        {
            [calls::Output::Chosen(chosen)] => chosen,
            _ => None,
        }
    }

    /// Feeds `input` to the `calls` state machine, and gives its outputs.
    pub(crate) fn step_calls(&self, input: calls::Input) -> Vec<calls::Output> {
        let mut out = Vec::new();
        self.core
            .lock()
            .expect("core lock")
            .step(machines::Input::Calls(input), &mut out);
        out.into_iter()
            .filter_map(|o| match o {
                machines::Output::Calls(o) => Some(o),
                _ => None,
            })
            .collect()
    }

    /// The key of this worker's draws.
    pub(crate) fn draw_key(&self) -> &DrawKey {
        &self.draw_key
    }

    /// One attempt of a routed call on `target`, this worker or another,
    /// counted in what this worker knows of `target`'s load.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn attempt(
        self: &Arc<Self>,
        target: WorkerId,
        function: &str,
        args: &[Value],
        handles: Vec<Handle>,
        from: Origin,
        deadline: Deadline,
        repeat: bool,
    ) -> Answer {
        self.step_calls(calls::Input::Began(target));
        let started = self.driver.moment();
        let answer = if target == self.me {
            self.call_local(function.to_string(), args.to_vec(), handles, from, deadline)
                .await
        } else {
            let presenting = from.caller.as_deref().map(Caller::presenting);
            self.call_member(
                target,
                function,
                args.to_vec(),
                handles,
                presenting.as_ref(),
                deadline,
                repeat,
                from.pedigree.as_ref(),
            )
            .await
        };
        let ok = !matches!(&answer, Err(f) if f.is_retryable());
        let took = self.driver.since(started);
        self.step_calls(calls::Input::Ended {
            worker: target,
            clock: self.now(),
            took,
            ok,
        });
        answer
    }

    /// Hands a call to this worker. A call of a function that names an
    /// effect key runs through the key's records: at most once for the
    /// key, whichever worker of the group it reaches.
    pub(crate) async fn call_local(
        self: &Arc<Self>,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        from: Origin,
        deadline: Deadline,
    ) -> Answer {
        let _running = self.in_flight.enter();
        let (pedigree, _root) = match from.pedigree {
            Some(p) => (p, None),
            None => self.begin(None, &function, &args),
        };
        let from = Origin {
            pedigree: Some(pedigree),
            ..from
        };
        let Some(key) = self.effect_key(&function) else {
            return self.send_job(function, args, handles, from, deadline).await;
        };
        let Some(value) = args.get(key.param).cloned() else {
            return Err(Failure::new(
                FailureKind::Invalid,
                format!("expected at least {} argument(s)", key.param + 1),
            ));
        };
        let all = args.clone();
        let body = self.send_job(function, args, handles, from, deadline);
        effects::run(self, &key.function, &value, &all, pedigree, deadline, body).await
    }

    /// Gives a call to this worker's functions, and waits for its answer.
    async fn send_job(
        &self,
        function: String,
        args: Vec<Value>,
        handles: Vec<Handle>,
        from: Origin,
        deadline: Deadline,
    ) -> Answer {
        let (reply, answer) = oneshot::channel();
        self.jobs
            .send(Job::Call {
                function,
                args,
                handles,
                sessions: from.sessions,
                local: from.local,
                caller: from.caller,
                pedigree: from.pedigree,
                reply,
            })
            .map_err(|_| Failure::new(FailureKind::Unavailable, "the worker stopped"))?;
        wait(&self.driver, answer, deadline).await
    }

    /// Hands an invocation of one of its callables to this worker.
    pub(crate) async fn invoke_local(
        &self,
        local_id: u64,
        args: Value,
        handles: Vec<Handle>,
        deadline: Deadline,
    ) -> Answer {
        let _running = self.in_flight.enter();
        let (reply, answer) = oneshot::channel();
        self.jobs
            .send(Job::Invoke {
                local_id,
                args,
                handles,
                reply,
            })
            .map_err(|_| Failure::new(FailureKind::Unavailable, "the worker stopped"))?;
        wait(&self.driver, answer, deadline).await
    }

    /// `peer.call`: calls `function` on worker `target` of this service,
    /// on behalf of `caller` if the call is made for one, as the call
    /// `pedigree` names.
    pub(crate) async fn peer_call(
        self: &Arc<Self>,
        target: WorkerId,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        caller: Option<&Caller>,
        pedigree: Pedigree,
    ) -> Answer {
        if !self.view().contains(target) {
            return Err(Failure::new(
                FailureKind::NotFound,
                format!("no worker {target}"),
            ));
        }
        let deadline = self.driver.deadline(CALL_DEADLINE);
        self.step_calls(calls::Input::Began(target));
        let started = self.driver.moment();
        let repeat = self.may_repeat(function);
        let presenting = caller.map(Caller::presenting);
        let answer = self
            .call_member(
                target,
                function,
                args,
                handles,
                presenting.as_ref(),
                deadline,
                repeat,
                Some(&pedigree),
            )
            .await;
        let ok = !matches!(&answer, Err(f) if f.is_retryable());
        let took = self.driver.since(started);
        self.step_calls(calls::Input::Ended {
            worker: target,
            clock: self.now(),
            took,
            ok,
        });
        answer
    }

    /// Calls `function` on every other worker in the view, all at once, on
    /// behalf of `caller` if the call is made for one. Every copy carries
    /// the call's `pedigree`.
    pub(crate) async fn broadcast(
        self: &Arc<Self>,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        caller: Option<Arc<Caller>>,
        pedigree: Pedigree,
    ) -> Vec<(WorkerId, Answer)> {
        let others: Vec<WorkerId> = self
            .view()
            .members()
            .iter()
            .copied()
            .filter(|&w| w != self.me)
            .collect();
        let mut calls = Vec::with_capacity(others.len());
        for &w in &others {
            let mesh = self.clone();
            let function = function.to_string();
            let args = args.clone();
            let handles: Vec<Handle> = handles.iter().map(Handle::duplicate).collect();
            let caller = caller.clone();
            calls.push(self.driver.run(async move {
                mesh.peer_call(w, &function, args, handles, caller.as_deref(), pedigree)
                    .await
            }));
        }
        drop(handles);
        let mut answers: Vec<Option<Answer>> = Vec::with_capacity(others.len());
        for call in calls {
            answers.push(call.join().await);
        }
        others
            .into_iter()
            .zip(answers)
            .map(|(w, a)| {
                let a = a.unwrap_or_else(|| {
                    Err(Failure::new(
                        FailureKind::Unavailable,
                        "the call did not finish",
                    ))
                });
                (w, a)
            })
            .collect()
    }

    /// Invokes a callable held by this worker, wherever it lives. Own
    /// callables are not handled here.
    pub(crate) async fn invoke(
        self: &Arc<Self>,
        handle: &Handle,
        args: Value,
        handles: Vec<Handle>,
    ) -> Answer {
        let deadline = self.driver.deadline(CALL_DEADLINE);
        match &handle.route {
            Route::Import(import) => {
                import
                    .link
                    .invoke(Target::Export(import.export), args, handles, deadline)
                    .await
            }
            Route::Named => {
                let owner = handle.name().owner;
                let link = self.member_link(owner).await.map_err(|f| {
                    Failure::new(
                        FailureKind::Unavailable,
                        format!("the owner of {} is gone: {}", handle.name(), f.message),
                    )
                })?;
                link.invoke(
                    Target::Named(handle.name().local_id),
                    args,
                    handles,
                    deadline,
                )
                .await
            }
            Route::Own(_) => Err(Failure::new(FailureKind::Invalid, "an own callable")),
        }
    }

    // ----- state -----------------------------------------------------------

    /// Sends a state frame to worker `to` of this service.
    pub(crate) fn send_state(self: &Arc<Self>, to: WorkerId, frame: StateFrame) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            if let Ok(link) = mesh.member_link(to).await {
                let _ = link.post(&Frame::State(frame));
            }
        });
    }

    /// Sends `frame` to worker `to` of this service, if a link takes it.
    pub(crate) fn send_frame(self: &Arc<Self>, to: WorkerId, frame: Frame) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            if let Ok(link) = mesh.member_link(to).await {
                let _ = link.post(&frame);
            }
        });
    }

    /// Sends a state frame to worker `to`, and calls `failed` when no link
    /// takes it.
    pub(crate) fn send_state_or(
        self: &Arc<Self>,
        to: WorkerId,
        frame: StateFrame,
        failed: Box<dyn FnOnce() + Send>,
    ) {
        let mesh = self.clone();
        self.driver.spawn(async move {
            let posted = match mesh.member_link(to).await {
                Ok(link) => link.post(&Frame::State(frame)).is_ok(),
                Err(_) => false,
            };
            if !posted {
                failed();
            }
        });
    }

    /// Sends a hold frame to worker `to` of this service.
    pub(crate) fn send_hold(self: &Arc<Self>, to: WorkerId, frame: HoldFrame) {
        let pooled = self
            .pool
            .lock()
            .expect("pool lock")
            .get(&to)
            .filter(|l| !l.is_closed())
            .cloned();
        if let Some(link) = pooled {
            let _ = link.post(&Frame::Hold(frame));
            return;
        }
        let mesh = self.clone();
        self.driver.spawn(async move {
            if let Ok(link) = mesh.member_link(to).await {
                let _ = link.post(&Frame::Hold(frame));
            }
        });
    }

    /// Sends a blob frame to worker `to` of this service.
    /// Sends a blob frame to member `to`, opening a link if needed. Calls
    /// `failed`, if given, when no link takes the frame.
    pub(crate) fn send_blob(
        self: &Arc<Self>,
        to: WorkerId,
        frame: BlobFrame,
        failed: Option<Box<dyn FnOnce() + Send>>,
    ) {
        let pooled = self
            .pool
            .lock()
            .expect("pool lock")
            .get(&to)
            .filter(|l| !l.is_closed())
            .cloned();
        if let Some(link) = pooled {
            if link.post(&Frame::Blob(frame)).is_err()
                && let Some(failed) = failed
            {
                failed();
            }
            return;
        }
        let mesh = self.clone();
        self.driver.spawn(async move {
            let posted = match mesh.member_link(to).await {
                Ok(link) => link.post(&Frame::Blob(frame)).is_ok(),
                Err(_) => false,
            };
            if !posted && let Some(failed) = failed {
                failed();
            }
        });
    }

    fn anti_entropy(self: &Arc<Self>) {
        let others: Vec<WorkerId> = self
            .view()
            .members()
            .iter()
            .copied()
            .filter(|&w| w != self.me)
            .collect();
        if others.is_empty() {
            return;
        }
        // A draw of this worker's own anti-entropy rounds, one per round.
        let x = {
            let mut draws = self.entropy.lock().expect("entropy lock");
            let round = draws.round() + 1;
            draws.set_round(round);
            draws.seed(Purpose::AntiEntropy)
        };
        let peer = others[draw::index(x, others.len())];
        for frame in self.state.digests() {
            self.send_state(peer, frame);
        }
    }

    /// Statistics for tests and diagnostics: (links, exports, imports).
    pub fn table_sizes(&self) -> (usize, usize, usize) {
        let links: Vec<_> = self
            .links
            .lock()
            .expect("links lock")
            .values()
            .cloned()
            .collect();
        let exports = links
            .iter()
            .map(|l| l.exports.lock().expect("exports lock").len())
            .sum();
        let imports = links
            .iter()
            .map(|l| l.imports.lock().expect("imports lock").len())
            .sum();
        (links.len(), exports, imports)
    }
}

/// The handles for one attempt of a call: copies when more attempts may
/// follow, the originals for the last one. Callables in the arguments go to
/// the first worker tried; a retry passes copies.
fn take_handles(handles: &mut Option<Vec<Handle>>, more: bool) -> Vec<Handle> {
    if more {
        handles
            .as_ref()
            .map(|h| h.iter().map(Handle::duplicate).collect())
    } else {
        handles.take()
    }
    .unwrap_or_default()
}

/// Where a call that this worker runs came from.
#[derive(Clone, Debug, Default)]
pub(crate) struct Origin {
    /// The client connection whose sessions the call may use and return.
    pub sessions: Option<u64>,
    /// What the kernel says about the client's process, for a client
    /// connected directly over a Unix socket.
    pub local: Option<LocalPeer>,
    /// Who made the call, as its credential says.
    pub caller: Option<Arc<Caller>>,
    /// Its request id, root and mark.
    pub pedigree: Option<Pedigree>,
}

/// The credential a call frame presented, and the caller another worker
/// of the group names for it.
pub(crate) struct CallCredential {
    held: Option<Arc<Held>>,
    caller_peer: Option<PeerId>,
}

async fn wait(
    driver: &Arc<Driver>,
    answer: oneshot::Receiver<Answer>,
    deadline: Deadline,
) -> Answer {
    match driver.within(deadline, answer).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) => Err(Failure::new(FailureKind::Unavailable, "the worker stopped")),
        Err(_) => Err(Failure::new(FailureKind::Timeout, "the deadline passed")),
    }
}

/// One connection, to a worker or a client, with its callable tables.
pub(crate) struct Link {
    /// The driver of the worker the link belongs to: its waits count the
    /// pacer's ticks.
    pub(crate) driver: Arc<Driver>,
    pub(crate) id: u64,
    peer: PeerId,
    pub(crate) worker: WorkerId,
    /// What the kernel says about the process at the other end.
    pub(crate) local: Option<LocalPeer>,
    /// The link runs through relays.
    pub(crate) relayed: bool,
    /// This worker opened the relayed link.
    opened: bool,
    /// The member at the other end of the direct link a relayed link runs
    /// over.
    pub(crate) via: Option<WorkerId>,
    /// Woken when the link closes.
    gone: Notify,
    /// This side's hello named its listen address: it spoke as a worker,
    /// not as a client.
    named: bool,
    hello: OnceLock<Hello>,
    /// `true` once the peer has said hello and is admitted, `false` once it
    /// was refused or the link closed without.
    greeted: tokio::sync::watch::Sender<Option<bool>>,
    dialed: OnceLock<String>,
    admitted: AtomicBool,
    member: AtomicBool,
    out: mpsc::UnboundedSender<Outgoing>,
    /// Large items, sent a frame at a time whenever `out` is empty.
    bulk: mpsc::UnboundedSender<Bulk>,
    queues: Arc<Queues>,
    conn: Arc<dyn Connection>,
    next_request: AtomicU64,
    pending: Mutex<BTreeMap<u64, oneshot::Sender<Answer>>>,
    pub(crate) exports: Mutex<Exports>,
    pub(crate) imports: Mutex<Imports>,
    /// The credentials the peer presented on this link, by number.
    presented: Mutex<credentials::Presented>,
    /// The numbers this side gave the credentials it presented.
    sent: Mutex<Sent>,
    closed: AtomicBool,
    counts: Counts,
    /// The roots of a client's calls that this connection keeps open.
    held: Arc<KeptRoots>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("id", &self.id)
            .field("worker", &self.worker)
            .field("via", &self.via)
            .finish_non_exhaustive()
    }
}

impl Link {
    pub(crate) fn counts(&self) -> &Counts {
        &self.counts
    }

    /// The peer ID the link authenticated.
    pub(crate) fn peer_id(&self) -> PeerId {
        self.peer
    }

    /// Whether the peer is an admitted worker of the same service and
    /// package, and this side spoke as one: then both ends say so, since
    /// each reads the same two hellos. Known once the peer's hello has
    /// come.
    pub(crate) fn is_member(&self) -> bool {
        self.member.load(Ordering::Relaxed) && self.is_admitted()
    }

    /// Whether this side admitted the peer.
    fn is_admitted(&self) -> bool {
        self.admitted.load(Ordering::Relaxed)
    }

    /// The incarnation the peer's hello named: which start of its worker
    /// the link leads to. `None` before the hello, and for a client.
    pub(crate) fn incarnation(&self) -> Option<Incarnation> {
        self.hello.get().and_then(|h| h.incarnation)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Completes once the link has closed.
    pub(crate) async fn gone(&self) {
        loop {
            let woken = self.gone.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.is_closed() {
                return;
            }
            woken.await;
        }
    }

    /// Queues a frame. Fails if it is too large or the link is closed.
    pub(crate) fn post(&self, frame: &Frame) -> Result<(), Failure> {
        self.post_then(frame, None)
    }

    /// Queues a frame, and calls `written` once the connection has taken
    /// it. `written` is dropped, uncalled, if the link closes first.
    pub(crate) fn post_then(&self, frame: &Frame, written: Option<Written>) -> Result<(), Failure> {
        let bytes = wire::encode(frame)?;
        if bytes.len() > MAX_FRAME {
            return Err(Failure::new(
                FailureKind::Failed,
                format!(
                    "the message takes {} bytes; a frame holds {MAX_FRAME}",
                    bytes.len()
                ),
            ));
        }
        let size = bytes.len();
        self.queues.main.fetch_add(size, Ordering::Relaxed);
        self.out.send(Outgoing { bytes, written }).map_err(|_| {
            self.queues.main.fetch_sub(size, Ordering::Relaxed);
            Failure::new(FailureKind::Unavailable, "the link closed")
        })
    }

    /// Queues the frames of one large item on the bulk queue. They go out
    /// in order, one at a time, whenever no other frame waits, so that the
    /// item does not hold up calls on the link. They are dropped, unsent,
    /// if the first cannot go out by `start_by`. Fails if a frame is too
    /// large, the bulk queue is full or the link is closed.
    pub(crate) fn post_bulk(&self, frames: &[Frame], start_by: Deadline) -> Result<(), Failure> {
        let mut pieces = VecDeque::with_capacity(frames.len());
        let mut bytes = 0;
        for frame in frames {
            let encoded = wire::encode(frame)?;
            if encoded.len() > MAX_FRAME {
                return Err(Failure::new(
                    FailureKind::Failed,
                    format!(
                        "a piece takes {} bytes; a frame holds {MAX_FRAME}",
                        encoded.len()
                    ),
                ));
            }
            bytes += encoded.len();
            pieces.push_back(encoded);
        }
        let queued = self.queues.bulk.fetch_add(bytes, Ordering::Relaxed);
        if queued + bytes > MAX_BULK {
            self.queues.bulk.fetch_sub(bytes, Ordering::Relaxed);
            return Err(Failure::new(
                FailureKind::Unavailable,
                "the link's bulk queue is full",
            ));
        }
        self.bulk
            .send(Bulk {
                pieces,
                start_by,
                bytes,
            })
            .map_err(|_| {
                self.queues.bulk.fetch_sub(bytes, Ordering::Relaxed);
                Failure::new(FailureKind::Unavailable, "the link closed")
            })
    }

    fn resolve(self: &Arc<Self>, desc: &Desc) -> Result<Handle, Failure> {
        match *desc {
            Desc::Lent {
                export,
                owner,
                local_id,
            } => {
                let import = self
                    .imports
                    .lock()
                    .expect("imports lock")
                    .receive(self, export);
                Ok(Handle::imported(
                    crate::callables::CallableRef { owner, local_id },
                    import,
                ))
            }
            Desc::Returned { export } => {
                self.exports.lock().expect("exports lock").returned(export)
            }
            Desc::Named { owner, local_id } => Ok(Handle::named(crate::callables::CallableRef {
                owner,
                local_id,
            })),
        }
    }

    fn resolve_all(self: &Arc<Self>, descs: &[Desc]) -> Result<Vec<Handle>, Failure> {
        descs.iter().map(|d| self.resolve(d)).collect()
    }

    fn export_all(self: &Arc<Self>, handles: Vec<Handle>) -> Vec<Desc> {
        let mut exports = self.exports.lock().expect("exports lock");
        handles
            .into_iter()
            .map(|h| exports.export(self, h))
            .collect()
    }

    /// Answers request `id`.
    fn reply(self: &Arc<Self>, id: u64, answer: Answer) {
        let result = answer.map(|(value, handles)| Returned {
            value,
            callables: self.export_all(handles),
        });
        if let Err(f) = self.post(&Frame::Reply(Reply { id, result })) {
            let _ = self.post(&Frame::Reply(Reply { id, result: Err(f) }));
        }
    }

    async fn request(
        &self,
        frame: impl FnOnce(u64) -> Frame,
        presenting: Option<&Presenting>,
        deadline: Deadline,
    ) -> Answer {
        let id = self.next_request.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("pending lock").insert(id, tx);
        if self.is_closed() {
            self.pending.lock().expect("pending lock").remove(&id);
            return Err(Failure::new(FailureKind::Unavailable, "the link closed"));
        }
        if let Err(f) = self.post_presenting(frame(id), presenting) {
            self.pending.lock().expect("pending lock").remove(&id);
            return Err(f);
        }
        let answer = self.driver.within(deadline, rx).await;
        self.pending.lock().expect("pending lock").remove(&id);
        match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(Failure::new(
                FailureKind::Unavailable,
                format!("the link to worker {} closed", self.worker),
            )),
            Err(_) => Err(Failure::new(FailureKind::Timeout, "the deadline passed")),
        }
    }

    /// Queues a request frame. A call that presents a credential names it
    /// by its number on this link, with its bytes the first time; the
    /// number and the frame are settled together, so that the peer reads
    /// the bytes before any call that names the number alone.
    fn post_presenting(
        &self,
        mut frame: Frame,
        presenting: Option<&Presenting>,
    ) -> Result<(), Failure> {
        let (Frame::Call(call), Some(p)) = (&mut frame, presenting) else {
            return self.post(&frame);
        };
        let mut sent = self.sent.lock().expect("sent lock");
        let (number, fresh) = sent.assign(&p.bytes);
        call.credential_ref = Some(number);
        if fresh {
            call.credential = Some(p.bytes.to_vec());
        }
        if self.is_member() {
            call.caller_peer = p.peer.map(|peer| peer.0.to_vec());
        }
        let posted = self.post(&frame);
        if posted.is_err() && fresh {
            sent.forget(number);
        }
        posted
    }

    /// The request id, root and mark fields of a call frame for
    /// `pedigree`: the root and mark only to another member of the group.
    fn pedigree_fields(
        &self,
        pedigree: Option<&Pedigree>,
    ) -> (Option<Vec<u8>>, Option<wire::Root>, Option<u64>) {
        let Some(p) = pedigree else {
            return (None, None, None);
        };
        let member = self.is_member();
        let root = member.then_some(wire::Root {
            worker: p.root.worker,
            incarnation: p.root.incarnation,
            number: p.root.number,
        });
        (Some(p.request.to_vec()), root, member.then_some(p.mark))
    }

    /// Calls `function` on the peer. `idempotent` is only the frame's hint
    /// (protocol section 9.3): the peer decides by the function's law.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn call(
        self: &Arc<Self>,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        key: Option<Vec<u8>>,
        presenting: Option<&Presenting>,
        deadline: Deadline,
        idempotent: bool,
        pedigree: Option<&Pedigree>,
    ) -> Answer {
        let callables = self.export_all(handles);
        let deadline_ms = remaining_ms(&self.driver, deadline);
        let (request, root, mark) = self.pedigree_fields(pedigree);
        self.request(
            |id| {
                Frame::Call(Call {
                    id,
                    function: function.to_string(),
                    args,
                    callables,
                    key,
                    deadline_ms,
                    idempotent,
                    any: false,
                    credential: None,
                    credential_ref: None,
                    caller_peer: None,
                    request,
                    root,
                    mark,
                })
            },
            presenting,
            deadline,
        )
        .await
    }

    /// Calls `function` on a worker of another service, which may run it
    /// on any worker of its group that it chooses by load (the `any` flag,
    /// protocol.md section 9.3), unless the function takes or returns a
    /// session. Retries on the peer's side follow the function's law.
    pub(crate) async fn call_any(
        self: &Arc<Self>,
        function: &str,
        args: Vec<Value>,
        handles: Vec<Handle>,
        presenting: Option<&Presenting>,
        deadline: Deadline,
        pedigree: Option<&Pedigree>,
    ) -> Answer {
        let callables = self.export_all(handles);
        let deadline_ms = remaining_ms(&self.driver, deadline);
        let (request, root, mark) = self.pedigree_fields(pedigree);
        self.request(
            |id| {
                Frame::Call(Call {
                    id,
                    function: function.to_string(),
                    args,
                    callables,
                    key: None,
                    deadline_ms,
                    idempotent: false,
                    any: true,
                    credential: None,
                    credential_ref: None,
                    caller_peer: None,
                    request,
                    root,
                    mark,
                })
            },
            presenting,
            deadline,
        )
        .await
    }

    /// Invokes a callable on the peer.
    pub(crate) async fn invoke(
        self: &Arc<Self>,
        target: Target,
        args: Value,
        handles: Vec<Handle>,
        deadline: Deadline,
    ) -> Answer {
        let callables = self.export_all(handles);
        let deadline_ms = remaining_ms(&self.driver, deadline);
        self.request(
            |id| {
                Frame::Invoke(Invoke {
                    id,
                    target,
                    args,
                    callables,
                    deadline_ms,
                })
            },
            None,
            deadline,
        )
        .await
    }

    /// The last reference to an import went: give it back.
    pub(crate) fn drop_import(&self, export: u64) {
        let count = self
            .imports
            .lock()
            .expect("imports lock")
            .drop_import(export);
        if let Some(count) = count
            && !self.is_closed()
        {
            let _ = self.post(&Frame::Release(Release { export, count }));
        }
    }

    /// The connection is gone: fail what waits, and drop the tables.
    fn shut(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.greeted.send_if_modified(|g| {
            let none = g.is_none();
            g.get_or_insert(false);
            none
        });
        self.gone.notify_waiters();
        self.pending.lock().expect("pending lock").clear();
        let exports = std::mem::take(&mut *self.exports.lock().expect("exports lock"));
        drop(exports);
    }
}

/// What membership metadata says about a worker.
/// The bytes waiting on a link's two queues.
#[derive(Debug, Default)]
pub(crate) struct Queues {
    /// In the main queue.
    pub(crate) main: AtomicUsize,
    /// In the bulk queue.
    pub(crate) bulk: AtomicUsize,
}

/// One large item on a link's bulk queue, as frames.
pub(crate) struct Bulk {
    pieces: VecDeque<Bytes>,
    /// Dropped if its first frame cannot go out by then.
    start_by: Deadline,
    bytes: usize,
}

/// Whether bulk frames should wait: the link they travel over is busy.
type Pressure = Box<dyn Fn() -> bool + Send>;

/// What to do once the connection has taken a frame.
pub(crate) type Written = Box<dyn FnOnce() + Send>;

/// A frame on a link's main queue.
pub(crate) struct Outgoing {
    bytes: Bytes,
    written: Option<Written>,
}

impl From<Bytes> for Outgoing {
    fn from(bytes: Bytes) -> Self {
        Outgoing {
            bytes,
            written: None,
        }
    }
}

/// Sends a link's frames: every frame of the main queue first, in order,
/// and between them the frames of one bulk item after another, one frame
/// at a time. A frame of the main queue waits for at most one bulk frame.
async fn write_loop(
    driver: Arc<Driver>,
    conn: Arc<dyn Connection>,
    mut main: mpsc::UnboundedReceiver<Outgoing>,
    mut bulk: mpsc::UnboundedReceiver<Bulk>,
    queues: Arc<Queues>,
    pressure: Option<Pressure>,
) {
    use tokio::sync::mpsc::error::TryRecvError;
    let mut current: VecDeque<Bytes> = VecDeque::new();
    let take = |frame: Outgoing| {
        queues.main.fetch_sub(frame.bytes.len(), Ordering::Relaxed);
        frame
    };
    loop {
        let frame = match main.try_recv() {
            Ok(frame) => take(frame),
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) if current.is_empty() => {
                tokio::select! {
                    biased;
                    frame = main.recv() => match frame {
                        Some(frame) => take(frame),
                        None => break,
                    },
                    item = bulk.recv() => {
                        let Some(item) = item else { break };
                        if driver.passed(item.start_by) {
                            queues.bulk.fetch_sub(item.bytes, Ordering::Relaxed);
                        } else {
                            current = item.pieces;
                        }
                        continue;
                    }
                }
            }
            Err(TryRecvError::Empty) if pressure.as_ref().is_some_and(|busy| busy()) => {
                tokio::select! {
                    biased;
                    frame = main.recv() => match frame {
                        Some(frame) => take(frame),
                        None => break,
                    },
                    () = driver.platform().sleep(Duration::from_millis(2)) => continue,
                }
            }
            Err(TryRecvError::Empty) => {
                let piece = current.pop_front().expect("a bulk item in progress");
                queues.bulk.fetch_sub(piece.len(), Ordering::Relaxed);
                piece.into()
            }
        };
        if conn.send(frame.bytes).await.is_err() {
            break;
        }
        if let Some(written) = frame.written {
            written();
        }
    }
}

fn remaining_ms(driver: &Driver, deadline: Deadline) -> u64 {
    driver
        .left(deadline)
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
// The tests act as programs do: they start tasks and wait on the clock.
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::client::{Client, Options};
    use crate::host::Host;
    use crate::{Wasm, Worker};
    use noxerve_pkg::Manifest;

    /// A connection that takes a millisecond per frame and records them.
    struct Slow {
        peer: PeerId,
        sent: Mutex<Vec<Bytes>>,
    }

    #[async_trait::async_trait]
    impl Connection for Slow {
        fn peer_id(&self) -> PeerId {
            self.peer
        }
        async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
            tokio::time::sleep(Duration::from_millis(1)).await;
            self.sent.lock().unwrap().push(frame);
            Ok(())
        }
        async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
            std::future::pending().await
        }
        async fn close(&self) {}
    }

    #[tokio::test]
    async fn bulk_frames_give_way_to_other_frames() {
        let conn = Arc::new(Slow {
            peer: PeerKey::generate().unwrap().peer_id(),
            sent: Mutex::new(Vec::new()),
        });
        let (out, main) = mpsc::unbounded_channel();
        let (bulk, bulk_box) = mpsc::unbounded_channel();
        let queues = Arc::new(Queues::default());
        let piece = Bytes::from_static(b"piece");
        let driver = Driver::os(Arc::new(PeerKey::generate().unwrap()));
        let item = |n: usize, start_by: Deadline| Bulk {
            pieces: std::iter::repeat_n(piece.clone(), n).collect(),
            start_by,
            bytes: n * piece.len(),
        };
        let soon = driver.deadline(Duration::from_secs(5));
        // One item that is too late to start, then one of 40 pieces.
        bulk.send(item(10, driver.deadline(Duration::ZERO)))
            .unwrap();
        bulk.send(item(40, soon)).unwrap();
        queues.bulk.store(50 * piece.len(), Ordering::Relaxed);
        let writer = tokio::spawn(write_loop(
            driver.clone(),
            conn.clone(),
            main,
            bulk_box,
            queues.clone(),
            None,
        ));
        tokio::time::sleep(Duration::from_millis(8)).await;
        queues.main.fetch_add(4, Ordering::Relaxed);
        out.send(Bytes::from_static(b"call").into()).unwrap();
        for _ in 0..500 {
            if conn.sent.lock().unwrap().len() == 41 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let sent = conn.sent.lock().unwrap().clone();
        assert_eq!(
            sent.len(),
            41,
            "the late item was sent, or a frame is missing"
        );
        let at = sent.iter().position(|f| f.as_ref() == b"call").unwrap();
        assert!(at < 30, "the call waited behind {at} pieces");
        assert_eq!(queues.main.load(Ordering::Relaxed), 0);
        assert_eq!(queues.bulk.load(Ordering::Relaxed), 0);
        drop((out, bulk));
        writer.await.unwrap();
    }

    const HELLO_WASM: &[u8] = include_bytes!("../testdata/hello.wasm");
    const HELLO_MANIFEST: &str = include_str!("../testdata/hello.toml");

    /// Starts a worker that hosts the hello component on QUIC, joining
    /// through `join`; returns its mesh, the worker and its address.
    async fn worker(
        host: &Arc<Host>,
        root: &std::path::Path,
        join: Option<&str>,
    ) -> (Arc<Mesh>, Worker, String) {
        let manifest = Manifest::parse(HELLO_MANIFEST).unwrap();
        let wasm = Wasm::new(host.clone(), HELLO_WASM, manifest, "test", root).unwrap();
        let mut builder = Worker::builder("").admit_any().wasm(wasm);
        if let Some(addr) = join {
            builder = builder.join(addr);
        }
        let worker = builder.start().await.unwrap();
        let at = worker.addrs()[0].clone();
        (worker.mesh().clone(), worker, at)
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..200 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting until {what}");
    }

    async fn client(addr: &str) -> Client {
        let key = Arc::new(PeerKey::generate().unwrap());
        let conn = crate::serve::connect(key, &addr.parse().unwrap(), None)
            .await
            .unwrap();
        Client::new(conn).await.unwrap()
    }

    /// A connection fed by the test, which records what the mesh sends
    /// and whether it closed.
    struct Fed {
        peer: PeerId,
        incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Bytes>>,
        sent: Mutex<Vec<Frame>>,
        closed: AtomicBool,
        closing: Notify,
    }

    #[async_trait::async_trait]
    impl Connection for Fed {
        fn peer_id(&self) -> PeerId {
            self.peer
        }
        async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
            self.sent
                .lock()
                .unwrap()
                .push(wire::decode(&frame).unwrap());
            Ok(())
        }
        async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
            let mut incoming = self.incoming.lock().await;
            tokio::select! {
                frame = incoming.recv() => Ok(frame),
                () = self.closing.notified() => Ok(None),
            }
        }
        async fn close(&self) {
            self.closed.store(true, Ordering::Relaxed);
            self.closing.notify_one();
        }
    }

    /// A mesh of the service `org.example.starts` that runs alone.
    /// A program may dial from its start, before the worker starts: the
    /// driver bounds the dial by its ticks, which count from the first
    /// wait, so an address that never answers fails in time.
    #[tokio::test]
    async fn a_dial_before_the_start_fails_in_time() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        // A documentation address (RFC 5737): nothing answers there.
        let dialed = mesh.dial("quic://192.0.2.1:9").await;
        let failure = dialed.expect_err("nothing answers there");
        assert!(
            matches!(
                failure.kind,
                FailureKind::Timeout | FailureKind::Unavailable
            ),
            "{failure:?}"
        );
        assert!(mesh.driver.now() <= crate::driver::DIAL_TICKS + crate::machines::pacer::CATCH_UP);
    }

    fn alone(key: Arc<PeerKey>) -> (Arc<Mesh>, mpsc::UnboundedReceiver<Job>) {
        Mesh::new(MeshConfig {
            key: key.clone(),
            service: "org.example.starts".into(),
            digest: String::new(),
            seed: b"test".to_vec(),
            replicas: 1,
            loads: Default::default(),
            state: Default::default(),
            holds: Default::default(),
            blobs: Default::default(),
            lending: Default::default(),
            credential: Vec::new(),
            detail: Default::default(),
            announced: Default::default(),
            admit: Arc::new(|_| crate::Decision::Allow),
            credentials: None,
            relay_limits: Default::default(),
            events: Events {
                channel: tokio::sync::broadcast::channel(16).0,
                callback: None,
            },
            incarnation: 1,
            starts: Arc::default(),
            driver: crate::driver::Driver::os(key.clone()),
        })
    }

    /// Opens a link to `mesh` from the worker with peer ID `peer`, at
    /// `incarnation`, and sends its hello.
    fn link_from(
        mesh: &Arc<Mesh>,
        peer: PeerId,
        incarnation: u64,
    ) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
        link_of_version(mesh, peer, incarnation, wire::VERSION)
    }

    /// Opens a link to `mesh` from a client, and sends its hello.
    fn link_of_client(mesh: &Arc<Mesh>) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
        let peer = PeerKey::generate().unwrap().peer_id();
        link_with(
            mesh,
            peer,
            Hello {
                version: wire::VERSION,
                service: None,
                digest: None,
                listen: None,
                incarnation: None,
                credential: vec![],
                detail: Detail::default(),
            },
        )
    }

    /// The same, with a hello of envelope version `version`.
    fn link_of_version(
        mesh: &Arc<Mesh>,
        peer: PeerId,
        incarnation: u64,
        version: u32,
    ) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
        let mut hello = Mesh::hello_from(
            "org.example.starts",
            "",
            "quic://127.0.0.1:9",
            incarnation,
            &[],
            &Detail::default(),
        );
        hello.version = version;
        link_with(mesh, peer, hello)
    }

    fn link_with(
        mesh: &Arc<Mesh>,
        peer: PeerId,
        hello: Hello,
    ) -> (Arc<Fed>, mpsc::UnboundedSender<Bytes>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let fed = Arc::new(Fed {
            peer,
            incoming: tokio::sync::Mutex::new(rx),
            sent: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            closing: Notify::new(),
        });
        struct Shared(Arc<Fed>);
        #[async_trait::async_trait]
        impl Connection for Shared {
            fn peer_id(&self) -> PeerId {
                self.0.peer
            }
            async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
                self.0.send(frame).await
            }
            async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
                self.0.recv().await
            }
            async fn close(&self) {
                self.0.close().await
            }
        }
        mesh.adopt(Box::new(Shared(fed.clone())));
        tx.send(wire::encode(&Frame::Hello(hello)).unwrap())
            .unwrap();
        (fed, tx)
    }

    /// A worker that restarts under its key is admitted at once, and the
    /// links of its earlier start close, whether or not they still seem to
    /// answer: a start joins once, when it starts.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_start_of_a_worker_replaces_the_earlier_one_at_once() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        let listener = crate::serve::listen(
            Arc::new(PeerKey::generate().unwrap()),
            &"quic://127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        let at = listener.local_addr().to_string();
        mesh.start(vec![listener], at, vec![], None, Default::default());
        let peer = PeerKey::generate().unwrap().peer_id();
        let (first, _a) = link_from(&mesh, peer, 7);
        // A second link of the same start does not replace the first.
        let (second, _b) = link_from(&mesh, peer, 7);
        until("both links are pooled in turn", || {
            mesh.pool
                .lock()
                .unwrap()
                .get(&worker_id(&peer))
                .is_some_and(|l| l.incarnation() == Some(7))
                && mesh.links.lock().unwrap().len() == 2
        })
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!first.closed.load(Ordering::Relaxed));
        assert!(!second.closed.load(Ordering::Relaxed));
        // A new start joins: admitted, and both links of the old one close.
        let (third, c) = link_from(&mesh, peer, 8);
        c.send(wire::encode(&Frame::Join(wire::Join { id: 5 })).unwrap())
            .unwrap();
        until("the join is answered", || {
            third
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|f| matches!(f, Frame::Admitted(a) if a.id == 5))
        })
        .await;
        until("the earlier start's links close", || {
            first.closed.load(Ordering::Relaxed) && second.closed.load(Ordering::Relaxed)
        })
        .await;
        assert!(!third.closed.load(Ordering::Relaxed));
        mesh.leave().await;
    }

    /// A start older than one this worker knows is refused at its hello,
    /// and told which one is known. One as new as that is a member.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_older_start_of_a_worker_is_refused() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
        let peer = PeerKey::generate().unwrap().peer_id();
        assert_eq!(mesh.hear(worker_id(&peer), 9), Ok(()));
        let (older, _tx) = link_from(&mesh, peer, 8);
        until("the link closes", || older.closed.load(Ordering::Relaxed)).await;
        assert!(older.sent.lock().unwrap().iter().any(|f| matches!(
            f,
            Frame::Refused(r) if r.reason == RefusedReason::Superseded && r.incarnation == Some(9)
        )));
        assert!(!mesh.pool.lock().unwrap().contains_key(&worker_id(&peer)));
        let (_newest, _tx) = link_from(&mesh, peer, 9);
        until("the newest start is a member", || {
            mesh.pool.lock().unwrap().contains_key(&worker_id(&peer))
        })
        .await;
        mesh.leave().await;
    }

    /// A worker of the group that knows a later start of this worker ends
    /// this one. Nobody else does, and no earlier start.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_ends_once_a_member_knows_a_later_one() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        mesh.listen.set("quic://127.0.0.1:1".into()).unwrap();
        let refusal = |incarnation| {
            let refused = Refused {
                id: 0,
                reason: RefusedReason::Superseded,
                message: String::new(),
                incarnation: Some(incarnation),
            };
            wire::encode(&Frame::Refused(refused)).unwrap()
        };
        let peer = || PeerKey::generate().unwrap().peer_id();
        // A client is not of the group.
        let (stranger, tx) = link_of_client(&mesh);
        tx.send(refusal(5)).unwrap();
        until("the link closes", || {
            stranger.closed.load(Ordering::Relaxed)
        })
        .await;
        let (early, tx) = link_from(&mesh, peer(), 3);
        tx.send(refusal(1)).unwrap();
        until("the link closes", || early.closed.load(Ordering::Relaxed)).await;
        assert!(!mesh.driver.stopped());

        let mut events = mesh.events.channel.subscribe();
        let (_member, tx) = link_from(&mesh, peer(), 3);
        tx.send(refusal(5)).unwrap();
        let ended = async {
            loop {
                if let Event::Superseded { incarnation } = events.recv().await.unwrap() {
                    break incarnation;
                }
            }
        };
        let ended = tokio::time::timeout(Duration::from_secs(60), ended).await;
        assert_eq!(ended.unwrap(), 5);
        assert!(mesh.driver.stopped());
    }

    /// A worker of another envelope version, older or newer, is refused at
    /// its hello: its join is not answered, and it never becomes a member,
    /// so no answer of its replicas is ever read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_of_another_version_is_refused() {
        let (mesh, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        let listener = crate::serve::listen(
            Arc::new(PeerKey::generate().unwrap()),
            &"quic://127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        let at = listener.local_addr().to_string();
        mesh.start(vec![listener], at, vec![], None, Default::default());
        for version in [wire::VERSION - 1, wire::VERSION + 1] {
            let peer = PeerKey::generate().unwrap().peer_id();
            let (link, tx) = link_of_version(&mesh, peer, 7, version);
            tx.send(wire::encode(&Frame::Join(wire::Join { id: 5 })).unwrap())
                .unwrap();
            until("the link closes", || link.closed.load(Ordering::Relaxed)).await;
            let sent = link.sent.lock().unwrap();
            assert!(
                sent.iter()
                    .any(|f| matches!(f, Frame::Refused(r) if r.reason == RefusedReason::Unknown)),
                "{sent:?}"
            );
            assert!(
                !sent.iter().any(|f| matches!(f, Frame::Admitted(_))),
                "{sent:?}"
            );
            assert!(!mesh.pool.lock().unwrap().contains_key(&worker_id(&peer)));
        }
        mesh.leave().await;
    }

    /// Whether a peer is a worker of the group is the same at both ends, so
    /// a call says it once: a worker's call without its root, and a
    /// client's with one, is refused before it runs, and opens no root of
    /// this worker. The one that says all goes on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_whose_root_does_not_fit_its_sender_is_refused() {
        let (mesh, mut jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        mesh.set_functions(vec!["n.f".into()], vec![], vec![]);
        mesh.set_access(Access::new([], vec![noxerve_pkg::Who::Anyone]));
        let listener = crate::serve::listen(
            Arc::new(PeerKey::generate().unwrap()),
            &"quic://127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        let at = listener.local_addr().to_string();
        mesh.start(vec![listener], at, vec![], None, Default::default());
        let peer = PeerKey::generate().unwrap().peer_id();
        let root = wire::Root {
            worker: worker_id(&peer),
            incarnation: 7,
            number: 0,
        };
        let call = |id, request: bool, root: Option<wire::Root>, mark| {
            Frame::Call(Call {
                id,
                function: "n.f".into(),
                args: vec![],
                callables: vec![],
                key: None,
                deadline_ms: 10_000,
                idempotent: false,
                any: false,
                credential: None,
                credential_ref: None,
                caller_peer: None,
                request: request.then(|| vec![1; 16]),
                root,
                mark,
            })
        };
        let refused = |fed: &Arc<Fed>, id| {
            let sent = fed.sent.lock().unwrap();
            sent.iter().any(|f| {
                matches!(f, Frame::Reply(r) if r.id == id
                    && matches!(&r.result, Err(f) if f.kind == FailureKind::Unavailable
                        && f.message.starts_with("not run")))
            })
        };
        let (member, tx) = link_from(&mesh, peer, 7);
        let lacking = [
            call(1, true, None, None),
            call(2, true, Some(root), None),
            call(3, true, None, Some(0)),
            call(4, false, Some(root), Some(0)),
        ];
        for frame in &lacking {
            tx.send(wire::encode(frame).unwrap()).unwrap();
        }
        until("each is refused", || (1..=4).all(|id| refused(&member, id))).await;

        let (client, tx) = link_of_client(&mesh);
        tx.send(wire::encode(&call(5, true, Some(root), Some(0))).unwrap())
            .unwrap();
        until("the client's is refused", || refused(&client, 5)).await;
        assert_eq!(mesh.roots.mark(), 0, "a root of this worker was opened");
        while let Ok(job) = jobs.try_recv() {
            assert!(!matches!(job, Job::Call { .. }), "a refused call ran");
        }

        let (_member, tx) = link_from(&mesh, peer, 7);
        tx.send(wire::encode(&call(6, true, Some(root), Some(0))).unwrap())
            .unwrap();
        let ran = async {
            loop {
                if let Some(Job::Call { pedigree, .. }) = jobs.recv().await {
                    return pedigree.unwrap().root.worker;
                }
            }
        };
        let ran = tokio::time::timeout(Duration::from_secs(10), ran).await;
        assert_eq!(ran.unwrap(), worker_id(&peer));
        mesh.leave().await;
    }

    /// A link opened before the worker listens said hello as a client's:
    /// neither end takes it for one between members, and no call to a
    /// member goes over it once the worker listens.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_opened_before_the_worker_listens_is_a_clients() {
        let start = async |mesh: &Arc<Mesh>| {
            let any = "quic://127.0.0.1:0".parse().unwrap();
            let listener = crate::serve::listen(mesh.key.clone(), &any).await.unwrap();
            let at = listener.local_addr().to_string();
            mesh.start(vec![listener], at.clone(), vec![], None, Default::default());
            at
        };
        let (a, _jobs) = alone(Arc::new(PeerKey::generate().unwrap()));
        let (b, _other) = alone(Arc::new(PeerKey::generate().unwrap()));
        let at = start(&b).await;
        let early = a.dial(&at).await.unwrap();
        assert!(!early.is_member());
        let there = || {
            let links = b.links.lock().unwrap();
            let l = links
                .values()
                .find(|l| l.worker == a.me && l.hello.get().is_some());
            l.map(|l| l.is_member())
        };
        until("the other end has the hello", || there().is_some()).await;
        assert_eq!(there(), Some(false));
        start(&a).await;
        let late = a.dial(&at).await.unwrap();
        assert!(!Arc::ptr_eq(&early, &late));
        assert!(late.is_member());
        until("the other end pools it", || {
            let pool = b.pool.lock().unwrap();
            pool.get(&a.me).is_some_and(|l| l.is_member())
        })
        .await;
        a.leave().await;
        b.leave().await;
    }

    /// A mesh that runs, but was never told who may call its functions,
    /// takes no call from outside its group: access fails closed.
    #[tokio::test(flavor = "multi_thread")]
    async fn calls_are_refused_until_access_is_set() {
        let key = Arc::new(PeerKey::generate().unwrap());
        let (mesh, mut jobs) = Mesh::new(MeshConfig {
            key: key.clone(),
            service: "org.example.closed".into(),
            digest: String::new(),
            seed: b"test".to_vec(),
            replicas: 1,
            loads: Default::default(),
            state: Default::default(),
            holds: Default::default(),
            blobs: Default::default(),
            lending: Default::default(),
            credential: Vec::new(),
            detail: Default::default(),
            announced: Default::default(),
            admit: Arc::new(|_| crate::Decision::Allow),
            credentials: None,
            relay_limits: Default::default(),
            events: Events {
                channel: tokio::sync::broadcast::channel(16).0,
                callback: None,
            },
            incarnation: 1,
            starts: Arc::default(),
            driver: crate::driver::Driver::os(key.clone()),
        });
        mesh.set_functions(vec!["notes.get".into()], vec![], vec![]);
        let listener = crate::serve::listen(key, &"quic://127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let at = listener.local_addr().to_string();
        mesh.start(vec![listener], at.clone(), vec![], None, Default::default());
        let mut c = client(&at).await;
        let refused = c.call("notes.get", vec![]).await.unwrap_err();
        assert!(
            matches!(&refused, crate::client::ClientError::Failed(f) if f.kind == FailureKind::Unavailable),
            "{refused}"
        );
        assert!(jobs.try_recv().is_err(), "the function ran");
        // Once set, the access lists decide.
        mesh.set_access(Access::new([], vec![noxerve_pkg::Who::Authenticated]));
        let denied = c.call("notes.get", vec![]).await.unwrap_err();
        assert!(
            matches!(&denied, crate::client::ClientError::Failed(f) if f.kind == FailureKind::Denied),
            "{denied}"
        );
        assert!(jobs.try_recv().is_err(), "the function ran");
        mesh.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_workers_route_calls_lend_callables_and_replicate_state() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::new(None).unwrap());
        let (a, worker_a, at_a) = worker(&host, &dir.path().join("a"), None).await;
        let (b, worker_b, at_b) = worker(&host, &dir.path().join("b"), Some(&at_a)).await;
        until("both see both", || {
            a.view().members().len() == 2 && b.view().members().len() == 2
        })
        .await;

        // A key that placement gives to A, called through B.
        let key = (0..)
            .map(|i| format!("k{i}").into_bytes())
            .find(|k| b.place(k, 1) == [a.me()])
            .unwrap();
        let mut c = client(&at_b).await;
        let options = Options {
            key: Some(key),
            ..Options::default()
        };
        let whoami = c
            .call_with("greet.whoami", vec![], &[], &options)
            .await
            .unwrap();
        let Value::Map(info) = whoami.value else {
            panic!("{whoami:?}")
        };
        assert_eq!(info["worker"], Value::Int(a.me() as i64));

        // A's greeter, lent to the client through B, invoked through B.
        let greeter = c
            .call_with("greet.greeter", vec![], &[], &options)
            .await
            .unwrap();
        let [lent] = greeter.callables[..] else {
            panic!("{greeter:?}")
        };
        assert_eq!(lent.name.owner, a.me());
        let greeting = c
            .invoke(&lent, Value::Null, &[], CALL_DEADLINE)
            .await
            .unwrap();
        assert_eq!(
            greeting.value,
            Value::Text(format!("hello from worker {}", a.me()))
        );
        let (_, b_exports, b_imports) = b.table_sizes();
        let (_, a_exports, _) = a.table_sizes();
        assert_eq!((b_exports, b_imports, a_exports), (1, 1, 1));

        // B's worker gets A's greeter with a peer call and invokes it.
        let relayed = c
            .call("greet.relay", vec![Value::Int(a.me() as i64)])
            .await
            .unwrap();
        assert_eq!(
            relayed.value,
            Value::Map([("ok".to_string(), greeting.value.clone())].into())
        );

        // Closing the client gives everything back, down to the owner,
        // whose worker frees the callables.
        c.close().await;
        until("the tables are empty", || {
            a.table_sizes().1 == 0 && b.table_sizes().1 == 0 && b.table_sizes().2 == 0
        })
        .await;
        let deadline = a.driver.deadline(CALL_DEADLINE);
        let freed = a
            .invoke_local(lent.name.local_id, Value::Null, vec![], deadline)
            .await;
        assert!(
            matches!(&freed, Err(f) if f.kind == FailureKind::NotFound),
            "{freed:?}"
        );

        // A session on A records a visitor, which B reads.
        let mut c = client(&at_a).await;
        let session = c
            .call(
                "greet.[constructor]session",
                vec![Value::Text("ada".into())],
            )
            .await
            .unwrap();
        assert_eq!(
            session.value,
            Value::Map([("ok".to_string(), Value::Text("session:1".into()))].into())
        );
        let greeted = c
            .call(
                "greet.[method]session.greet",
                vec![Value::Text("session:1".into())],
            )
            .await
            .unwrap();
        assert_eq!(
            greeted.value,
            Value::Text(format!("hello, ada, from worker {}", a.me()))
        );
        // The client closes the session; then it is gone, and closing it
        // again finds nothing.
        c.close_session("session:1").await.unwrap();
        let gone = c
            .call(
                "greet.[method]session.greet",
                vec![Value::Text("session:1".into())],
            )
            .await;
        assert!(gone.is_err(), "{gone:?}");
        assert!(c.close_session("session:1").await.is_err());
        // The worker describes its service.
        let described = c.describe().await.unwrap();
        assert_eq!(described.service, "org.noxerve.example.hello");
        assert_eq!(
            described.function("greet.echo").unwrap().1.law,
            Some(Law::ReadOnly)
        );
        c.close().await;
        // The write reached B with A's delta, or reaches it by
        // anti-entropy.
        let mut c = client(&at_b).await;
        let mut seen = Value::Null;
        for _ in 0..50 {
            seen = c
                .call("greet.seen", vec![Value::Text("ada".into())])
                .await
                .unwrap()
                .value;
            if seen != Value::Null {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(seen, Value::Int(a.me() as i64));

        c.close().await;
        worker_b.shutdown().await;
        worker_a.shutdown().await;
    }
}
