//! The mesh keeps the rules of the links machine
//! (`noxerve_replication::links`), which the simulation bus of
//! `noxerve-check` drives its links with: the same events, run through the
//! mesh of whole workers and through the machine, give the same account of
//! which link carried each hold frame, which links closed, and which
//! frames no way took. The machine is the pure model of the mesh's link
//! lifecycle, which the deterministic core is to take as its own links
//! machine; until then this test holds the two together.
//!
//! The script: two frames from worker 1 to worker 2, which go on one link;
//! worker 2 crashes, and that link closes; a frame that no way takes; worker
//! 2 starts again; two frames on a new link. Outside the account: a link
//! that carried no frame of the script, as the second of two that the
//! workers dialed at once, which the mesh closes; and relays, which the
//! machine does not have (the bus has none). Cuts are left out, as a
//! worker cut off from one other still reaches it through a third.

use std::sync::atomic::{AtomicU64, Ordering};

use noxerve_machine::Machine;
use noxerve_replication::links::{LinkInput, LinkOutput, Links};

use super::*;
use crate::mesh::HoldLinkSeen;
use crate::wire::{Frame, HoldFrame, HoldMessage, HoldRound};

/// What one step of the script showed, of the link between the sender and
/// the receiver: each link by the order it was first seen in, so that the
/// mesh's ids and the machine's compare.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Account {
    /// The links that carried a frame to the receiver.
    carried: Vec<usize>,
    /// The links that closed at the sender.
    closed: Vec<usize>,
    /// Frames that no way took.
    no_way: u64,
}

/// Each id by the order it was first seen in.
#[derive(Default)]
struct Order(Vec<u64>);

impl Order {
    fn of(&mut self, id: u64) -> usize {
        match self.0.iter().position(|&i| i == id) {
            Some(i) => i,
            None => {
                self.0.push(id);
                self.0.len() - 1
            }
        }
    }
}

/// One step of the script.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Machine 1 sends a hold frame to machine 2.
    Send,
    /// Machine 2 crashes.
    Crash,
    /// Machine 2 starts again.
    Start,
}

const SCRIPT: [Step; 7] = [
    Step::Send,
    Step::Send,
    Step::Crash,
    Step::Send,
    Step::Start,
    Step::Send,
    Step::Send,
];

/// The account the machine gives of the script.
fn by_the_machine() -> Vec<Account> {
    let (a, b) = (1, 2);
    let mut links = Links::default();
    let mut order = Order::default();
    let mut up = true;
    let mut accounts = Vec::new();
    for step in SCRIPT {
        let mut account = Account::default();
        let mut out = Vec::new();
        match step {
            Step::Send => {
                let send = LinkInput::Send {
                    from: a,
                    to: b,
                    way: up,
                    request: true,
                };
                links.step(send, &mut out);
                if let [LinkOutput::Carried { id, .. }] = out[..] {
                    links.step(LinkInput::Arrive(id), &mut out);
                }
            }
            Step::Crash => {
                up = false;
                links.step(LinkInput::Down(b), &mut out);
            }
            Step::Start => up = true,
        }
        for o in out {
            match o {
                LinkOutput::Delivered(id) => account.carried.push(order.of(id)),
                LinkOutput::Closed { id, .. } => account.closed.push(order.of(id)),
                LinkOutput::NoWay { .. } => account.no_way += 1,
                _ => {}
            }
        }
        accounts.push(account);
    }
    assert_eq!(links.broken(), None);
    accounts
}

/// A hold frame for no hold of the group: it changes nothing where it
/// comes.
fn frame() -> Frame {
    Frame::Hold(HoldFrame {
        name: "links".into(),
        key: None,
        message: HoldMessage::Withdraw {
            round: HoldRound {
                incarnation: 1,
                seq: 1,
            },
        },
    })
}

#[test]
fn the_mesh_keeps_the_rules_of_the_links_machine() {
    let expected = by_the_machine();
    for seed in seeds().0.take(3) {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        let accounts = world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let one = group.worker(1).unwrap();
            let b = group.worker(2).unwrap().id();
            let no_way = Arc::new(AtomicU64::new(0));
            // The receiver's own ids, and the sender's, apart: each end
            // numbers its links.
            let (mut theirs, mut ours) = (Order::default(), Order::default());
            // What the links did before the script is not its account.
            let mut read_at_two = group
                .worker(2)
                .unwrap()
                .mesh()
                .hold_links
                .lock()
                .unwrap()
                .len();
            let mut read_at_one = one.mesh().hold_links.lock().unwrap().len();
            let mut accounts = Vec::new();
            let mut used = BTreeSet::new();
            for step in SCRIPT {
                let before = no_way.load(Ordering::Relaxed);
                match step {
                    Step::Send => {
                        let counted = no_way.clone();
                        let failed = Box::new(move || {
                            counted.fetch_add(1, Ordering::Relaxed);
                        });
                        let Frame::Hold(f) = frame() else {
                            unreachable!()
                        };
                        one.mesh().send_hold(b, f, Some(failed));
                    }
                    Step::Crash => group.crash(2),
                    Step::Start => {
                        group.start(2).await;
                        group.whole().await;
                        read_at_two = 0;
                        theirs = Order::default();
                    }
                }
                // Long enough for a frame to come, a close to be heard and
                // a dial to fail.
                group.world.sleep(Duration::from_secs(20)).await;
                let mut account = Account {
                    no_way: no_way.load(Ordering::Relaxed) - before,
                    ..Account::default()
                };
                if let Some(two) = group.worker(2) {
                    let seen = two.mesh().hold_links.lock().unwrap().clone();
                    for s in &seen[read_at_two..] {
                        if let HoldLinkSeen::Frame { from, link } = *s
                            && from == one.id()
                        {
                            account.carried.push(theirs.of(link));
                        }
                    }
                    read_at_two = seen.len();
                }
                // A link that carried no frame of the script, as the second
                // of two that the workers dialed at once, is outside the
                // account: the machine has one link between two workers.
                let seen = one.mesh().hold_links.lock().unwrap().clone();
                for s in &seen[read_at_one..] {
                    match *s {
                        HoldLinkSeen::Sent { to, link } if to == b => {
                            used.insert(link);
                        }
                        HoldLinkSeen::Closed { worker, link }
                            if worker == b && used.contains(&link) =>
                        {
                            account.closed.push(ours.of(link));
                        }
                        _ => {}
                    }
                }
                read_at_one = seen.len();
                accounts.push(account);
            }
            accounts
        });
        compare(seed, &expected, &accounts);
    }
}

/// The mesh's account against the machine's. The receiver of a new start
/// numbers its links afresh, and the sender's ids of the links it saw
/// close are its own: the order of the links stands for the ids on each
/// side.
fn compare(seed: u64, expected: &[Account], got: &[Account]) {
    // The two frames sent in each start of the receiver go on one link.
    for pair in [[0, 1], [5, 6]] {
        let [x, y] = pair.map(|i| (&expected[i].carried, &got[i].carried));
        assert_eq!(x.0, y.0, "seed {seed}: the machine puts both on one link");
        assert_eq!(x.1, y.1, "seed {seed}: the mesh puts both on one link");
    }
    for (i, (step, (e, g))) in SCRIPT.iter().zip(expected.iter().zip(got)).enumerate() {
        assert_eq!(
            (e.carried.len(), e.closed.len(), e.no_way),
            (g.carried.len(), g.closed.len(), g.no_way),
            "seed {seed}, step {i} ({step:?}): the machine says {e:?}, the mesh {g:?}"
        );
    }
}
