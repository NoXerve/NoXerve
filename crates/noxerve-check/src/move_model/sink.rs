//! What reaches the sink, and the votes that certificates count.

use super::*;

impl World {
    /// The lifetimes that voter `voter` signed a vote in `epoch` for, in
    /// any of its incarnations.
    pub fn signed_for(&self, voter: WorkerId, epoch: Stamp) -> Vec<Holder> {
        (self.signed.iter())
            .filter(|((v, _, e), _)| *v == voter && *e == epoch)
            .map(|(_, holder)| *holder)
            .collect()
    }
}

impl MoveModel {
    /// Voter `voter` signed, in its incarnation `incarnation`, a vote for
    /// `holder` in epoch `token`: one for another lifetime in that epoch
    /// and incarnation is a lie, and so is one in a later incarnation than
    /// a vote for another lifetime that a certificate counts.
    pub(super) fn signed(
        w: &mut World,
        voter: WorkerId,
        incarnation: u64,
        token: Stamp,
        holder: Holder,
    ) {
        let entry = w.signed.entry((voter, incarnation, token));
        w.lied |= *entry.or_insert(holder) != holder;
        let counted = w.counted.get(&(token, ModelKey(voter).public()));
        let against = |&(h, i): &(Holder, u64)| h != holder && i < incarnation;
        w.against_counted |= counted.is_some_and(|c| c.iter().any(against));
    }

    /// Takes in the votes of a certificate that a holder acquired or
    /// showed: a voter that signed a vote for another lifetime in its
    /// epoch, in a later incarnation than the vote counted, lied. One of an
    /// earlier incarnation is a vote it forgot as it lost its state, which
    /// decided nothing, and the vote counted is the one it signed again.
    pub(super) fn count(w: &mut World, certificate: &Certificate) {
        let (token, holder) = (certificate.token, certificate.holder);
        for seal in &certificate.votes {
            let voter = crate::owner(&seal.key);
            let other = |((v, i, e), h): (&(WorkerId, u64, Stamp), &Holder)| {
                *v == voter && *e == token && *h != holder && *i > seal.incarnation
            };
            w.against_counted |= w.signed.iter().any(other);
            // A holder renews its certificate from confirm votes, so one
            // lifetime's certificates may carry a voter's vote of one
            // incarnation and later of the next: one lifetime holds the
            // epoch all the same.
            let before = w.counted.entry((token, seal.key)).or_default();
            before.insert((holder, seal.incarnation));
        }
    }

    /// An effect at the sink.
    pub(super) fn effect(&self, w: &mut World, certificate: &Certificate) {
        Self::count(w, certificate);
        let (token, holder) = (certificate.token, certificate.holder);
        let before = w.sink.newest();
        let followed = w.sink.set();
        let signed_by: Vec<WorkerId> = certificate
            .votes
            .iter()
            .map(|s| crate::owner(&s.key))
            .collect();
        let new_set = !signed_by.iter().all(|v| self.from.contains(v));
        let tag = holder.worker * 1000 + holder.incarnation;
        // One effect per tenure and set signed by.
        let id = tag * 10 + u64::from(new_set);
        // An epoch it took for this holder already needs no certificate
        // again.
        let known = w.sink_took.get(&token) == Some(&tag);
        match w.sink.accept(token, certificate, id) {
            Ok(()) => {
                if before.is_some_and(|b| token < b) {
                    w.sink_regressed = true;
                }
                if *w.sink_took.entry(token).or_insert(tag) != tag {
                    w.sink_split = true;
                }
                if new_set && !known {
                    // It followed the moves to the set that signed, before
                    // or with this certificate.
                    let now = w.sink.set();
                    if !signed_by.iter().all(|v| now.contains(v)) {
                        w.sink_unmoved = true;
                    }
                    if w.sink_refused_new {
                        w.sink_took_new_after_refusal = true;
                    }
                }
            }
            Err(FenceRefusal::Uncertified(_))
                if new_set && certificate.moves.is_empty() && followed == self.from =>
            {
                w.sink_refused_new = true;
            }
            Err(_) => {}
        }
    }
}
