//! A seeded generator, SplitMix64 (Steele, Lea and Flood, 2014), which is
//! the generator that one draw seeds (docs/protocol.md, section 6.10), for
//! the crates that draw from one.
//!
//! A state machine never reads the operating system's randomness, so that
//! a run is fully determined by its inputs. Whatever needs many random
//! numbers at one position seeds a [`Rng`] there, from one draw or from a
//! simulation's seed.

/// The increment of SplitMix64's state, the golden ratio in 64 bits.
const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

/// SplitMix64's output function, which spreads the bits of a state.
fn finish(z: u64) -> u64 {
    let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// One step of SplitMix64 from the state `x`, a fixed mix that spreads the
/// bits of `x`. It is the first number of `Rng::new(x)`.
pub fn mix(x: u64) -> u64 {
    finish(x.wrapping_add(GAMMA))
}

/// A small, seeded pseudo-random generator (SplitMix64). It is fast, the
/// same on every platform, and good enough for every choice NoXerve draws
/// and every simulation it runs.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// A generator from `seed`. Every seed, zero included, is fine.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(GAMMA);
        finish(self.0)
    }

    /// A number in `0..n`, by multiply and shift. `n` must be above 0.
    pub fn below(&mut self, n: u64) -> u64 {
        ((self.next_u64() as u128 * n as u128) >> 64) as u64
    }

    /// An index in `0..len`. `len` must be above 0.
    pub fn index(&mut self, len: usize) -> usize {
        self.below(len as u64) as usize
    }

    /// A number in `[0, 1)`, from the top 53 bits.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// True with probability `p`. Draws nothing when `p` is 0 or less.
    pub fn chance(&mut self, p: f64) -> bool {
        p > 0.0 && self.unit() < p
    }

    /// Shuffles `items` in place (Fisher and Yates).
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.index(i + 1);
            items.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(seed: u64) -> [u64; 5] {
        let mut rng = Rng::new(seed);
        [(); 5].map(|()| rng.next_u64())
    }

    /// The published test vectors of SplitMix64.
    #[test]
    fn draws_the_published_splitmix64_sequence() {
        assert_eq!(
            first(1_234_567),
            [
                6_457_827_717_110_365_317,
                3_203_168_211_198_807_973,
                9_817_491_932_198_370_423,
                4_593_380_528_125_082_431,
                16_408_922_859_458_223_821,
            ]
        );
        assert_eq!(
            first(0),
            [
                0xe220_a839_7b1d_cdaf,
                0x6e78_9e6a_a1b9_65f4,
                0x06c4_5d18_8009_454f,
                0xf88b_b8a8_724c_81ec,
                0x1b39_896a_51a8_749b,
            ]
        );
    }

    /// What every other method draws from a seed, pinned. The generators
    /// this one replaced gave these same numbers, so seeds and vectors
    /// keep their meaning.
    #[test]
    fn every_draw_is_pinned() {
        let mut rng = Rng::new(7);
        let below: Vec<u64> = (0..8).map(|_| rng.below(10)).collect();
        assert_eq!(below, [3, 0, 9, 5, 4, 2, 4, 3]);
        let mut rng = Rng::new(7);
        let index: Vec<usize> = (0..4).map(|_| rng.index(1000)).collect();
        assert_eq!(index, [389, 16, 900, 582]);
        let mut rng = Rng::new(42);
        let unit = [(); 3].map(|()| rng.unit().to_bits());
        assert_eq!(
            unit,
            [
                0x3fe7_bae6_44c5_fd6d,
                0x3fc4_77f1_99d9_3378,
                0x3fd1_d499_d5c4_c3e6
            ]
        );
        let mut rng = Rng::new(42);
        let chance: Vec<bool> = (0..8).map(|_| rng.chance(0.5)).collect();
        assert_eq!(chance, [false, true, true, true, true, false, true, false]);
        let mut items: Vec<u32> = (0..10).collect();
        Rng::new(9).shuffle(&mut items);
        assert_eq!(items, [8, 4, 3, 7, 0, 1, 5, 2, 9, 6]);
        assert_eq!(
            [mix(0), mix(1), mix(0xdead_beef)],
            [
                0xe220_a839_7b1d_cdaf,
                0x910a_2dec_8902_5cc1,
                0x4adf_b90f_68c9_eb9b
            ]
        );
    }

    #[test]
    fn mix_is_the_first_draw() {
        for x in [0, 1, 7, u64::MAX] {
            assert_eq!(mix(x), Rng::new(x).next_u64());
        }
    }

    #[test]
    fn chance_of_nothing_draws_nothing() {
        let (mut a, mut b) = (Rng::new(3), Rng::new(3));
        assert!(!a.chance(0.0));
        assert_eq!(a.next_u64(), b.next_u64());
    }

    #[test]
    fn below_stays_in_range_and_spreads() {
        let mut rng = Rng::new(7);
        let mut counts = [0u32; 10];
        for _ in 0..10_000 {
            counts[rng.index(10)] += 1;
        }
        assert!(
            counts.iter().all(|&c| (800..1200).contains(&c)),
            "{counts:?}"
        );
    }
}
