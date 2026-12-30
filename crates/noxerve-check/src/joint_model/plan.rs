//! The configurations the joint-action model explores: the objects with
//! their balances and ticket counters, the transfers between them, the
//! ordinary calls beside them, and the budget of faults.

use super::frames::{Act, Obj, bit};

/// One joint action: a transfer, the change of each participant, the
/// first being the object its method runs at, its origin.
#[derive(Clone, Debug)]
pub struct Transfer {
    /// The participants and the change each makes to its balance, which
    /// sum to 0.
    pub legs: Vec<(Obj, i8)>,
    /// An action whose call this one's caller waits for: it begins only
    /// once that one ended at its origin.
    pub after: Option<Act>,
}

/// A configuration of the model.
#[derive(Clone, Debug)]
pub struct Plan {
    /// Each object's balance at the start.
    pub balances: Vec<i8>,
    /// The ticket counter of each object's first holder at the start.
    pub counters: Vec<u8>,
    /// The joint actions.
    pub actions: Vec<Transfer>,
    /// The attempts an action may make before its call's deadline.
    pub attempts: u8,
    /// Ordinary calls each object takes, each one intake that withdraws 1
    /// from the balance if it can.
    pub calls: Vec<u8>,
    /// The object that an ordinary call at each object leaves a
    /// consequence for, if any.
    pub effects: Vec<Option<Obj>>,
    /// Links that may close, losing what is in flight on them.
    pub losses: u8,
    /// Frames that may arrive twice.
    pub duplicates: u8,
    /// Handovers of an object to a new holder.
    pub handovers: u8,
    /// Answers that arrive before their leg and that a participant drops,
    /// its room being short.
    pub drops: u8,
    /// Whether to search for a lasso, a fair cycle or end without every
    /// action ended, besides the checks of every state.
    pub lasso: bool,
    /// The answers of one limited account that each object has room for,
    /// or 0 for room enough.
    pub room: u8,
    /// The account of each action: 0 for one whose room is not limited.
    pub accounts: Vec<u8>,
}

impl Plan {
    fn new(balances: Vec<i8>, actions: Vec<Transfer>) -> Self {
        let n = balances.len();
        let accounts = vec![0; actions.len()];
        Plan {
            balances,
            counters: vec![0; n],
            actions,
            attempts: 3,
            calls: vec![0; n],
            effects: vec![None; n],
            losses: 0,
            duplicates: 0,
            handovers: 0,
            drops: 0,
            lasso: false,
            room: 0,
            accounts,
        }
    }

    fn pay(from: Obj, to: Obj) -> Transfer {
        Transfer {
            legs: vec![(from, -1), (to, 1)],
            after: None,
        }
    }

    /// The triangle of payments of docs/as-of.md, section 10: B pays C, A
    /// pays B and C pays A, each 1 of a balance of 1, so each pair of
    /// actions shares one object. With equal counters, tickets tie and the
    /// order of the actions breaks the tie. The youngest of three actions
    /// that each share one object with each other is refused at most once
    /// by each attempt of an older one, so it needs at most 4 attempts.
    pub fn triangle() -> Self {
        Plan {
            attempts: 4,
            ..Plan::new(
                vec![1, 1, 1],
                vec![Plan::pay(1, 2), Plan::pay(0, 1), Plan::pay(2, 0)],
            )
        }
    }

    /// Two payments each way between A and B, begun at once: each action
    /// meets the other at both objects, so the younger is refused at most
    /// once at each, and needs at most 3 attempts.
    pub fn swap() -> Self {
        Plan {
            attempts: 3,
            ..Plan::new(vec![1, 1], vec![Plan::pay(0, 1), Plan::pay(1, 0)])
        }
    }

    /// Two transfers over three objects each that share two of them: A
    /// pays B and C 1 each, and D pays B and C 1 each. The younger is
    /// refused at most once at each shared object, so it needs at most 3
    /// attempts, and a retry may reach a participant that still holds a
    /// pledge of its earlier attempt.
    pub fn overlap() -> Self {
        let first = vec![(0, -2), (1, 1), (2, 1)];
        let second = vec![(3, -2), (1, 1), (2, 1)];
        let transfer = |legs| Transfer { legs, after: None };
        Plan {
            attempts: 3,
            ..Plan::new(vec![2, 0, 0, 2], vec![transfer(first), transfer(second)])
        }
    }

