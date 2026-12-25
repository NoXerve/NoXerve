//! Draws from a seed: the same numbers on every worker, in every run.
//!
//! A function that must give the same answer wherever it runs, such as a
//! chunk of a Monte Carlo estimate that the runtime library may run again
//! on another worker, draws from a seed it is given instead of from
//! randomness. The generator is SplitMix64 (Steele, Lea and Flood, 2014):
//! short, published and easy to write in any language, so every SDK draws
//! the same numbers from the same seed. The tests below hold its published
//! test vectors.

/// Draws from a seed, one 64-bit number at a time. Made by [`seeded`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draws {
    state: u64,
}

/// Draws from `seed`: the same sequence on every worker, in every run.
pub fn seeded(seed: u64) -> Draws {
    Draws { state: seed }
}

impl Draws {
    /// The next number, uniform over all 64-bit values.
    pub fn u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(seed: u64) -> [u64; 5] {
        let mut draws = seeded(seed);
        [(); 5].map(|()| draws.u64())
    }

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

    #[test]
    fn one_seed_gives_one_sequence() {
        assert_eq!(first(7), first(7));
        assert_ne!(first(7), first(8));
    }
}
