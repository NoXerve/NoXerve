//! Membership messages (protocol section 9.2), between three members run
//! in memory. The input is a script: run rounds, deliver, drop or change a
//! message in flight, or hand a member bytes of its own. No message may
//! make a member panic; each member's view keeps it until it leaves, and
//! its epoch never goes back.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_membership::{Config, Membership, Meta, Outgoing, decode, encode};
use noxerve_placement::draw::{DrawKey, NodeDraws};

const IDS: [u64; 3] = [11, 22, 33];
const STEPS: usize = 2_000;
const QUEUE: usize = 512;

fn addr(id: u64) -> String {
    format!("w{id}")
}

struct Net {
    members: Vec<Membership>,
    left: [bool; 3],
    epochs: [u64; 3],
    queue: Vec<(u64, Outgoing)>,
}

impl Net {
    fn send(&mut self, from: u64, messages: Vec<Outgoing>) {
        for m in messages {
            if self.queue.len() >= QUEUE {
                self.queue.remove(0);
            }
            self.queue.push((from, m));
        }
    }

    fn target(&self, out: &Outgoing) -> Option<usize> {
        match (out.to, &out.addr) {
            (Some(id), _) => IDS.iter().position(|&i| i == id),
            (None, Some(a)) => IDS.iter().position(|&i| addr(i) == *a),
            (None, None) => None,
        }
    }

    fn check(&mut self) {
        for (i, m) in self.members.iter().enumerate() {
            if !self.left[i] {
                assert!(
                    m.view().contains(IDS[i]),
                    "member {} left its own view",
                    IDS[i]
                );
            }
            assert!(
                m.epoch() >= self.epochs[i],
                "member {}'s epoch went back",
                IDS[i]
            );
            self.epochs[i] = m.epoch();
        }
    }
}

struct Script<'a>(&'a [u8]);

impl Script<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(b)
    }

    fn bytes(&mut self, n: usize) -> &[u8] {
        let n = n.min(self.0.len());
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head
    }
}

fuzz_target!(|data: &[u8]| {
    let mut script = Script(data);
    let mut net = Net {
        members: IDS
            .iter()
            .map(|&id| {
                let draws = NodeDraws::new(DrawKey::derive(b"fuzz"), id, 1);
                Membership::new(id, addr(id), Meta::new(), Config::default(), draws)
            })
            .collect(),
        left: [false; 3],
        epochs: [0; 3],
        queue: Vec::new(),
    };
    for i in 0..IDS.len() {
        let seeds: Vec<String> = if i == 0 { vec![] } else { vec![addr(IDS[0])] };
        let out = net.members[i].join(seeds);
        net.send(IDS[i], out.messages);
    }
    for _ in 0..STEPS {
        let Some(op) = script.byte() else { break };
        let arg = script.byte().unwrap_or(0);
        match op % 6 {
            0 => {
                // One round of the members in `arg`'s low bits: members run
                // at different paces.
                for i in 0..IDS.len() {
                    if arg & (1 << i) != 0 || arg == 0 {
                        let out = net.members[i].tick();
                        net.send(IDS[i], out.messages);
                    }
                }
            }
            1 | 2 if !net.queue.is_empty() => {
                let (from, out) = net.queue.remove(usize::from(arg) % net.queue.len());
                let Some(to) = net.target(&out) else { continue };
                let message = if op % 6 == 2 {
                    // Changed in flight: a byte flipped.
                    let mut bytes = encode(&out.message);
                    let at = usize::from(script.byte().unwrap_or(0)) % bytes.len();
                    bytes[at] ^= script.byte().unwrap_or(1) | 1;
                    match decode(&bytes) {
                        Ok(message) => message,
                        Err(_) => continue,
                    }
                } else {
                    out.message
                };
                let reply = net.members[to].receive(from, message);
                net.send(IDS[to], reply.messages);
            }
            3 if !net.queue.is_empty() => {
                net.queue.remove(usize::from(arg) % net.queue.len());
            }
            4 => {
                // Bytes from the script, as if a member sent them.
                let to = usize::from(arg) % IDS.len();
                let from = IDS[usize::from(script.byte().unwrap_or(0)) % IDS.len()];
                let n = usize::from(script.byte().unwrap_or(0));
                let bytes = script.bytes(n).to_vec();
                if let Ok(out) = net.members[to].receive_bytes(from, &bytes) {
                    net.send(IDS[to], out.messages);
                }
            }
            5 => {
                let i = usize::from(arg) % IDS.len();
                if !net.left[i] {
                    net.left[i] = true;
                    let out = net.members[i].leave();
                    net.send(IDS[i], out.messages);
                }
            }
            _ => {}
        }
        net.check();
    }
});
