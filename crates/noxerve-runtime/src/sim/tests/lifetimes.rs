//! Membership's verdicts on one start of a worker, as the hold voters take
//! them: a verdict ends the start its record names, never a later one, and
//! the news of a death ends it however it comes.

use noxerve_membership::{
    Event as MemberEvent, Membership, Message, START_KEY, Status, Update, start_of,
};
use noxerve_replication::hold::{HoldVoter, Holder};

use super::*;
use crate::hold::{HoldRt, Token};
use crate::machines::view;
use crate::sim::meter::Of;

/// The hold `lead` of the worker on machine `machine`, as its voter.
fn voter(group: &Group, machine: u64) -> Arc<HoldRt> {
    group.worker(machine).unwrap().mesh().holds["lead"].clone()
}

/// The lifetime that the worker on machine `machine` runs now.
fn lifetime(group: &Group, machine: u64) -> Holder {
    let w = group.worker(machine).unwrap();
    Holder {
        worker: w.id(),
        incarnation: w.mesh().incarnation,
    }
}

/// Waits until the voters on machines `machines` have granted the hold to
/// `holder`: each decision a voter takes is an event to look again on.
async fn granted(group: &Group, machines: &[u64], holder: Holder) {
    for &m in machines {
        let has = |v: &HoldVoter| v.durable().holder == Some(holder);
        voter(group, m).until_voter(has).await;
    }
}

/// The worker on machine 1 holds, crashes, starts again and holds again,
/// with every voter's grant. Gives its old start and the token it holds
/// under now.
async fn held_by_a_new_start(group: &Group) -> (u64, Token) {
    for machine in 1..=3 {
        group.start(machine).await;
    }
    group.whole().await;
    let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
    let old = lifetime(group, 1);
    lead(1).acquire().await.unwrap();
    group.crash(1);
    group.start(1).await;
    group.whole().await;
    let held = lead(1).acquire().await.unwrap();
    let new = lifetime(group, 1);
    assert!(noxerve_replication::starts_after(
        new.incarnation,
        old.incarnation
    ));
    granted(group, &[2, 3], new).await;
    (old.incarnation, held)
}

/// Membership on machine `machine` hears, by gossip from the one on
/// machine `from`, that start `old` of worker `id` died, at an incarnation
/// above the record it holds of `id`: news of an old start's death that
/// comes late, from a member that held that start at a higher incarnation.
fn hear_a_late_death(group: &Group, machine: u64, from: u64, id: WorkerId, old: u64) {
    let mesh = group.worker(machine).unwrap().mesh().clone();
    let late = mesh
        .with_membership(|m| {
            let r = m.member(id).expect("the worker is known");
            let mut meta = r.meta.clone();
            meta.insert(START_KEY.into(), old.to_string());
            Update {
                id,
                incarnation: r.incarnation + 5,
                status: Status::Dead,
                addr: r.addr.to_string(),
                meta,
                accuser: None,
            }
        })
        .expect("a membership");
    mesh.step_view(view::Input::Receive {
        from: group.worker(from).unwrap().id(),
        link: 0,
        message: Message::Gossip {
            heartbeat: 0,
            gossip: vec![late],
        },
    });
}

/// Membership tells the voters that the old start of a worker died only
/// after the new start's hello and grant reached them, as it may when its
/// record of the worker still named the old start then. The voters take
/// that start alone for dead: the new one keeps its hold.
#[test]
fn a_death_of_an_old_start_told_after_the_new_starts_hello_ends_the_old_one_alone() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let (old, held) = held_by_a_new_start(&group).await;
            let new = lifetime(&group, 1);
            for machine in [2, 3] {
                let mesh = group.worker(machine).unwrap().mesh().clone();
                let voter = voter(&group, machine);
                voter.member_event(&mesh, &MemberEvent::Died(new.worker, Some(old)));
                assert!(voter.takes_for_dead(new.worker, old), "seed {seed}");
                let ended = voter.takes_for_dead(new.worker, new.incarnation);
                assert!(!ended, "seed {seed}: machine {machine}");
            }
            let lead = group.worker(1).unwrap().hold("lead").unwrap();
            assert_eq!(lead.held(), Some(held), "seed {seed}");
        });
    }
}

