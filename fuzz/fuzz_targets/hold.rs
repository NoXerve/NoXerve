//! Hold certificates (protocol sections 7.5 and 9.5): any bytes a holder,
//! a lessee or a component hands a sink as a certificate. Decoding and the
//! checks must not panic; a certificate that decodes encodes to bytes that
//! decode to the same certificate; and a sink's fence over the voters of
//! `spec/vectors/hold.json` takes no epoch without a quorum of valid votes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_runtime::replication::hold::{Instance, Signer};
use noxerve_runtime::{
    Certificate, Fence, FenceRefusal, VoterSet, certificate_from_cbor, certificate_to_cbor,
};

/// The voters of `spec/vectors/hold.json`: the keys of the seeds 1, 2 and
/// 3, for the hold `scheduler` of `org.example.jobs`.
fn voters() -> VoterSet {
    VoterSet::new(
        Instance::new("org.example.jobs", "scheduler", "group", None),
        [1u8, 2, 3].map(|i| ed25519_dalek::SigningKey::from_bytes(&[i; 32]).key()),
    )
}

fuzz_target!(|data: &[u8]| {
    // The first two bytes, big-endian, split the rest into two
    // certificates.
    let [hi, lo, rest @ ..] = data else {
        return;
    };
    let cut = usize::from(u16::from_be_bytes([*hi, *lo])).min(rest.len());
    let (a, b) = rest.split_at(cut);
    let voters = voters();
    let mut fence: Fence<u8> = Fence::new(voters.clone());
    for (i, bytes) in [a, b].into_iter().enumerate() {
        let Some(c) = certificate_from_cbor(bytes) else {
            continue;
        };
        let again: Certificate = certificate_from_cbor(&certificate_to_cbor(&c))
            .expect("an encoded certificate decodes");
        assert_eq!(again, c);
        let checked = c.verify(&voters, noxerve_runtime::replication::hold::Scheme::ED25519);
        let newest = fence.newest();
        match fence.accept(c.token, &c, i as u8) {
            Ok(()) => {
                // Taken only with a valid certificate, or one the fence
                // already checked for this epoch and holder.
                assert!(checked.is_ok() || newest == Some(c.token));
                assert_eq!(fence.newest(), Some(c.token));
            }
            Err(FenceRefusal::Equivocation(proofs)) => {
                assert!(checked.is_ok());
                // A proof that counts on a certificate of an earlier
                // incarnation holds only with one that checks against the
                // voters.
                let scheme = noxerve_runtime::replication::hold::Scheme::ED25519;
                let certified = |c: &Certificate| c.verify(&voters, scheme).is_ok();
                assert!(proofs.iter().all(|p| p.verify(scheme, certified)));
            }
            Err(_) => assert_eq!(fence.newest(), newest),
        }
    }
});
