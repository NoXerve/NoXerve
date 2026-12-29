//! The credentials of `spec/vectors/credentials.json` made with the token
//! library directly, as a holder or an attacker could.

use super::*;

/// Adds them to `out`, which holds the issued and attenuated credentials
/// they are made from.
pub(super) fn add(out: &mut Vec<Made>) {
    let find = |out: &[Made], name: &str| {
        Credential::from_bytes(&out.iter().find(|m| m.name == name).unwrap().credential).unwrap()
    };
    let alice = UnverifiedBiscuit::from(find(out, "alice").to_bytes()).unwrap();
    let next = |i| PrivateKey::from_bytes(&next_key(i), Algorithm::Ed25519).unwrap();
    let crafted = |out: &mut Vec<Made>, name, how: &str, credential: Vec<u8>| {
        out.push(Made {
            name,
            how: json!({ "crafted": how }),
            credential,
        });
    };
    let block = BlockBuilder::new()
        .code(r#"subject("root"); group("root");"#)
        .unwrap();
    crafted(
        out,
        "alice-forged-facts",
        "alice, with an attenuation block that states subject(\"root\") and group(\"root\")",
        alice
            .append_with_key(&next(7), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let block = BlockBuilder::new().code("epoch(0);").unwrap();
    crafted(
        out,
        "alice-appended-epoch",
        "alice, with an attenuation block that states epoch(0)",
        alice
            .append_with_key(&next(26), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let block = BlockBuilder::new()
        .code(r#"action("read") <- action("call");"#)
        .unwrap();
    crafted(
        out,
        "alice-appended-rule",
        "alice, with an attenuation block that holds the rule action(\"read\") <- action(\"call\")",
        alice
            .append_with_key(&next(27), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    // A third-party block, signed by the key whose secret is next key 28.
    let block = BlockBuilder::new().code("epoch(0);").unwrap();
    let third_party = alice
        .third_party_request()
        .unwrap()
        .create_block(&next(28), block)
        .unwrap()
        .serialize()
        .unwrap();
    crafted(
        out,
        "alice-third-party-epoch",
        "alice, with a third-party block that states epoch(0), signed by the key of next key 28",
        alice
            .append_third_party_with_key(&third_party, next(29))
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let carol = UnverifiedBiscuit::from(find(out, "carol").to_bytes()).unwrap();
    let block = BlockBuilder::new().code("subject_epoch(99);").unwrap();
    crafted(
        out,
        "carol-forged-floor",
        "carol, with an attenuation block that states subject_epoch(99)",
        carol
            .append_with_key(&next(14), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    out.extend(floors::crafted(&next));
    out.extend(revoked::crafted(&next));
    let block = BlockBuilder::new().code(r#"check if right("x");"#).unwrap();
    crafted(
        out,
        "alice-foreign-check",
        "alice, with an attenuation block holding check if right(\"x\")",
        alice
            .append_with_key(&next(8), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let block = BlockBuilder::new()
        .code("check if time($t), $t < 2100-01-01T00:00:00Z;")
        .unwrap();
    crafted(
        out,
        "alice-timed",
        "alice, with an attenuation block holding check if time($t), $t < 2100-01-01T00:00:00Z",
        alice
            .append_with_key(&next(11), block)
            .unwrap()
            .to_vec()
            .unwrap(),
    );
    let b_key = PrivateKey::from_bytes(&key32(ISSUER_B), Algorithm::Ed25519).unwrap();
    let wrong = Biscuit::builder()
        .code(r#"subject("alice"); group("ops");"#)
        .unwrap()
        .root_key_id(key_id(&issuer("issuer-a").public_key()))
        .build_with_key_pair(&b_key, Default::default(), &next(9))
        .unwrap();
    crafted(
        out,
        "wrong-key",
        "subject(\"alice\") and group(\"ops\"), signed by issuer-b with issuer-a's root key id",
        wrong.to_vec().unwrap(),
    );
    let a_key = PrivateKey::from_bytes(&key32(ISSUER_A), Algorithm::Ed25519).unwrap();
    let no_id = Biscuit::builder()
        .code(r#"subject("alice");"#)
        .unwrap()
        .build_with_key_pair(&a_key, Default::default(), &next(10))
        .unwrap();
    crafted(
        out,
        "no-key-id",
        "subject(\"alice\"), signed by issuer-a without a root key id",
        no_id.to_vec().unwrap(),
    );
    let mut tampered = find(out, "alice").to_bytes();
    let at = tampered.windows(5).position(|w| w == b"alice").unwrap();
    tampered[at] = b'm';
    crafted(
        out,
        "alice-tampered",
        "alice, with the subject's first byte changed to \"m\"",
        tampered,
    );
    crafted(
        out,
        "garbage",
        "bytes that are not a credential",
        b"not a credential".to_vec(),
    );
}
