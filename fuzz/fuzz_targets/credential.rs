//! Caller credentials (protocol section 14): any bytes a caller presents.
//! Parsing and the check must not panic, whatever the request, and bytes
//! that do not parse as a credential are never allowed.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_credential::{
    Action, CallHint, Checker, Credential, Policy, Refusal, Request, Rule, Target, TrustSet,
};

/// The issuer keys of `spec/vectors/credentials.json`, which signed the
/// seed corpus.
const ISSUERS: [&str; 2] = [
    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
    "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
];

/// The time of the checks in the vectors.
const NOW: u64 = 1_800_000_000;

fn key(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

fn checker() -> Checker {
    let t = |s: &str| Target::parse(s).unwrap();
    Checker::new(
        TrustSet::new(ISSUERS.map(key)),
        Policy::new(vec![
            Rule::group("ops", Action::Call, t("org.x.*")),
            Rule::group("staff", Action::Read, t("*")),
            Rule::subject("alice", Action::Manage, t("org.x.kv")),
            Rule::subject("bob", Action::Call, t("*")),
            Rule::group("workers", Action::Admit, t("*")),
        ]),
    )
}

fuzz_target!(|data: &[u8]| {
    let Some((&which, credential)) = data.split_first() else {
        return;
    };
    let request = match which % 6 {
        0 => Request::call("org.x.kv", "store.get", CallHint::ReadOnly),
        1 => Request::call("org.x.kv", "store.put", CallHint::Idempotent),
        2 => Request::manage("org.x.kv"),
        3 => Request::grant("org.x.kv", Some("store.get")),
        4 => Request::admit("org.x.kv").with_peer([which; 32]),
        _ => Request::call("org.y.files", "files.delete", CallHint::Destructive),
    };
    let now = NOW + u64::from(which / 6) * 3_600;
    let checked = checker().check(credential, &request, now);
    match Credential::from_bytes(credential) {
        Err(_) => assert!(
            matches!(checked, Err(Refusal::Malformed | Refusal::TooLarge)),
            "unparsable bytes were checked as {checked:?}"
        ),
        Ok(parsed) => {
            let _ = (parsed.id(), parsed.chain(), parsed.key_id());
            for i in 0..parsed.blocks() {
                let _ = parsed.block_source(i);
            }
        }
    }
});
