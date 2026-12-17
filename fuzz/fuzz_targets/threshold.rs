//! Threshold keys (protocol section 8.10): key records, key shares, the
//! values of distributed key generation and of the signing rounds, and
//! unsigned credentials and revocation lists, as bytes from other key
//! holders, a coordinator or a file. Reading must not panic, what reads
//! back writes the same bytes, and aggregating never yields a signature
//! that does not verify.
#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use noxerve_credential::UnsignedCredential;
use noxerve_credential::threshold::{
    self, Commitment, DkgRound1, DkgRound2, DkgSecret, KeyRecord, KeyShare, Nonces, SignatureShare,
    SigningRequest,
};
use noxerve_pkg::signing::{Revocations, Signable};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

/// The dealt 2-of-3 key of spec/vectors/threshold.json.
static RECORD: LazyLock<KeyRecord> = LazyLock::new(|| {
    KeyRecord::from_bytes(&unhex(concat!(
        "4e584b3100020003dceffbfe328e15fee7801994906ff16c67c86f9c68b5d223",
        "6aded530dfc8fe37745079c41870b262cb842a96a41978771e2a973ac98d9c5c",
        "f61ef161d0c57a11057cfaa88b7ec4e7bf1b6c2c3bf0d6dc7bfec42b9f754958",
        "cb403cd726dee2b5deb45a4b6a4d36cf511630c1d6bbb3c6c0d32d0dab0a037d",
        "18e50261e7ebfdc2"
    )))
    .expect("a valid record")
});

/// Holder 1's share of it.
static SHARE: LazyLock<KeyShare> = LazyLock::new(|| {
    KeyShare::from_bytes(&unhex(concat!(
        "4e584831000100020003dceffbfe328e15fee7801994906ff16c67c86f9c68b5",
        "d2236aded530dfc8fe37e4085396819bc1b6c85ddbdffdaaf08b127aec368dbb",
        "0a8dce7ed6a94af07f01"
    )))
    .expect("a valid share")
});

/// The request of its package signing, by holders 1 and 3, and holder 3's
/// signature share.
static REQUEST: LazyLock<(SigningRequest, SignatureShare)> = LazyLock::new(|| {
    let request = SigningRequest::from_bytes(&unhex(concat!(
        "4e585131dceffbfe328e15fee7801994906ff16c67c86f9c68b5d2236aded530",
        "dfc8fe3700020001200c54b77fd36efadba02cab4c2db4a1134403272d61bd0d",
        "39c4179989be112a4cc935ef4107c02a945f36c87e8b60cb2aa661a884dc31c5",
        "3cd998644691b06200033ca587761a95b744f6d1413ba69158005e00eda100d5",
        "2f8185c8c39bb6c487cf9a56b514b8bbb7518ba74eb4e02c36c0f3596fa9926f",
        "0c2539d3780b6f70ecb00000003d6e6f7865727665207061636b616765207631",
        "3a207369676e61747572655c9a57979314a0889c77141097262ea93796ac15b7",
        "b7a17aaa8e93d218e3ba3f"
    )))
    .expect("a valid request");
    let share = SignatureShare::from_bytes(&unhex(concat!(
        "4e585a310003dceffbfe328e15fee7801994906ff16c67c86f9c68b5d2236ade",
        "d530dfc8fe371c1ce6fa66947a75c38ce2750bce24486d31f2cb17a4797d3011",
        "21ab7a5ef904"
    )))
    .expect("a valid share");
    (request, share)
});

fuzz_target!(|data: &[u8]| {
    if let Ok(record) = KeyRecord::from_bytes(data) {
        assert_eq!(record.to_bytes(), data);
    }
    if let Ok(share) = KeyShare::from_bytes(data) {
        assert_eq!(&share.to_bytes()[..], data);
        let _ = share.check(&RECORD);
    }
    if let Ok(nonces) = Nonces::from_bytes(data) {
        assert_eq!(&nonces.to_bytes()[..], data);
        let _ = nonces.commitment();
        let _ = threshold::sign_share(&SHARE, nonces, &REQUEST.0);
    }
    if let Ok(commitment) = Commitment::from_bytes(data) {
        assert_eq!(&commitment.to_bytes()[..], data);
    }
    if let Ok(request) = SigningRequest::from_bytes(data) {
        assert_eq!(request.to_bytes(), data);
        let _ = threshold::aggregate(&RECORD, &request, &[REQUEST.1]);
    }
    if let Ok(share) = SignatureShare::from_bytes(data) {
        assert_eq!(&share.to_bytes()[..], data);
        if let Ok(signature) = threshold::aggregate(&RECORD, &REQUEST.0, &[share, REQUEST.1]) {
            assert!(noxerve_credential::verify_signature(
                &RECORD.key(),
                REQUEST.0.message(),
                &signature
            ));
        }
    }
    if let Ok(round) = DkgRound1::from_bytes(data) {
        assert_eq!(round.to_bytes(), data);
    }
    if let Ok(round) = DkgRound2::from_bytes(data) {
        assert_eq!(&round.to_bytes()[..], data);
    }
    if let Ok(state) = DkgSecret::from_bytes(data) {
        assert_eq!(&state.to_bytes()[..], data);
    }
    if let Ok(unsigned) = UnsignedCredential::from_bytes(data) {
        assert_eq!(unsigned.to_bytes(), data);
        let _ = UnsignedCredential::describe_message(unsigned.message());
    }
    let _ = UnsignedCredential::describe_message(data);
    let _ = Signable::from_message(data);
    if let Ok((list, signer)) = Revocations::from_unsigned(data) {
        assert_eq!(list.unsigned(&signer), data);
    }
});
