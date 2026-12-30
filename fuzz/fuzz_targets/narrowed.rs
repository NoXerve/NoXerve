//! Credentials narrowed to some restrictions (protocol section 14), built
//! from structured input: arbitrary restrictions, a valid credential
//! attenuated with them, and arbitrary blocks signed and appended before
//! and after that one, some of them near copies of it. Whenever a
//! credential is narrowed to some restrictions and the check allows a
//! request, those restrictions permit the request. Random bytes cannot
//! sign a new block, so the `credential` target reaches this only through
//! its seeds.
//!
//! Every choice is drawn from small pools, with at most a few blocks of a
//! few statements each, so that each input is small and quick.
#![no_main]

use std::sync::OnceLock;

use biscuit_auth::builder::{Algorithm, BlockBuilder, Scope};
use biscuit_auth::{PrivateKey, UnverifiedBiscuit};
use libfuzzer_sys::arbitrary::{self, Unstructured};
use libfuzzer_sys::fuzz_target;
use noxerve_credential::{
    Action, CallHint, Checker, Claims, Credential, IssuerKey, MAX_BLOCKS, MAX_CREDENTIAL_SIZE,
    Policy, Request, Restrictions, Rule, Target, TrustSet,
};

const SERVICES: [&str; 3] = ["org.x.kv", "org.x.files", "org.y"];
const FUNCTIONS: [&str; 3] = ["store.get", "store.put", "files.delete"];
const TARGETS: [&str; 7] = [
    "*",
    "org.x.*",
    "org.x.kv",
    "org.x.kv.*",
    "org.x.kv.store.get",
    "org.y",
    "org.y.*",
];
const PEERS: [[u8; 32]; 3] = [[1; 32], [2; 32], [3; 32]];
/// The epochs that restrictions name. The trust set is at one of the
/// first five, and the credential is issued at the fifth.
const EPOCHS: [u64; 6] = [5, 6, 7, 8, 9, u64::MAX];
const ISSUED_EPOCH: u64 = 9;
/// Blocks besides the issued one and the narrowing one.
const MAX_EXTRA_BLOCKS: usize = 4;
const MAX_STATEMENTS: usize = 4;
/// What blocks may state or read: the request's predicates, the issued
/// block's, and one of neither.
const PREDICATES: [&str; 10] = [
    "action", "service", "name", "hint", "peer", "epoch", "floor", "subject", "group", "x",
];
const SCOPES: [&str; 3] = ["", " trusting previous", " trusting authority"];
const CHECK_KINDS: [&str; 3] = ["check if", "check all", "reject if"];

/// The issuer's public key, and the bytes of the credential it issued.
fn issued() -> &'static ([u8; 32], Vec<u8>) {
    static ISSUED: OnceLock<([u8; 32], Vec<u8>)> = OnceLock::new();
    ISSUED.get_or_init(|| {
        let issuer = IssuerKey::from_seed(&[7; 32]);
        let claims = Claims::new("alice", ISSUED_EPOCH).groups(["ops"]);
        let credential = Credential::issue_with_next_key(&issuer, &claims, &[8; 32])
            .expect("the claims are valid");
        (issuer.public_key(), credential.to_bytes())
    })
}

/// A checker whose policy allows its subject everything, so that only the
/// credential's blocks refuse a request.
fn checker(issuer: [u8; 32], epoch: u64) -> Checker {
    Checker::new(
        TrustSet::new([issuer]).at_epoch(epoch),
        Policy::new(
            Action::ALL
                .into_iter()
                .map(|a| Rule::subject("alice", a, Target::any()))
                .collect(),
        ),
    )
}

fn subset<T: Clone>(u: &mut Unstructured, pool: &[T]) -> arbitrary::Result<Vec<T>> {
    let mask: u8 = u.arbitrary()?;
    Ok(pool
        .iter()
        .enumerate()
        .filter(|(i, _)| mask >> i & 1 == 1)
        .map(|(_, x)| x.clone())
        .collect())
}

fn targets(u: &mut Unstructured) -> arbitrary::Result<Vec<Target>> {
    Ok(subset(u, &TARGETS)?
        .into_iter()
        .map(|t| Target::parse(t).expect("a valid pattern"))
        .collect())
}

