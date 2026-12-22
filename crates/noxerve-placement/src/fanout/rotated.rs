//! Broadcast trees for many small messages: the members are ranked once per
//! view, and each message turns that order by an offset of its own. A member
//! finds its children by arithmetic, without working out the tree.
//!
//! # How a tree is computed
//!
//! 1. **Order.** The members of each site are ordered by a pseudo-random
//!    score of their id, the same for the whole view.
//! 2. **Turn.** A message's key gives each site an offset, and its order
//!    starts there and goes round. The sender is left out of the order.
//! 3. **Lay out.** The first of every site's turned order is its **head**
//!    for this message. The sender sends to one member ([`FIRST`]): the head
//!    of its own site, or the first head of another if it is alone in its
//!    site. Below its head, the turned order of a site fills a tree level by
//!    level, in which every member has up to [`INNER`] children. The places
//!    of a level go to the parents above in turn, so a last level that isn't
//!    full is shared out evenly. The heads form a tree as well, rooted at
//!    the head of the sender's site, in which each has up to [`BETWEEN`]
//!    heads among its children.
//!
//! # Guarantees
//!
//! For one view, any sender and any key:
//!
//! - **Same tree everywhere.** It is a pure function of the salt, the view's
//!   members, their sites, the sender and the key.
//! - **Exactly once.** Every member but the sender has exactly one parent,
//!   and the sender reaches all of them.
//! - **Bounded fan-out.** The sender has one child, so that one that sends
//!   all the time sends a copy of each message, about the mean, and any
//!   other member at most [`INNER`]. If that child crashes before it sends a
//!   message on, everybody else misses it, and comparisons bring it to them.
//! - **Few crossings.** A message enters each site but the sender's once.
//! - **Balance.** The offsets are uniform, so each member stands at each
//!   place of its site's tree equally often.
//! - **Cost.** An order costs one hash per member and view. The children of
//!   a member cost a few steps, whatever the size of the view.

use std::collections::BTreeMap;

use crate::rank::Scorer;
use crate::{GroupSalt, View, WorkerId};

/// Children of the sender, in all.
pub const FIRST: usize = 1;
/// Children of any other member, at most.
pub const INNER: usize = 8;
/// Of these, the heads of other sites that the head of a site sends to.
pub const BETWEEN: usize = 4;

const ORDER_DOMAIN: &[u8] = b"noxerve fanout order";

/// The trees of one view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RotatedTrees {
    /// The epoch of the view.
    epoch: u64,
    /// The members of each site, in the view's order.
    sites: Vec<Vec<WorkerId>>,
    /// Each member's site and its place there, sorted by member.
    places: Vec<(WorkerId, u32, u32)>,
}

impl RotatedTrees {
    /// The trees of `view`, whose members are at the sites that `site_of`
    /// names. Members without a site form one together.
    pub fn new(
        salt: &GroupSalt,
        view: &View,
        site_of: impl Fn(WorkerId) -> Option<String>,
    ) -> Self {
        let mut scorer = Scorer::new(salt, ORDER_DOMAIN, &[]);
        let mut by_site: BTreeMap<Option<String>, Vec<([u8; 32], WorkerId)>> = BTreeMap::new();
        for &w in view.members() {
            by_site
                .entry(site_of(w))
                .or_default()
                .push((scorer.score(w), w));
        }
        let sites: Vec<Vec<WorkerId>> = by_site
            .into_values()
            .map(|mut members| {
                members.sort_unstable();
                members.into_iter().map(|(_, w)| w).collect()
            })
            .collect();
        let mut places: Vec<_> = sites
            .iter()
            .enumerate()
            .flat_map(|(s, site)| {
                let placed = site.iter().enumerate();
                placed.map(move |(at, &w)| (w, s as u32, at as u32))
            })
            .collect();
        places.sort_unstable();
        Self {
            epoch: view.epoch(),
            sites,
            places,
        }
    }

    /// The epoch of the view whose trees these are.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether `member` is in the view.
    pub fn contains(&self, member: WorkerId) -> bool {
        self.place(member).is_some()
    }

    /// The members that `member` sends the message of `sender` with `key`
    /// on to. A sender outside the view counts to its first site. None for a
    /// member outside the view.
    pub fn children(&self, sender: WorkerId, key: u64, member: WorkerId) -> Vec<WorkerId> {
        let Some(tree) = self.tree(sender, key) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(INNER);
        if member == sender {
            if tree.len(tree.home) > 0 {
                out.push(tree.at(tree.home, 0));
            } else {
                tree.heads_under(0, &mut out);
            }
        } else if let Some((site, place)) = self.place(member) {
            let p = tree.turned(site, place);
            let mut heads = Vec::new();
            tree.heads_under(tree.head(site), &mut heads);
            let below = kids(p, INNER - heads.len(), INNER, tree.len(site));
            if p == 0 {
                out.append(&mut heads);
            }
            out.extend(below.map(|p| tree.at(site, p)));
        }
        out
    }

