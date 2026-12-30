//! Caller credentials (protocol section 14): any bytes a caller presents.
//! Parsing and the check must not panic, whatever the request, bytes that
//! do not parse as a credential are never allowed, and a credential
//! narrowed to some restrictions is allowed no request they refuse.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_credential::{
    Action, CallHint, Checker, Credential, Policy, Refusal, Request, Restrictions, Rule, Target,
    TrustSet,
};

/// The issuer keys of `spec/vectors/credentials.json`, which signed the
/// seed corpus.
const ISSUERS: [&str; 2] = [
    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
    "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
];

/// The revocation epoch of most checks in the vectors.
const EPOCH: u64 = 7;

fn key(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

fn checker(epoch: u64) -> Checker {
    let t = |s: &str| Target::parse(s).unwrap();
    Checker::new(
        TrustSet::new(ISSUERS.map(key)).at_epoch(epoch),
        Policy::new(vec![
            Rule::group("ops", Action::Call, t("org.x.*")),
            Rule::group("staff", Action::Read, t("*")),
            Rule::subject("alice", Action::Manage, t("org.x.kv")),
            Rule::subject("bob", Action::Call, t("*")),
            Rule::group("workers", Action::Admit, t("*")),
            Rule::group("workers", Action::Connect, t("*")),
            Rule::group("staff", Action::Connect, t("org.x.kv")),
        ]),
    )
}

fuzz_target!(|data: &[u8]| {
    let Some((&which, credential)) = data.split_first() else {
        return;
    };
    let request = match which % 7 {
        0 => Request::call("org.x.kv", "store.get", CallHint::ReadOnly),
        1 => Request::call("org.x.kv", "store.put", CallHint::Idempotent),
        2 => Request::manage("org.x.kv"),
        3 => Request::grant("org.x.kv", Some("store.get")),
        4 => Request::admit("org.x.kv").with_peer([which; 32]),
        5 => Request::connect("org.x.kv").with_peer([which; 32]),
        _ => Request::call("org.y.files", "files.delete", CallHint::Destructive),
    };
    let epoch = EPOCH + u64::from(which / 7) % 4;
    let checker = checker(epoch);
    let checked = checker.check(credential, &request);
    // Verifying once and authorizing per request is the same check.
    let split = checker
        .verify(credential)
        .and_then(|v| checker.authorize(&v, &request))
        .and_then(|a| {
            if checker.permits(&a, &request) {
                Ok(a)
            } else {
                Err(Refusal::NotPermitted)
            }
        });
    assert_eq!(checked, split);
    match Credential::from_bytes(credential) {
        Err(_) => assert!(
            matches!(checked, Err(Refusal::Malformed | Refusal::TooLarge)),
            "unparsable bytes were checked as {checked:?}"
        ),
        Ok(parsed) => {
            let _ = (parsed.id(), parsed.chain(), parsed.key_id());
            for i in 0..parsed.blocks() {
                let _ = (parsed.block_source(i), parsed.block_features(i));
            }
            // Those of `alice-read` in the vectors.
            let reader = Restrictions::none().epoch(EPOCH).read_only();
            if parsed.narrowed_to(&reader) {
                assert!(
                    checked.is_err() || reader.permits(&request, epoch),
                    "a credential narrowed to read-only calls was allowed {request:?}"
                );
            }
        }
    }
});
