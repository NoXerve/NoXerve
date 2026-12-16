//! Package signature files and revocation lists (protocol sections 8.7 to
//! 8.9): bytes from wherever a host got them. Reading and checking must not
//! panic, and what reads back writes the same bytes.
#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use noxerve_pkg::signing::{
    PackageTrust, Revocations, Signature, SignedRevocations, SigningKey, from_hex,
};

/// The RFC 8032 test keys 1 and 2, as in spec/vectors/signing.json: the
/// publisher and the revocation key, so that the seeds reach every step.
static TRUST: LazyLock<PackageTrust> = LazyLock::new(|| {
    let key = |hex| from_hex(hex).expect("a public key");
    PackageTrust::new(
        [key(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )],
        [key(
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        )],
    )
});

/// A host's newest list: epoch 2, signed by the revocation key.
static NEWEST: LazyLock<SignedRevocations> = LazyLock::new(|| {
    let seed = from_hex("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
        .expect("a seed");
    Revocations::new(2).sign(&SigningKey::from_seed(&seed))
});

fuzz_target!(|data: &[u8]| {
    if let Ok(list) = SignedRevocations::from_bytes(data) {
        assert_eq!(list.to_bytes(), data);
        let _ = list.verifies();
    }
    let _ = TRUST.accept(None, data);
    let _ = TRUST.accept(Some(&NEWEST), data);

    if let Ok(signature) = Signature::from_bytes(data) {
        assert_eq!(&signature.to_bytes()[..], data);
        let _ = TRUST.check(Some(&NEWEST.list), &signature.digest, Some(data));
        let _ = Signature::check(data, &signature.digest);
    }
    let _ = TRUST.check(None, &[0; 32], Some(data));
});