    /// Two payments into an object that pays a third: A and C each pay B
    /// 1 while B pays D 1. B's own pledge stays open until D answers, so
    /// the legs of both older payments may wait behind it. The youngest is
    /// refused at most once by each attempt of an older one, so it needs at
    /// most 4 attempts.
    pub fn hub() -> Self {
        Plan {
            attempts: 4,
            ..Plan::new(
                vec![1, 1, 1, 0],
                vec![Plan::pay(0, 1), Plan::pay(2, 1), Plan::pay(1, 3)],
            )
        }
    }

    /// `plan` with room for one answer of each limited account at each
    /// object, and these accounts for its actions.
    fn rooms(plan: Plan, accounts: Vec<u8>) -> Self {
        Plan {
            room: 1,
            accounts,
            ..plan
        }
    }

    /// The payments each way, of one account with room for one answer at
    /// each object, so each object's own pledge fills its room. Room never
    /// reorders actions: the older waits at the younger's origin, the
    /// younger is refused at the older's, and both commit.
    pub fn swap_room() -> Self {
        Plan::rooms(Plan::swap(), vec![1, 1])
    }

    /// The triangle, with A's and C's payments of one account with room
    /// for one answer at each object.
    pub fn triangle_room() -> Self {
        Plan::rooms(Plan::triangle(), vec![0, 1, 1])
    }

    /// The payments into one object, with A's and C's of one account with
    /// room for one answer at each object. Both legs wait at B behind its
    /// own younger pledge: the first to come reserves the room, and the
    /// other is refused for room if the first is older, or waits for room
    /// if it is younger.
    pub fn hub_room() -> Self {
        Plan::rooms(Plan::hub(), vec![1, 1, 0])
    }

    /// The payments into one object with two limited accounts: A's payment
    /// and B's own of one, C's of another. A's leg waits at B for the room
    /// that B's younger pledge holds, while C's reserves its own account's.
    pub fn two_accounts() -> Self {
        Plan::rooms(Plan::hub(), vec![1, 2, 1])
    }

    /// A refusal for room in an action over three objects: E pays H2, and
    /// O pays H and H2, both of one account. An ordinary call at each of H
    /// and H2 makes legs wait there, so E's older leg may hold H2's room
    /// when O's comes, which is refused for room, while O's leg waits at
    /// H for the call. With an answer dropped for room.
    pub fn three_room() -> Self {
        let legs = vec![(0, -2), (1, 1), (2, 1)];
        let transfer = Transfer { legs, after: None };
        Plan {
            calls: vec![0, 1, 1, 0],
            drops: 1,
            ..Plan::rooms(
                Plan::new(vec![2, 0, 0, 1], vec![Plan::pay(3, 2), transfer]),
                vec![1, 1],
            )
        }
    }

    /// A refusal for room of one account while another's leg waits: E pays
    /// H; O's first action, of a second account, over O, H and K, is
    /// refused by K's own method; then O pays H, of E's account. An
    /// ordinary call at H makes E's leg hold H's room for that account, so
    /// O's payment is refused for room there while the first action's leg
    /// may still wait.
    pub fn two_accounts_three_ways() -> Self {
        let first = Transfer {
            legs: vec![(0, 0), (1, 1), (2, -1)],
            after: None,
        };
        let mut second = Plan::pay(0, 1);
        second.after = Some(1);
        Plan {
            calls: vec![0, 1, 0, 0],
            ..Plan::rooms(
                Plan::new(vec![2, 0, 0, 1], vec![Plan::pay(3, 1), first, second]),
                vec![1, 2, 1],
            )
        }
    }

    /// The origin keeps its room until it holds every answer: Q pays O
    /// and H, and O pays H and Q, both of one account with room for one
    /// answer at each object. Q's payment begins first, so O's is refused
    /// by rank at Q and aborted at O while H's answer is still out, and
    /// Q's leg that then reaches O waits for the room O's attempt keeps.
    /// Q's payment has a third participant so that, admitted at O, its
    /// answer stays open there until H answers.
    pub fn origin_room() -> Self {
        let transfer = |legs| Transfer { legs, after: None };
        let first = transfer(vec![(2, -2), (0, 1), (1, 1)]);
        let second = transfer(vec![(0, -2), (1, 1), (2, 1)]);
        Plan::rooms(Plan::new(vec![2, 0, 2], vec![first, second]), vec![1, 1])
    }

