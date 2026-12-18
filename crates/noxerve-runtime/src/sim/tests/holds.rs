//! What an attempt to acquire a hold says when it fails.

use noxerve_replication::hold::{HoldReply, Instance, RoundId, SignedReply};

use super::*;
use crate::hold::{HoldError, PeerSigner, Refusal, Token, reply_to_wire};
use crate::serve::worker_id;
use crate::wire::{HoldFrame, HoldMessage, HoldSeal};

/// An attempt that no voter refuses fails as one that no majority answered,
/// also when a refusal of an earlier round arrives while it is under way,
/// whatever that one's reason is.
#[test]
fn an_attempt_is_not_told_why_an_earlier_one_was_refused() {
    let holder = worker_id(&World::key(3).peer_id());
    let reasons = [
        Refusal::Recovering,
        Refusal::Behind { version: 0 },
        Refusal::Behind { version: 9 },
        Refusal::Held { holder },
        Refusal::Stale,
        Refusal::Superseded,
    ];
    let mut told = Vec::new();
    for refusal in reasons {
        let world = World::new(1);
        let group = Group::new(1, &world);
        let failed = world.run(async move {
            for machine in 1..=3 {
                group.start(machine).await;
            }
            group.whole().await;
            let hold = group.worker(1).unwrap().hold("lead").unwrap();
            hold.acquire().await.unwrap();
            hold.release().await.unwrap();

            // Every voter is slow to store its grant, so the next attempt
            // ends unanswered.
            group.world.slow_disks(Duration::from_secs(1_000_000));
            let late = group.clone();
            group.world.spawn(async move {
                loop {
                    late.refuse_first_round(refusal);
                    late.world.sleep(millis(50)).await;
                }
            });
            hold.try_acquire().await
        });
        told.push((refusal, failed));
    }
    let silent = |&(r, _): &(Refusal, _)| (r, Err(HoldError::NoMajority));
    let expected: Vec<(Refusal, Result<Token, HoldError>)> = told.iter().map(silent).collect();
    assert_eq!(told, expected);
}

impl Group {
    /// Worker 2 sends worker 1 a refusal of the first round of its
    /// candidate, as a voter whose answer was held up.
    fn refuse_first_round(&self, refusal: Refusal) {
        let [one, two] = [1, 2].map(|m| self.worker(m).unwrap());
        let reply = HoldReply::Refused {
            round: RoundId {
                // It has started once.
                incarnation: 1,
                seq: 1,
            },
            refusal,
            highest: Token::default(),
        };
        let instance = Instance::new(SERVICE, "lead", "group", None);
        let key = World::key(2);
        let signed = SignedReply::sign(reply, one.id(), &instance, 0, &PeerSigner(&key));
        let frame = HoldFrame {
            name: "lead".into(),
            key: None,
            message: HoldMessage::Reply {
                reply: reply_to_wire(signed.reply),
                seal: HoldSeal {
                    key: signed.key.to_vec(),
                    trust: signed.trust,
                    signature: signed.signature.to_vec(),
                },
            },
        };
        two.mesh().send_hold(one.id(), frame);
    }
}
