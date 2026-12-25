//! The scenarios: each an execution that a review found, or a plant's
//! ground.

use super::*;

impl OutcomeModel {
    fn scenario(stems: Vec<Set>, rank: Vec<u8>, replicas: usize, rules: Rules) -> Self {
        Self {
            stems,
            rank,
            replicas,
            mortal: 0,
            amnesiac: 0,
            resolvers: 1,
            rounds: 2,
            faults: 0,
            clients: vec![0, 1],
            live: true,
            rules,
            mutant: OutcomeMutant::None,
        }
    }

    /// A first set that shrinks. Five workers with five replicas: a first
    /// use at 0 completes on workers 3, 4 and 5, which then die, and the
    /// stem keeps 1, 2 and 3. Under the first design, 1 and 2 were in the
    /// first set at 0, count as resolved, and take a second first use.
    pub fn shrinking(rules: Rules) -> Self {
        Self {
            mortal: bit(4) | bit(5),
            ..Self::scenario(vec![0b11_1110, 0b1110], vec![3, 4, 5, 1, 2], 5, rules)
        }
    }

    /// A member that entered a first set without resolving it. Workers 1
    /// and 2 complete a first use at 0 and die; the stem drops them, then
    /// takes in 6. Worker 4 entered the first set at 1 and is in it at 2
    /// as well: under the first design it counts as resolved, and with 3
    /// takes a second first use. Under the current rules the key waits:
    /// its first set at 0 lost a write quorum before carrying it.
    pub fn lazy_entry(rules: Rules) -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b111_1000],
                vec![1, 2, 3, 4, 6, 5],
                3,
                rules,
            )
        }
    }

    /// A stray first use met by a freeze. Worker 1 stores a first use at 0
    /// that 2 and 3 refuse, frozen; worker 4 enters the first set at 1.
    /// Under the first design 1 and 4 answer with the pin to the set at 0,
    /// whose other members refuse it: the key is stuck.
    pub fn stray(rules: Rules) -> Self {
        Self::scenario(vec![0b1110, 0b1_1110], vec![1, 2, 4, 3], 3, rules)
    }

    /// Two newcomers win places in the first set, which could make a
    /// write quorum on their own, and worker 3 of the set at 0 may die.
    pub fn growth(rules: Rules) -> Self {
        Self {
            mortal: bit(3),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3, rules)
        }
    }

    /// A resolution that straddles the completion. The first set at 0 is
    /// {1, 2, 3}, at 1 it is {2, 4, 5}. A stray first use reaches only 1;
    /// 4 resolves the outcome at 0, sees 1's record and settles `used`;
    /// 1 dies before its push arrives, and 2 and 3 report with nothing.
    /// Under the second design 2 and 5 take `void` from the completion and
    /// take a first use at 1, and then 4's settle reaches 2 and 3, which
    /// accept it: `used` at both epochs.
    pub fn straddle(rules: Rules) -> Self {
        Self {
            mortal: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 2, 3, 1], 3, rules)
        }
    }

    /// Two resolvers at once, one on each side of the completion, as in
    /// [`Self::straddle`]: 4 resolves before the completion for the first
    /// use it holds, and another member of the set at 1, finding one
    /// record and no quorum, resolves after it. Round messages may be
    /// answered into the void or handled twice, up to `faults`, and a
    /// message of a round given up is still handled.
    pub fn rivals(rules: Rules, faults: u8) -> Self {
        Self {
            resolvers: 2,
            rounds: 3,
            faults,
            ..Self::straddle(rules)
        }
    }

    /// Stems pruned past an epoch that the completion left undecided.
    /// Workers 1 and 2 complete a first use at 0 and die before they
    /// carry it; the stem drops them, then takes in 6 and 7, which win
    /// two places in the first set at 2. Under the second design nobody
    /// marks the key, the stem of epoch 0 is gone, and 6 and 7 take
    /// `void` and a second first use.
    pub fn pruned(rules: Rules) -> Self {
        Self {
            mortal: bit(1) | bit(2),
            clients: vec![0, 2],
            live: false,
            ..Self::scenario(
                vec![0b11_1110, 0b11_1000, 0b1111_1000],
                vec![1, 2, 3, 6, 7, 4, 5],
                3,
                rules,
            )
        }
    }

    /// A member that lost its state answers a resolution. A first use at 0
    /// completes on 1 and 2, and 1 starts again without its state; 4
    /// resolves the outcome at 0 and is answered by 1 and 3. Under the
    /// second design they show nothing, the round settles `void`, and 4
    /// and 5 take a second first use while 2 still holds the first.
    pub fn amnesia(rules: Rules) -> Self {
        Self {
            amnesiac: bit(1),
            ..Self::scenario(vec![0b1110, 0b11_1110], vec![4, 5, 1, 2, 3], 3, rules)
        }
    }
}