fn restrictions(u: &mut Unstructured) -> arbitrary::Result<Restrictions> {
    let mut r = Restrictions::none();
    if u.arbitrary()? {
        r = r.epoch(*u.choose(&EPOCHS)?);
    }
    if u.arbitrary()? {
        r = r.peers(subset(u, &PEERS)?);
    }
    if u.arbitrary()? {
        r = r.actions(subset(u, &Action::ALL)?);
    }
    if u.arbitrary()? {
        r = r.targets(targets(u)?);
    }
    for _ in 0..u.int_in_range(0..=2u8)? {
        r = r.grant(*u.choose(&Action::ALL)?, targets(u)?);
    }
    if u.arbitrary()? {
        r = r.hints(subset(u, &CallHint::ALL)?);
    }
    Ok(r)
}

fn request(u: &mut Unstructured) -> arbitrary::Result<Request> {
    let service = *u.choose(&SERVICES)?;
    let function = *u.choose(&FUNCTIONS)?;
    let mut request = match u.int_in_range(0..=4u8)? {
        0 => Request::call(service, function, *u.choose(&CallHint::ALL)?),
        1 => Request::manage(service),
        2 => Request::grant(service, u.arbitrary::<bool>()?.then_some(function)),
        3 => Request::admit(service),
        _ => Request::connect(service),
    };
    if u.arbitrary()? {
        request = request.with_peer(*u.choose(&PEERS)?);
    }
    Ok(request)
}

fn term(u: &mut Unstructured) -> arbitrary::Result<String> {
    Ok(match u.int_in_range(0..=6u8)? {
        0 => format!("{:?}", u.choose(&Action::ALL)?.as_str()),
        1 => format!("{:?}", u.choose(&SERVICES)?),
        2 => format!("\"{}.{}\"", u.choose(&SERVICES)?, u.choose(&FUNCTIONS)?),
        3 => format!("{:?}", u.choose(&CallHint::ALL)?.as_str()),
        4 => {
            let peer = u.choose(&PEERS)?;
            format!(
                "hex:{}",
                peer.iter().map(|b| format!("{b:02x}")).collect::<String>()
            )
        }
        5 => u.choose(&EPOCHS)?.min(&(i64::MAX as u64)).to_string(),
        _ => "$v".to_owned(),
    })
}

fn atom(u: &mut Unstructured) -> arbitrary::Result<String> {
    Ok(match u.int_in_range(0..=4u8)? {
        0 | 1 => format!("{}({})", u.choose(&PREDICATES)?, term(u)?),
        2 => format!("$v == {}", term(u)?),
        3 => format!("$v.starts_with(\"{}.\")", u.choose(&SERVICES)?),
        _ => u.choose(&["true", "false"])?.to_string(),
    })
}

fn body(u: &mut Unstructured) -> arbitrary::Result<String> {
    let mut atoms = vec![atom(u)?];
    for _ in 0..u.int_in_range(0..=2u8)? {
        atoms.push(atom(u)?);
    }
    Ok(atoms.join(", "))
}

/// One Datalog statement: a fact, a rule or a check, which may not parse.
fn statement(u: &mut Unstructured) -> arbitrary::Result<String> {
    Ok(match u.int_in_range(0..=2u8)? {
        0 => format!("{}({})", u.choose(&PREDICATES)?, term(u)?),
        1 => format!(
            "{}($v) <- {}{}",
            u.choose(&PREDICATES)?,
            body(u)?,
            u.choose(&SCOPES)?
        ),
        _ => {
            let mut alternatives = vec![body(u)?];
            if u.arbitrary()? {
                alternatives.push(body(u)?);
            }
            format!(
                "{} {}{}",
                u.choose(&CHECK_KINDS)?,
                alternatives.join(" or "),
                u.choose(&SCOPES)?
            )
        }
    })
}

