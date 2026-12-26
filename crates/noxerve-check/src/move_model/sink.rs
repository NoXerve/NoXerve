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
    /// Takes in the votes of a certificate that a holder acquired or
    /// showed.
    pub(super) fn count(w: &mut World, certificate: &Certificate) {
        for seal in &certificate.votes {
            let (holder, incarnation) = (certificate.holder, seal.incarnation);
            let before = w.counted.entry((certificate.token, seal.key)).or_default();
            // A holder renews its certificate from confirm votes, so one
            // lifetime's certificates may carry a voter's vote of one
            // incarnation and later of the next: one lifetime holds the
            // epoch all the same, and only two lifetimes count.
            w.two_lives |= (before.iter()).any(|&(h, i)| h != holder && i != incarnation);
            before.insert((holder, incarnation));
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