/// While a worker's new start holds, and the others' records of the worker
/// name it, they hear that its old start died, by gossip at a higher
/// incarnation than they hold of the new start.
/// Membership's record of the new start wins over it: the new start stays
/// in the view and is probed. So when the new start crashes in turn,
/// membership declares it dead, and the hold moves on, long before a record
/// of the worker is forgotten. The bound of 60 seconds is on the world's
/// own clock, which is simulated and the same in every run of a seed: a
/// bound on progress, as the bus's, not a timeout on the machine's time.
#[test]
fn a_late_death_of_an_old_start_leaves_the_next_start_to_die_on_its_own() {
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            let (old, held) = held_by_a_new_start(&group).await;
            let new = lifetime(&group, 1);
            let id = new.worker;
            for machine in [2, 3] {
                let mesh = group.worker(machine).unwrap().mesh().clone();
                let named = move |_: &HoldVoter| {
                    let start = |m: &Membership| start_of(m.member(id)?.meta);
                    mesh.with_membership(start).flatten() == Some(new.incarnation)
                };
                voter(&group, machine).until_voter(named).await;
            }
            hear_a_late_death(&group, 2, 3, id, old);
            hear_a_late_death(&group, 3, 2, id, old);
            for machine in [2, 3] {
                let w = group.worker(machine).unwrap();
                let status = w.mesh().with_membership(|m| m.status(id)).flatten();
                assert_eq!(status, Some(Status::Alive), "seed {seed}");
            }
            group.crash(1);
            let next = group.worker(2).unwrap().hold("lead").unwrap();
            let deadline = group.world.sleep(Duration::from_secs(60));
            tokio::select! {
                got = next.acquire() => {
                    assert!(got.is_ok_and(|t| t > held), "seed {seed}");
                }
                () = deadline => panic!("seed {seed}: the hold stays with a dead start"),
            }
        });
    }
}

/// A worker that holds crashes while another waits for the hold, its
/// pre-vote kept at the voters, and the voters hear of the death first by
/// its tombstone, the record a member list keeps of a dead worker, before
/// their own membership declares it, which then has no death left to
/// declare. The tombstone keeps the start it ends, so the voters take that
/// start for dead on the tombstone alone and answer the pre-vote that
/// waits: the waiting worker gets the hold, and no worker asks again. The
/// bound of 60 seconds is on the world's own clock, which is simulated and
/// the same in every run of a seed: a bound on progress, as the bus's, not
/// a timeout on the machine's time.
#[test]
fn a_death_heard_by_its_tombstone_alone_answers_the_pre_votes_that_wait() {
    use noxerve_membership::list::Entry;
    for seed in seeds().0 {
        let world = World::new(seed);
        let group = Group::new(seed, &world);
        world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let lead = |machine| group.worker(machine).unwrap().hold("lead").unwrap();
            let before = lead(1).acquire().await.unwrap();
            let (holder, next) = (lifetime(&group, 1), lifetime(&group, 2).worker);
            granted(&group, &[2, 3], holder).await;
            let (got, mut news) = tokio::sync::oneshot::channel();
            let hold = lead(2);
            group.world.spawn(async move {
                let _ = got.send(hold.acquire().await);
            });
            for machine in [2, 3] {
                let waits = |v: &HoldVoter| v.waiting().any(|w| w == next);
                voter(&group, machine).until_voter(waits).await;
            }
            group.world.count(Of {
                kinds: &["hold.ask"],
                files: &[],
            });
            group.crash(1);
            let others = [group.worker(2).unwrap(), group.worker(3).unwrap()];
            for (i, w) in others.iter().enumerate() {
                let mesh = w.mesh().clone();
                let tombstone = mesh
                    .with_membership(|m| {
                        let r = m.member(holder.worker).expect("worker 1 is known");
                        let dead = Update {
                            id: holder.worker,
                            incarnation: r.incarnation,
                            status: Status::Dead,
                            addr: r.addr.to_string(),
                            meta: r.meta.clone(),
                            accuser: None,
                        };
                        let entry = Entry::new(&dead).forgotten().expect("a tombstone");
                        entry.update(holder.worker)
                    })
                    .expect("a membership");
                assert!(tombstone.addr.is_empty(), "seed {seed}");
                mesh.step_view(view::Input::Receive {
                    from: others[1 - i].id(),
                    link: 0,
                    message: Message::Gossip {
                        heartbeat: 0,
                        gossip: vec![tombstone],
                    },
                });
            }
            let deadline = group.world.sleep(Duration::from_secs(60));
            tokio::select! {
                got = &mut news => {
                    let got = got.expect("the attempt ends");
                    assert!(got.is_ok_and(|t| t > before), "seed {seed}");
                }
                () = deadline => panic!("seed {seed}: the waiting pre-votes are not answered"),
            }
            let asked = group.world.counted().kinds();
            assert_eq!(asked.get("hold.ask"), None, "seed {seed}");
        });
    }
}
