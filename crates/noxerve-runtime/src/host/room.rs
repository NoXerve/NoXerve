//! The rule of room of `docs/users.md`, by which accounts share a fixed
//! room by their weights. One rule serves every room the host shares between
//! accounts, the callers' part of a worker's resource table, a worker's
//! budget for the copies of calls that wait for another run, and the
//! memory of a node's workers, each with its own sizes and its own answer
//! to when shares bind.

/// When an account's share bounds what it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Binds {
    /// On every ask, so room is kept for accounts that come later.
    Always,
    /// Only when the room is short. Any ask that fits is granted, so one
    /// account alone may fill the room, and a refused account learns
    /// whether it was under its share, which is the case in which room is
    /// to be taken back from the account furthest above its own.
    WhenShort,
}

/// A room that accounts share by their weights. An account's share is the
/// part times its weight over the weights of the accounts that hold room,
/// its own included, and `newcomer`, and never less than `floor`. A
/// `newcomer` weight keeps room for an account that holds none yet. An
/// account that holds some already does not take the last `kept` of the
/// part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rule {
    /// The room the accounts share.
    pub(super) part: u64,
    /// The least share of any account, however many hold room.
    pub(super) floor: u64,
    /// The last room, which only an account that holds none takes.
    pub(super) kept: u64,
    /// The weight of an account yet to come, which every share leaves room
    /// for, or 0 for none.
    pub(super) newcomer: u64,
    /// When the shares bind.
    pub(super) binds: Binds,
}

/// An account's ask for room, and what holds room beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ask {
    /// The room it asks for.
    pub(super) n: u64,
    /// The room it holds already.
    pub(super) mine: u64,
    /// Its weight, at least 1.
    pub(super) weight: u64,
    /// The weights of the other accounts that hold room, summed.
    pub(super) others: u64,
    /// The room every account holds, its own included.
    pub(super) total: u64,
}

/// Why an ask was refused. Each names the bound it would pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Past {
    /// More than the account could hold even alone, so the ask is never
    /// granted, whatever ends.
    Never(u64),
    /// More than the room left, which is the room an account may fill,
    /// with the account's share.
    Room {
        /// The room the account may fill.
        room: u64,
        /// The account's share.
        share: u64,
    },
    /// More than the account's share, where shares always bind.
    Share(u64),
}

/// `a * b / c`, rounded down, without overflow on the way.
pub(super) fn scaled(a: u64, b: u64, c: u64) -> u64 {
    let q = u128::from(a) * u128::from(b) / u128::from(c.max(1));
    u64::try_from(q).unwrap_or(u64::MAX)
}

impl Rule {
    /// The most an account of `weight` could hold, alone.
    pub(super) fn most(&self, weight: u64) -> u64 {
        scaled(self.part, weight, weight + self.newcomer)
    }

    /// The share of an account of `weight`, beside other accounts whose
    /// weights sum to `others`.
    pub(super) fn share(&self, weight: u64, others: u64) -> u64 {
        scaled(self.part, weight, others + weight + self.newcomer).max(self.floor)
    }

    /// Grants `ask`, or says which bound it would pass. Nothing is taken
    /// here; the caller takes the room once this grants it.
    pub(super) fn admits(&self, ask: Ask) -> Result<(), Past> {
        if ask.n == 0 {
            return Ok(());
        }
        let weight = ask.weight.max(1);
        let most = self.most(weight);
        if ask.n > most {
            return Err(Past::Never(most));
        }
        let room = if ask.mine > 0 {
            self.part.saturating_sub(self.kept)
        } else {
            self.part
        };
        let share = self.share(weight, ask.others);
        if ask.total.saturating_add(ask.n) > room {
            return Err(Past::Room { room, share });
        }
        if self.binds == Binds::Always && ask.mine.saturating_add(ask.n) > share {
            return Err(Past::Share(share));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shares that keep room for one more account, as a worker's resource
    /// table keeps them.
    const KEEPS: Rule = Rule {
        part: 120,
        floor: 0,
        kept: 0,
        newcomer: 1,
        binds: Binds::Always,
    };

    /// Shares that bind only when the room is short, as a node's memory
    /// takes them.
    const FILLS: Rule = Rule {
        part: 120,
        floor: 0,
        kept: 0,
        newcomer: 0,
        binds: Binds::WhenShort,
    };

    fn ask(n: u64, mine: u64, weight: u64, others: u64, total: u64) -> Ask {
        Ask {
            n,
            mine,
            weight,
            others,
            total,
        }
    }

    #[test]
    fn shares_that_always_bind_leave_room_for_one_more() {
        // Alone, an account of weight 1 holds half, and of weight 2 two
        // thirds, and the rest waits for an account that comes later.
        assert_eq!(KEEPS.most(1), 60);
        assert_eq!(KEEPS.most(2), 80);
        assert_eq!(KEEPS.admits(ask(60, 0, 1, 0, 0)), Ok(()));
        assert_eq!(KEEPS.admits(ask(1, 60, 1, 0, 60)), Err(Past::Share(60)));
        assert_eq!(KEEPS.admits(ask(61, 0, 1, 0, 0)), Err(Past::Never(60)));
        // Beside an account of weight 1, one of weight 2 holds half and
        // the other a quarter.
        assert_eq!(KEEPS.share(2, 1), 60);
        assert_eq!(KEEPS.share(1, 2), 30);
        assert_eq!(KEEPS.admits(ask(30, 0, 1, 2, 60)), Ok(()));
        assert_eq!(KEEPS.admits(ask(31, 0, 1, 2, 60)), Err(Past::Share(30)));
        // An account past the room left is refused, whatever its share.
        assert_eq!(
            KEEPS.admits(ask(10, 0, 1, 2, 115)),
            Err(Past::Room {
                room: 120,
                share: 30
            })
        );
        // Nothing asked is always granted.
        assert_eq!(KEEPS.admits(ask(0, 500, 1, 9, 500)), Ok(()));
    }

    #[test]
    fn shares_that_bind_when_short_let_one_account_fill_the_room() {
        assert_eq!(FILLS.most(1), 120);
        assert_eq!(FILLS.admits(ask(120, 0, 1, 0, 0)), Ok(()));
        // Past its share, an account still takes room that is idle.
        assert_eq!(FILLS.admits(ask(30, 90, 1, 1, 90)), Ok(()));
        // When the room is short, the refusal carries the share, here of
        // an account under it beside one of weight 1.
        assert_eq!(
            FILLS.admits(ask(30, 0, 1, 1, 120)),
            Err(Past::Room {
                room: 120,
                share: 60
            })
        );
        assert_eq!(FILLS.admits(ask(121, 0, 1, 0, 0)), Err(Past::Never(120)));
    }

    #[test]
    fn the_last_room_waits_for_an_account_that_holds_none() {
        let rule = Rule {
            part: 100,
            floor: 8,
            kept: 8,
            newcomer: 1,
            binds: Binds::Always,
        };
        // With many accounts the floor holds.
        assert_eq!(rule.share(1, 50), 8);
        assert_eq!(
            rule.admits(ask(4, 4, 1, 50, 92)),
            Err(Past::Room { room: 92, share: 8 })
        );
        assert_eq!(rule.admits(ask(4, 0, 1, 50, 92)), Ok(()));
    }
}