    /// The member that sends the message of `sender` with `key` on to
    /// `member`. None for the sender, for a member outside the view, and for
    /// the member that a sender outside the view sends to. It looks at the
    /// children of every member, so it is for rare steps, such as a parent
    /// that left: a few steps for each member of the view.
    pub fn parent(&self, sender: WorkerId, key: u64, member: WorkerId) -> Option<WorkerId> {
        if member == sender || self.place(member).is_none() {
            return None;
        }
        let members = self.places.iter().map(|(w, ..)| *w);
        members
            .filter(|w| *w != member)
            .find(|w| self.children(sender, key, *w).contains(&member))
    }

    fn place(&self, w: WorkerId) -> Option<(usize, usize)> {
        let at = self.places.binary_search_by_key(&w, |(w, ..)| *w).ok()?;
        let (_, site, place) = self.places[at];
        Some((site as usize, place as usize))
    }

    fn tree(&self, sender: WorkerId, key: u64) -> Option<Tree<'_>> {
        if self.sites.is_empty() {
            return None;
        }
        let place = self.place(sender);
        Some(Tree {
            sites: &self.sites,
            home: place.map_or(0, |(site, _)| site),
            sender: place.map(|(_, at)| at),
            key,
        })
    }
}

/// The tree of one message.
struct Tree<'a> {
    sites: &'a [Vec<WorkerId>],
    /// The sender's site.
    home: usize,
    /// The sender's place there, if it is a member.
    sender: Option<usize>,
    key: u64,
}

impl Tree<'_> {
    /// The members of `site` but the sender.
    fn len(&self, site: usize) -> usize {
        let sender = site == self.home && self.sender.is_some();
        self.sites[site].len() - usize::from(sender)
    }

    /// The offset by which an order of `len` is turned; `which` tells the
    /// orders of one message apart.
    fn offset(&self, which: usize, len: usize) -> usize {
        (mix(self.key ^ mix(which as u64)) % len as u64) as usize
    }

    /// The member at place `p` of the turned order of `site`.
    fn at(&self, site: usize, p: usize) -> WorkerId {
        let len = self.len(site);
        let at = (p + self.offset(site, len)) % len;
        let skip = site == self.home && self.sender.is_some_and(|s| at >= s);
        self.sites[site][at + usize::from(skip)]
    }

    /// Where the member at `place` of `site`, who is not the sender, stands
    /// in the turned order.
    fn turned(&self, site: usize, place: usize) -> usize {
        let len = self.len(site);
        let skip = site == self.home && self.sender.is_some_and(|s| place > s);
        (place - usize::from(skip) + len - self.offset(site, len)) % len
    }

    /// The place of `site`'s head among the heads. Place 0 is the root: the
    /// head of the sender's site, or the sender if it is alone there.
    fn head(&self, site: usize) -> usize {
        if site == self.home {
            return 0;
        }
        let others = self.sites.len() - 1;
        let at = site - usize::from(site > self.home);
        (at + others - self.offset(usize::MAX, others)) % others + 1
    }

    /// How many heads the root of the heads' tree sends to.
    fn heads_of_root(&self) -> usize {
        FIRST.min(self.sites.len() - 1)
    }

    /// The heads that the one at place `p` among them sends to.
    fn heads_under(&self, p: usize, out: &mut Vec<WorkerId>) {
        let others = self.sites.len() - 1;
        for q in kids(p, self.heads_of_root(), BETWEEN, others + 1) {
            let at = (q - 1 + self.offset(usize::MAX, others)) % others;
            let site = at + usize::from(at >= self.home);
            out.push(self.at(site, 0));
        }
    }
}

/// The places of the children of place `p` in a tree of `n`, in which place
/// 0 has `first` children and every other one `inner`. The places go level
/// by level, and those of a level go to the parents above in turn, so that
/// a last level that isn't full is shared out evenly.
fn kids(p: usize, first: usize, inner: usize, n: usize) -> impl Iterator<Item = usize> {
    let (mut start, mut size, mut count) = (0, 1, first);
    while p >= start + size {
        start += size;
        size *= count;
        count = inner;
    }
    let below = p + size;
    (0..count)
        .map(move |turn| below + turn * size)
        .take_while(move |q| *q < n)
}

/// One step of SplitMix64: spreads the bits of `x`.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