/// A block to append: arbitrary statements, or a near copy of the
/// narrowing block, whose statements are `template`. `None` if its
/// Datalog does not parse.
fn block(u: &mut Unstructured, template: &[String]) -> arbitrary::Result<Option<BlockBuilder>> {
    let mut lines = Vec::new();
    if u.arbitrary()? {
        lines.extend_from_slice(template);
        match u.int_in_range(0..=4u8)? {
            0 => {}
            1 => {
                let at = u.int_in_range(0..=lines.len())?;
                lines.insert(at, statement(u)?);
            }
            _ if lines.is_empty() => {}
            2 => {
                lines.remove(u.choose_index(lines.len())?);
            }
            3 => {
                let at = u.choose_index(lines.len())?;
                lines[at].push_str(u.choose(&SCOPES[1..])?);
            }
            _ => {
                let at = u.choose_index(lines.len())?;
                lines[at] = lines[at].replacen("check if", u.choose(&CHECK_KINDS[1..])?, 1);
            }
        }
    } else {
        for _ in 0..u.int_in_range(1..=MAX_STATEMENTS)? {
            lines.push(statement(u)?);
        }
    }
    let source: String = lines.iter().map(|l| format!("{l};\n")).collect();
    let Ok(mut builder) = BlockBuilder::new().code(source) else {
        return Ok(None);
    };
    match u.int_in_range(0..=2u8)? {
        0 => {}
        1 => builder = builder.scope(Scope::Previous),
        _ => builder = builder.scope(Scope::Authority),
    }
    Ok(Some(builder))
}

/// `credential` with `builder` appended, its next key from `key`.
fn append(credential: &Credential, builder: BlockBuilder, key: u8) -> Option<Credential> {
    let token: UnverifiedBiscuit = UnverifiedBiscuit::from(credential.to_bytes()).ok()?;
    let next = PrivateKey::from_bytes(&[key; 32], Algorithm::Ed25519).ok()?;
    let token = token.append_with_key(&next, builder).ok()?;
    Credential::from_bytes(&token.to_vec().ok()?).ok()
}

fn run(u: &mut Unstructured) -> arbitrary::Result<()> {
    let (issuer, issued) = issued();
    let issued = Credential::from_bytes(issued).expect("the issued credential parses");
    let narrowing = restrictions(u)?;
    let request = request(u)?;
    let epoch = *u.choose(&EPOCHS[..5])?;

    // The block that attenuation writes, as text, for near copies of it.
    let Ok(alone) = issued.attenuate_with_next_key(&narrowing, &[0xee; 32]) else {
        return Ok(());
    };
    let template: Vec<String> = alone
        .block_source(1)
        .unwrap_or_default()
        .split(";\n")
        .map(|s| s.trim().trim_end_matches(';'))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();

    // Blocks before the narrowing one and after it. Each is an attenuation
    // with other restrictions or an arbitrary block, and the narrowing
    // block itself may be left out.
    let before = u.int_in_range(0..=MAX_EXTRA_BLOCKS)?;
    let after = u.int_in_range(0..=MAX_EXTRA_BLOCKS - before)?;
    let narrowed = !u.arbitrary::<bool>()?;
    let mut all = vec![narrowing.clone()];
    let mut credential = issued;
    for (i, key) in (0..=before + after).zip(1u8..) {
        if i == before {
            if narrowed {
                let Ok(c) = credential.attenuate_with_next_key(&narrowing, &[key; 32]) else {
                    return Ok(());
                };
                credential = c;
            }
        } else if u.ratio(1, 4)? {
            let other = restrictions(u)?;
            if let Ok(c) = credential.attenuate_with_next_key(&other, &[key; 32]) {
                credential = c;
                all.push(other);
            }
        } else if let Some(builder) = block(u, &template)?
            && let Some(c) = append(&credential, builder, key)
        {
            credential = c;
        }
    }

    let bytes = credential.to_bytes();
    if narrowed && bytes.len() <= MAX_CREDENTIAL_SIZE && credential.blocks() <= MAX_BLOCKS {
        assert!(
            credential.narrowed_to(&narrowing),
            "a credential attenuated with {narrowing:?} is not narrowed to them"
        );
    }
    let checked = checker(*issuer, epoch).check(&bytes, &request);
    if checked.is_ok() {
        for r in all.iter().filter(|r| credential.narrowed_to(r)) {
            assert!(
                r.permits(&request, epoch),
                "a credential narrowed to {r:?} was allowed {request:?} at epoch {epoch}"
            );
        }
    }
    Ok(())
}

fuzz_target!(|data: &[u8]| {
    let _ = run(&mut Unstructured::new(data));
});
