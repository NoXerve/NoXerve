//! Bounded loads and two choices over a whole group of members: calls are
//! placed one after another and stay, as in the balls-into-bins analyses
//! the two rules come from.
//!
//! - **Bounded loads.** Calls with a key, the keys drawn from a Zipf
//!   distribution so that a few keys are far hotter than one member can
//!   carry. Without load every call goes to its key's first rank; with it,
//!   to the first member of the key's full ranking below ⌈c × mean⌉.
//! - **Two choices.** Calls without a key: each to one member drawn at
//!   random, or to the less loaded of two.

use crate::report::{Limit, Report};
use crate::{Args, key, salt};
use noxerve_placement::balance::{LoadBound, Rng, bounded, call_pair, two_choices};
use noxerve_placement::draw::DrawKey;
use noxerve_placement::{View, WorkerId, place};

pub fn run(args: &Args, r: &mut Report) {
    bounded_loads(args, r);
    choices(args, r);
}

fn bounded_loads(args: &Args, r: &mut Report) {
    const S: &str = "bounded loads";
    let n = args.members() as usize;
    let view = View::new(1, 0..n as WorkerId);
    // Four calls per member; every call needs the key's full ranking.
    let calls = 4 * n;
    let zipf = Zipf::new(10 * n, 1.0);
    let mut rng = Rng::new(args.seed);
    let bound = LoadBound::DEFAULT;
    let (mut first, mut with) = (vec![0u64; n], vec![0u64; n]);
    let mut off = 0u64;
    for _ in 0..calls {
        let k = zipf.draw(&mut rng);
        let ranked = place(&salt(), &view, b"sim/calls", &key(k), n);
        first[ranked[0] as usize] += 1;
        let w = bounded(&ranked, |w| with[w as usize], bound).expect("a worker");
        with[w as usize] += 1;
        if w != ranked[0] {
            off += 1;
        }
    }
    let mean = calls as f64 / n as f64;
    let busiest = |l: &[u64]| *l.iter().max().unwrap_or(&0) as f64 / mean;
    r.add(
        S,
        format!("{calls} keyed calls on {n} workers, Zipf keys: hottest key's share"),
        zipf.share(0),
        "",
        Limit::Report,
    );
    r.add(
        S,
        "busiest worker / mean, first rank only",
        busiest(&first),
        "×",
        Limit::Report,
    );
    r.add(
        S,
        "busiest worker / mean, bounded loads",
        busiest(&with),
        "×",
        // The law: never above ⌈c × mean⌉.
        Limit::AtMost(bound.capacity(calls as u64, n) as f64 / mean),
    );
    r.add(
        S,
        "calls off their key's first rank",
        off as f64 / calls as f64,
        "",
        Limit::Report,
    );
}

fn choices(args: &Args, r: &mut Report) {
    const S: &str = "two choices";
    let n = args.members() as usize;
    let members: Vec<WorkerId> = (0..n as WorkerId).collect();
    let calls = 8 * n;
    let mut rng = Rng::new(args.seed ^ 0x2c);
    let key = DrawKey::derive(&args.seed.to_be_bytes());
    let (mut one, mut two) = (vec![0u64; n], vec![0u64; n]);
    for call in 0..calls {
        one[rng.index(n)] += 1;
        // Each call draws at its own pedigree: its number.
        let pair = call_pair(&key, &(call as u64).to_be_bytes(), 0);
        let w = two_choices(&members, None, |w| two[w as usize] as f64, pair).expect("a worker");
        two[w as usize] += 1;
    }
    let mean = calls as f64 / n as f64;
    let gap = |l: &[u64]| *l.iter().max().unwrap_or(&0) as f64 - mean;
    // With two choices the busiest member holds about ln ln n / ln 2 calls
    // above the mean, however many calls; with one, about
    // sqrt(2 × mean × ln n), which grows with the calls.
    let law = (n as f64).ln().ln() / 2f64.ln();
    r.add(
        S,
        format!("{calls} calls on {n} workers: busiest above the mean, one choice"),
        gap(&one),
        "calls",
        Limit::Report,
    );
    r.add(
        S,
        "busiest above the mean, two choices",
        gap(&two),
        "calls",
        Limit::AtMost(law + 2.0),
    );
}

/// Zipf's distribution over `0..n`: rank i has weight 1 / (i + 1)^s.
struct Zipf {
    cumulative: Vec<f64>,
}

impl Zipf {
    fn new(n: usize, s: f64) -> Self {
        let mut total = 0.0;
        let mut cumulative = Vec::with_capacity(n);
        for i in 0..n {
            total += 1.0 / ((i + 1) as f64).powf(s);
            cumulative.push(total);
        }
        for c in &mut cumulative {
            *c /= total;
        }
        Zipf { cumulative }
    }

    fn draw(&self, rng: &mut Rng) -> u32 {
        let u = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
        let i = self.cumulative.partition_point(|&c| c <= u);
        i.min(self.cumulative.len() - 1) as u32
    }

    fn share(&self, i: usize) -> f64 {
        self.cumulative[i] - if i == 0 { 0.0 } else { self.cumulative[i - 1] }
    }
}
