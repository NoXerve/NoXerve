//! A worker of the bus: its core, and what its driver keeps of it.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_machine::Recorded;
use noxerve_membership::{Config, Membership, Meta};
use noxerve_placement::WorkerId;
use noxerve_placement::draw::{DrawKey, NodeDraws};

use super::super::Core;
use super::super::blobs::Blobs;
use super::super::pins::{Pins, Place};
use super::super::view::ViewMachine;
use super::{Calling, Event, Running, addr, blobs, growth};

pub(super) struct Worker {
    pub(super) core: Recorded<Core>,
    pub(super) incarnation: u64,
    /// The ticks between two of its pacer's ticks, in bus time.
    pub(super) pace: u64,
    pub(super) up: bool,
    /// Its pacer's ticks in this start.
    pub(super) ticks: u64,
    /// Its runs begun in this start, and those still running.
    pub(super) runs: u64,
    pub(super) running: BTreeSet<u64>,
    /// Its effect attempts, by the number its core gave them.
    pub(super) attempts: BTreeMap<u64, Running>,
    /// Its calls, by the number its core gave them.
    pub(super) calls: BTreeMap<u64, Calling>,
    /// The one object whose set the bus pins, as a hold's voters: the set
    /// this worker uses, kept across restarts as a voter's pin is.
    pub(super) chosen: Option<Vec<WorkerId>>,
    /// The universe it stored, and whether it still catches up, kept
    /// across restarts as the data directory keeps them.
    pub(super) stored: Vec<WorkerId>,
    /// Stored while it has not caught up: the workers its admissions listed
    /// and those it asked, which a later start asks and waits for too.
    pub(super) catch_up_list: BTreeSet<WorkerId>,
    pub(super) catching_up: bool,
    /// The worker that admitted it: a link to it is open from then on.
    pub(super) by: Option<WorkerId>,
    /// The worker whose start admitted this start, once one did.
    pub(super) admitted_by: Option<WorkerId>,
    /// Whether this start joins again, as it learned in limbo that the
    /// start that admitted it is gone.
    pub(super) rejoins: bool,
    /// The set a member named when this worker asked it to grant another.
    pub(super) named: Option<Vec<WorkerId>>,
    /// The set this worker asks for, and the members that granted it.
    pub(super) asking: (Vec<WorkerId>, BTreeSet<WorkerId>),
    /// The set it used the object on, once a majority granted it.
    pub(super) used: Option<Vec<WorkerId>>,
    /// Its voter's state beside the pin, kept across restarts, and its
    /// candidate's.
    pub(super) vote: growth::Vote,
    /// Per asker and life of the link its question came by, its question
    /// whose answer was not complete: listing, the place after what the
    /// answer named, and whether it asked for all.
    pub(super) kept: BTreeMap<(WorkerId, u64), (u64, Option<Place>, bool)>,
    /// Whether its door let this start in, as it was admitted or founded.
    pub(super) let_in: bool,
    /// The frames that wait at its door until then.
    pub(super) held: Vec<Event>,
    /// How it joins, as its operator set it up, kept across restarts.
    pub(super) join: growth::Joining,
}

impl Worker {
    pub(super) fn new(id: WorkerId, incarnation: u64, pace: u64, files: Blobs) -> Self {
        Worker {
            core: Recorded::new(core(id, incarnation, files)),
            incarnation,
            pace,
            up: true,
            ticks: 0,
            runs: 0,
            running: BTreeSet::new(),
            attempts: BTreeMap::new(),
            calls: BTreeMap::new(),
            chosen: None,
            stored: Vec::new(),
            catch_up_list: BTreeSet::new(),
            catching_up: false,
            by: None,
            admitted_by: None,
            rejoins: false,
            named: None,
            asking: Default::default(),
            used: None,
            vote: growth::Vote::default(),
            kept: BTreeMap::new(),
            let_in: true,
            held: Vec::new(),
            join: growth::Joining::default(),
        }
    }
}

impl Worker {
    pub(super) fn pins(&self) -> &Pins {
        self.core.machine.pins.as_ref().expect("the pins machine")
    }
}

/// The `view` machine of a start of worker `id`: `listed` is the list of
/// members that its admission gave, `None` for one that starts a group.
pub(super) fn view_machine(
    id: WorkerId,
    incarnation: u64,
    listed: Option<Vec<WorkerId>>,
) -> ViewMachine {
    let membership = Membership::new(
        id,
        addr(id),
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"core bus"), id, incarnation),
    );
    ViewMachine::new(membership, listed)
}

pub(super) fn core(id: WorkerId, incarnation: u64, files: Blobs) -> Core {
    let mut core = Core::new(
        super::super::calls::Calls::new(DrawKey::derive(b"core bus"), Default::default()),
        BTreeMap::from([(blobs::NAME.to_string(), files)]),
        Some(Pins::new(id, incarnation)),
    );
    core.view = Some(view_machine(id, incarnation, None));
    core
}
