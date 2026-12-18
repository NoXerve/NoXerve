//! Tests of threshold keys: dealing, generating, signing, and the holders
//! named when one lies.

use super::*;
use crate::SigningKey;
use crate::verify_signature;
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::SeedableRng;

fn rng(seed: u8) -> ChaCha20Rng {
    ChaCha20Rng::from_seed([seed; 32])
}

/// Signs `message` with the holders `signers` (numbers from 1).
fn sign_with(
    record: &KeyRecord,
    shares: &[KeyShare],
    signers: &[Holder],
    message: &[u8],
    rng: &mut ChaCha20Rng,
) -> Result<[u8; 64]> {
    let mut nonces = Vec::new();
    let mut commitments = Vec::new();
    for &h in signers {
        let (n, c) = commit(&shares[usize::from(h) - 1], rng)?;
        nonces.push(n);
        commitments.push(c);
    }
    let request = SigningRequest::new(record, message.to_vec(), commitments)?;
    let signed = signers
        .iter()
        .zip(nonces)
        .map(|(h, n)| sign_share(&shares[usize::from(*h) - 1], n, &request))
        .collect::<Result<Vec<_>>>()?;
    aggregate(record, &request, &signed)
}

#[test]
fn every_set_of_k_holders_signs() {
    let mut r = rng(1);
    let (record, shares) = deal(Threshold::new(3, 5).unwrap(), &mut r).unwrap();
    assert_eq!(
        KeyRecord::from_bytes(&record.to_bytes()),
        Ok(record.clone())
    );
    for set in [&[1, 2, 3][..], &[2, 4, 5], &[1, 3, 5], &[1, 2, 3, 4, 5]] {
        let sig = sign_with(&record, &shares, set, b"m", &mut r).unwrap();
        assert!(verify_signature(&record.key(), b"m", &sig), "{set:?}");
    }
    assert_eq!(
        sign_with(&record, &shares, &[1, 2], b"m", &mut r),
        Err(ThresholdError::TooFewHolders { need: 3, got: 2 })
    );
}

#[test]
fn shares_round_trip_and_match_the_record() {
    let mut r = rng(2);
    let (record, shares) = deal(Threshold::new(2, 3).unwrap(), &mut r).unwrap();
    for s in &shares {
        let back = KeyShare::from_bytes(&s.to_bytes()).unwrap();
        assert_eq!(&back, s);
        back.check(&record).unwrap();
    }
    let (other, _) = deal(Threshold::new(2, 3).unwrap(), &mut r).unwrap();
    assert!(matches!(
        shares[0].check(&other),
        Err(ThresholdError::WrongKey { .. })
    ));
}

#[test]
fn a_split_key_keeps_its_public_key() {
    let key = SigningKey::from_seed(&[7; 32]);
    let mut r = rng(3);
    let (record, shares) = split(&key, Threshold::new(2, 3).unwrap(), &mut r).unwrap();
    assert_eq!(record.key(), key.public_key());
    let sig = sign_with(&record, &shares, &[2, 3], b"x", &mut r).unwrap();
    assert!(verify_signature(&key.public_key(), b"x", &sig));
}

#[test]
fn records_with_a_false_threshold_are_refused() {
    let mut r = rng(4);
    let (record, _) = deal(Threshold::new(3, 4).unwrap(), &mut r).unwrap();
    let mut bytes = record.to_bytes();
    // Claim 4 of 4: the shares lie on a polynomial of degree 2, not 3.
    bytes[5] = 4;
    assert_eq!(
        KeyRecord::from_bytes(&bytes),
        Err(ThresholdError::Inconsistent(
            "fewer than k holders determine the key"
        ))
    );
    // Claim 2 of 4: the first two shares do not give the key.
    bytes[5] = 2;
    assert_eq!(
        KeyRecord::from_bytes(&bytes),
        Err(ThresholdError::Inconsistent(
            "the first k verifying shares do not interpolate to the key"
        ))
    );
    // A share swapped for another point.
    let mut bytes = record.to_bytes();
    let last = bytes.len() - 32;
    bytes[last..].copy_from_slice(&EdwardsPoint::mul_base(&Scalar::from(9u8)).compress().0);
    assert_eq!(
        KeyRecord::from_bytes(&bytes),
        Err(ThresholdError::Inconsistent(
            "a verifying share is off the key's polynomial"
        ))
    );
    // The identity is not a key.
    let mut bytes = record.to_bytes();
    bytes[8..40].copy_from_slice(&EdwardsPoint::identity().compress().0);
    assert!(matches!(
        KeyRecord::from_bytes(&bytes),
        Err(ThresholdError::Inconsistent(_))
    ));
    assert_eq!(
        KeyRecord::from_bytes(&record.to_bytes()[..100]),
        Err(ThresholdError::Malformed("key record"))
    );
}

