//! A voter behind the moves puts a candidate's request aside, as the
//! runtime's do (`noxerve-runtime`, module `hold::installs`): the candidate
//! counts the request lost to it and installs the moves on it, and once the
//! voter says it installed them, it counts as back, once for those moves.

use super::*;

impl MoveModel {
    /// Voter `voter` put a request of candidate `c` aside, behind the moves
    /// `chain` that the candidate knows: it is installed.
    pub(super) fn install_behind(
        &self,
        w: &mut World,
        c: usize,
        voter: WorkerId,
        chain: Vec<MoveCertificate>,
    ) {
        let out = w.candidates[c].candidate.abstains(voter);
        self.outputs(w, c, out);
        let installs = &mut w.candidates[c].installs;
        if installs.get(&voter) != Some(&(chain.len(), true)) {
            installs.insert(voter, (chain.len(), false));
        }
        w.net.insert(Envelope {
            from: self.candidates[c],
            to: voter,
            msg: Msg::Move(MoveRequest::Install { chain }),
        });
    }

    /// Voter `voter` installed the moves, or had: if it put a request of
    /// candidate `c` aside, it counts as back.
    pub(super) fn installed(&self, w: &mut World, c: usize, voter: WorkerId) {
        let Some((_, back)) = w.candidates[c].installs.get_mut(&voter) else {
            return;
        };
        if std::mem::replace(back, true) {
            return;
        }
        let out = w.candidates[c].candidate.voter_back(voter);
        self.outputs(w, c, out);
    }
}