    /// Freed room goes to the oldest waiting leg: P pays D, of no limited
    /// account, while C pays O and O pays P, both of one account with room
    /// for one answer at each object. C's older leg waits at O for the
    /// room O's own payment holds. P's pledge refuses O's payment, and if
    /// P's notice that it ended reaches O before its refusal, O's retry is
    /// ready in the step its room frees, and must leave that room to C's
    /// waiting leg.
    pub fn oldest_first() -> Self {
        Plan::rooms(
            Plan::new(
                vec![1, 1, 1, 0],
                vec![Plan::pay(1, 3), Plan::pay(2, 0), Plan::pay(0, 1)],
            ),
            vec![0, 1, 1],
        )
    }

    /// Two transfers that share two of three objects: A pays B and C, and
    /// B pays C. A retry meets a pledge of its earlier attempt, as in the
    /// two transfers over four objects, with fewer states.
    pub fn overlap_three() -> Self {
        let first = vec![(0, -2), (1, 1), (2, 1)];
        let transfer = |legs| Transfer { legs, after: None };
        Plan {
            attempts: 3,
            ..Plan::new(
                vec![2, 1, 0],
                vec![transfer(first), transfer(vec![(1, -1), (2, 1)])],
            )
        }
    }

    /// The account of action `a`, or 0.
    pub fn account(&self, a: Act) -> u8 {
        self.accounts[usize::from(a)]
    }

    /// One action over three objects: A and C each pay 1 to B. With C's
    /// balance 0, C's own method refuses its leg. With room for one answer
    /// that comes before its leg to be dropped.
    pub fn three_way(c: i8) -> Self {
        let legs = vec![(0, -1), (1, 2), (2, -1)];
        Plan {
            drops: 1,
            ..Plan::new(vec![1, 0, c], vec![Transfer { legs, after: None }])
        }
    }

    /// A pays B while each of A and B takes an ordinary call that withdraws
    /// what it can.
    pub fn beside_calls() -> Self {
        Plan {
            calls: vec![1, 1],
            ..Plan::new(vec![1, 0], vec![Plan::pay(0, 1)])
        }
    }

    /// An ordinary call at A leaves a consequence for B, while A pays B.
    pub fn consequence() -> Self {
        Plan {
            calls: vec![1, 0],
            effects: vec![Some(1), None],
            ..Plan::new(vec![2, 0], vec![Plan::pay(0, 1)])
        }
    }

    /// Tickets spread: C pays B twice, one call after the other, and A,
    /// whose worker has issued 3 tickets before, pays B in between.
    pub fn spread() -> Self {
        let mut second = Plan::pay(2, 1);
        second.after = Some(0);
        Plan {
            counters: vec![3, 0, 0],
            ..Plan::new(
                vec![1, 0, 2],
                vec![Plan::pay(2, 1), second, Plan::pay(0, 1)],
            )
        }
    }

    /// The same plan with this budget of faults.
    pub fn faults(self, losses: u8, duplicates: u8, handovers: u8) -> Self {
        Plan {
            losses,
            duplicates,
            handovers,
            ..self
        }
    }

    /// How many objects there are.
    pub fn objects(&self) -> usize {
        self.balances.len()
    }

    /// The object where action `a`'s method runs.
    pub fn origin(&self, a: Act) -> Obj {
        self.actions[usize::from(a)].legs[0].0
    }

    /// The participants of action `a`.
    pub fn parts(&self, a: Act) -> impl Iterator<Item = Obj> + '_ {
        self.actions[usize::from(a)].legs.iter().map(|&(o, _)| o)
    }

    /// The participants of action `a`, as a mask.
    pub fn mask(&self, a: Act) -> u8 {
        self.parts(a).fold(0, |m, o| m | bit(o))
    }

    /// The change action `a` makes at object `o`.
    pub fn delta(&self, a: Act, o: Obj) -> i8 {
        let legs = &self.actions[usize::from(a)].legs;
        legs.iter().find(|&&(p, _)| p == o).map_or(0, |&(_, d)| d)
    }
}
