//! Tests of the core's wiring: what one machine learns, as another hears
//! of it.

use std::collections::BTreeMap;

use noxerve_machine::Machine;
use noxerve_membership::{Config, Membership, Message, Meta, Status, Update};
use noxerve_placement::draw::{DrawKey, NodeDraws};
use noxerve_placement::{GroupSalt, WorkerId};
use noxerve_replication::blob::{BlobConfig, BlobMessage, Manifest};

use super::blobs::{self, Blobs, Restored, Settings};
use super::view::{self, ViewMachine};
use super::{Core, Input, Output, calls, pacer};

const NAME: &str = "files";

fn update(id: WorkerId, incarnation: u64, status: Status) -> Update {
    Update {
        id,
        incarnation,
        status,
        addr: format!("test://{id}"),
        meta: Meta::new(),
        accuser: None,
    }
}

/// Member 3 gossips `updates` to worker 1.
fn gossip(core: &mut Core, updates: Vec<Update>) {
    let message = Message::Gossip {
        heartbeat: 0,
        gossip: updates,
    };
    let input = view::Input::Receive {
        from: 3,
        link: 0,
        message,
    };
    core.step(Input::View(input), &mut Vec::new());
}

/// Worker 1 in a group of 1, 2 and 3, reading a blob of which worker 2
/// is the one source: its requests are all out to 2.
fn reading() -> Core {
    let draws = NodeDraws::new(DrawKey::derive(b"core"), 1, 1);
    let membership = Membership::new(1, "test://1", Meta::new(), Config::default(), draws);
    let settings = Settings {
        me: 1,
        incarnation: 1,
        salt: GroupSalt::derive(b"core"),
        domain: b"org.example/state/files".to_vec(),
        replicas: 2,
        config: BlobConfig::default(),
    };
    let files = Blobs::new(settings, Restored::default()).0;
    let calls = calls::Calls::new(DrawKey::derive(b"core"), Default::default());
    let mut core = Core::new(calls, BTreeMap::from([(NAME.to_string(), files)]), None);
    core.view = Some(ViewMachine::new(membership, None));
    core.step(Input::View(view::Input::Join(Vec::new())), &mut Vec::new());
    let members = (2..=3).map(|id| update(id, 0, Status::Alive)).collect();
    gossip(&mut core, members);
    let only_two = blobs::Input::View(vec![1, 2]);
    core.step(Input::Blobs(NAME.into(), only_two), &mut Vec::new());
    let (manifest, _) = Manifest::split(b"one two three", 4).expect("a manifest");
    let read = blobs::Input::Read(manifest.id(), Some(manifest));
    let mut out = Vec::new();
    core.step(Input::Blobs(NAME.into(), read), &mut out);
    assert!(gets(&out) > 0, "the read asks 2: {out:?}");
    core
}

/// The requests for items among `out`, all to worker 2.
fn gets(out: &[Output]) -> usize {
    let asked = out.iter().filter_map(|o| match o {
        Output::Blobs(_, blobs::Output::Send(to, BlobMessage::Get { .. })) => Some(*to),
        _ => None,
    });
    asked.inspect(|&to| assert_eq!(to, 2)).count()
}

/// The requests asked again in one round of the `blobs` machines.
fn round(core: &mut Core) -> usize {
    let mut out = Vec::new();
    for _ in 0..pacer::ticks(blobs::ROUND) {
        core.tick_blobs(&mut out);
    }
    gets(&out)
}

/// The requests asked again at each round of a run: a round with no
/// news, a suspicion of 2 and the three rounds it lasts, its refutation,
/// a new suspicion and the round after it.
fn run(every_round: bool) -> Vec<usize> {
    let mut core = reading();
    core.every_round = every_round;
    let mut asks = vec![round(&mut core)];
    gossip(&mut core, vec![update(2, 0, Status::Suspect)]);
    asks.extend((0..4).map(|_| round(&mut core)));
    gossip(&mut core, vec![update(2, 1, Status::Alive)]);
    asks.push(round(&mut core));
    gossip(&mut core, vec![update(2, 1, Status::Suspect)]);
    asks.extend((0..2).map(|_| round(&mut core)));
    asks
}

/// Whether a run asked again at the round after each new suspicion, and
/// at no other: requests end on answers, a suspicion that lasts is old
/// news, a refutation asks nothing, and a suspicion after it is new.
fn once(asks: &[usize]) -> bool {
    matches!(asks, [0, a, 0, 0, 0, 0, b, 0] if *a > 0 && *b > 0)
}

#[test]
fn a_suspicion_is_reported_once_and_again_after_a_refutation() {
    let asks = run(false);
    assert!(once(&asks), "{asks:?}");
}

#[test]
fn a_core_that_reports_every_suspect_every_round_is_found() {
    let asks = run(true);
    assert!(asks[1..5].iter().all(|&n| n > 0), "{asks:?}");
    assert!(!once(&asks), "{asks:?}");
}
