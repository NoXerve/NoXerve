use std::collections::BTreeMap;

use noxerve_net::PeerId;

use super::*;
use crate::wire::{Hello, VERSION};
use crate::worker::{Asked, Presented, Role};

const SECRET: &[u8] = b"sixteen bytes or more";

#[test]
fn a_short_secret_is_refused() {
    assert_eq!(
        SharedSecret::new(vec![1; MIN_SECRET - 1]).err(),
        Some(ShortSecret)
    );
    assert!(SharedSecret::new(vec![1; MIN_SECRET]).is_ok());
}

/// A proof depends on the secret, the connection, the prover's side and
/// its peer ID, so it proves nothing on another connection or for the
/// other side, even under the same peer key.
#[test]
fn a_proof_is_bound_to_its_connection_and_its_prover() {
    let secret = SharedSecret::new(SECRET).unwrap();
    let (a, b) = (PeerId([1; 32]), PeerId([2; 32]));
    let proof = secret.proof(&[3; 32], Side::Opened, &a);
    assert_ne!(secret.proof(&[4; 32], Side::Opened, &a), proof);
    assert_ne!(secret.proof(&[3; 32], Side::Accepted, &a), proof);
    assert_ne!(secret.proof(&[3; 32], Side::Opened, &b), proof);
    let other = SharedSecret::new(b"another secret of the same length".to_vec()).unwrap();
    assert_ne!(other.proof(&[3; 32], Side::Opened, &a), proof);
    assert!(!proof.windows(SECRET.len()).any(|w| w == SECRET));
}

/// `Debug` shows neither the secret nor a credential or proof.
#[test]
fn debug_shows_no_secret_credential_or_proof() {
    let secret = SharedSecret::new(SECRET).unwrap();
    assert_eq!(format!("{secret:?}"), "SharedSecret(..)");
    let hello = Hello {
        version: VERSION,
        service: None,
        digest: None,
        listen: None,
        incarnation: None,
        credential: b"credential bytes".to_vec(),
        proof: vec![0xab; 32],
        detail: BTreeMap::new(),
        asks: None,
    };
    let shown = format!("{hello:?}");
    assert!(!shown.contains("99") && !shown.contains("171"), "{shown}");
    assert!(
        shown.contains("<16 bytes>") && shown.contains("<32 bytes>"),
        "{shown}"
    );
    let presented = Presented {
        peer: PeerId([1; 32]),
        worker: 1,
        role: &Role::Client,
        asked: Asked::Caller,
        credential: b"credential bytes",
        admission: None,
        shared_secret: Some(true),
        detail: &BTreeMap::new(),
        local: None,
    };
    let shown = format!("{presented:?}");
    assert!(
        shown.contains("<16 bytes>") && !shown.contains("99"),
        "{shown}"
    );
}

mod toward;