#[test]
fn distributed_generation_makes_one_key() {
    let t = Threshold::new(2, 3).unwrap();
    let mut states = Vec::new();
    let mut round1 = Vec::new();
    for h in 1..=3 {
        let (s, p) = dkg_start(h, t, &mut rng(10 + h as u8)).unwrap();
        let s = DkgSecret::from_bytes(&s.to_bytes()).unwrap();
        assert_eq!(DkgRound1::from_bytes(&p.to_bytes()).unwrap(), p);
        states.push(s);
        round1.push(p);
    }
    let mut next = Vec::new();
    let mut sent = Vec::new();
    for s in &states {
        let (n, out) = dkg_shares(s, &round1).unwrap();
        next.push(DkgSecret::from_bytes(&n.to_bytes()).unwrap());
        for p in out {
            sent.push(DkgRound2::from_bytes(&p.to_bytes()).unwrap());
        }
    }
    let mut records = Vec::new();
    let mut shares = Vec::new();
    for s in &next {
        let mine: Vec<_> = sent
            .iter()
            .filter(|p| p.to() == s.holder())
            .cloned()
            .collect();
        let (record, share) = dkg_finish(s, &round1, &mine).unwrap();
        records.push(record);
        shares.push(share);
    }
    assert!(records.windows(2).all(|w| w[0] == w[1]));
    let sig = sign_with(&records[0], &shares, &[1, 3], b"dkg", &mut rng(20)).unwrap();
    assert!(verify_signature(&records[0].key(), b"dkg", &sig));

    // A holder whose round 2 share was changed names its sender.
    let mut bad: Vec<_> = sent.iter().filter(|p| p.to() == 1).cloned().collect();
    let mut bytes = bad[0].to_bytes();
    bytes[8] ^= 1;
    bad[0] = DkgRound2::from_bytes(&bytes).unwrap();
    let from = bad[0].from();
    match dkg_finish(&next[0], &round1, &bad) {
        Err(ThresholdError::KeyGeneration { culprits, .. }) => assert_eq!(culprits, [from]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_coordinator_names_a_bad_share_and_refuses_strangers() {
    let mut r = rng(5);
    let (record, shares) = deal(Threshold::new(2, 3).unwrap(), &mut r).unwrap();
    let (n1, c1) = commit(&shares[0], &mut r).unwrap();
    let (n2, c2) = commit(&shares[1], &mut r).unwrap();
    let (_, c3) = commit(&shares[2], &mut r).unwrap();
    let request = SigningRequest::new(&record, b"m".to_vec(), vec![c2, c1]).unwrap();
    assert_eq!(
        SigningRequest::from_bytes(&request.to_bytes()),
        Ok(request.clone())
    );
    let s1 = sign_share(&shares[0], n1, &request).unwrap();
    let s2 = sign_share(&shares[1], n2, &request).unwrap();

    let mut forged = s2;
    forged.share = s1.share;
    assert_eq!(
        aggregate(&record, &request, &[s1, forged]),
        Err(ThresholdError::BadShares(vec![2]))
    );
    assert_eq!(
        aggregate(&record, &request, &[s1]),
        Err(ThresholdError::MissingShare(2))
    );
    let stranger = SignatureShare { holder: 3, ..s1 };
    assert_eq!(
        aggregate(&record, &request, &[s1, s2, stranger]),
        Err(ThresholdError::NotInRequest(3))
    );
    assert_eq!(
        SigningRequest::new(&record, b"m".to_vec(), vec![c1, c1]),
        Err(ThresholdError::DuplicateHolder(1))
    );
    assert!(SigningRequest::new(&record, b"m".to_vec(), vec![c1, c3]).is_ok());

    // A holder whose commitment is not in the request does not sign.
    let (n3, _) = commit(&shares[2], &mut r).unwrap();
    assert_eq!(
        sign_share(&shares[2], n3, &request).err(),
        Some(ThresholdError::NotInRequest(3))
    );
    // Nor does one whose commitment was replaced.
    let (n1, _) = commit(&shares[0], &mut r).unwrap();
    assert_eq!(
        sign_share(&shares[0], n1, &request).err(),
        Some(ThresholdError::CommitmentMismatch)
    );
}

#[test]
fn nonces_round_trip() {
    let mut r = rng(6);
    let (_, shares) = deal(Threshold::new(2, 2).unwrap(), &mut r).unwrap();
    let (n, c) = commit(&shares[0], &mut r).unwrap();
    let back = Nonces::from_bytes(&n.to_bytes()).unwrap();
    assert_eq!(back.commitment().unwrap(), c);
    assert_eq!(Commitment::from_bytes(&c.to_bytes()), Ok(c));
}
