//! The laws of every state machine (`noxerve-machine`), for membership:
//! the inputs that one member of a small group took in a seeded run, fed
//! again to members built alike, give the same outputs.

use noxerve_machine::{Machine, law};
use noxerve_membership::{Config, Input, Membership, Meta, Output};
use noxerve_placement::WorkerId;
use noxerve_placement::draw::{DrawKey, NodeDraws};

fn addr(id: WorkerId) -> String {
    format!("quic://10.0.0.{id}:43100")
}

fn member(id: WorkerId) -> Membership {
    Membership::new(
        id,
        addr(id),
        Meta::new(),
        Config::default(),
        NodeDraws::new(DrawKey::derive(b"machine laws"), id, 1),
    )
}

/// A seeded run of `n` members, which loses one message in `lose`: the
/// inputs that member 1 took, in order.
fn inputs_of_member_one(seed: u64, n: u64, rounds: usize, lose: u64) -> Vec<Input> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut members: Vec<Membership> = (1..=n).map(member).collect();
    let mut taken = Vec::new();
    let mut queue: Vec<(WorkerId, Input)> = Vec::new();
    for id in 1..=n {
        let seeds = if id == 1 { vec![] } else { vec![addr(1)] };
        queue.push((id, Input::Join(seeds)));
    }
    for _ in 0..rounds {
        for id in 1..=n {
            queue.push((id, Input::Tick));
        }
        while !queue.is_empty() {
            let (to, input) = queue.remove((next() % queue.len() as u64) as usize);
            if to == 1 {
                taken.push(input.clone());
            }
            let mut out: Vec<Output> = Vec::new();
            members[(to - 1) as usize].step(input, &mut out);
            for output in out {
                for message in output.messages {
                    let target = message.to.or_else(|| {
                        let a = message.addr.as_deref()?;
                        (1..=n).find(|&id| addr(id) == a)
                    });
                    if let Some(target) = target
                        && next() % lose != 0
                    {
                        queue.push((
                            target,
                            Input::Receive {
                                from: to,
                                message: message.message,
                            },
                        ));
                    }
                }
            }
        }
    }
    taken
}

#[test]
fn membership_is_deterministic() {
    for seed in 0..16 {
        let inputs = inputs_of_member_one(seed, 4, 30, 7);
        assert!(inputs.len() > 30, "seed {seed}: too few inputs");
        law::determinism(|| member(1), &inputs).unwrap_or_else(|d| panic!("seed {seed}: {d}"));
    }
}

#[test]
fn the_state_of_membership_is_its_whole_state() {
    for seed in 0..4 {
        let inputs = inputs_of_member_one(seed, 3, 8, 5);
        law::whole_state(member(1), &inputs).unwrap_or_else(|d| panic!("seed {seed}: {d}"));
    }
}
