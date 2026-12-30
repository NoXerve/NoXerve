//! A credential's blocks, read from Biscuit's encoding with the token
//! library's own schema. The text that the token library prints for people
//! writes strings without escaping them, so a string can hold what reads as
//! a check there. No decision of the checker reads that text, and no other
//! part of this crate reads the encoding by hand.

use std::collections::BTreeSet;

use biscuit_auth::PublicKey;
use biscuit_auth::builder::{Binary, Check, CheckKind, Convert, Op, Term};
use biscuit_auth::datalog::SymbolTable;
use biscuit_auth::format::convert::proto_block_to_token_block;
use biscuit_auth::format::schema;
use prost::Message;

/// The predicates that state a request (section 14.6 of the protocol),
/// each named by what it states. Only the checker states them, and a block
/// that holds a fact or a rule of one of them is malformed, so that every
/// block's checks read them as the checker states them.
pub(crate) struct RequestPredicates {
    pub(crate) epoch: &'static str,
    pub(crate) floor: &'static str,
    pub(crate) peer: &'static str,
    pub(crate) action: &'static str,
    pub(crate) service: &'static str,
    pub(crate) name: &'static str,
    pub(crate) hint: &'static str,
}

/// The request predicates, each by its name in Datalog.
pub(crate) const PREDICATES: RequestPredicates = RequestPredicates {
    epoch: "epoch",
    floor: "floor",
    peer: "peer",
    action: "action",
    service: "service",
    name: "name",
    hint: "hint",
};

/// Every request predicate, each from its field of [`PREDICATES`], so that
/// the list and the facts the checker states name the same ones whatever
/// their order.
pub(crate) const REQUEST: [&str; 7] = {
    let RequestPredicates {
        epoch,
        floor,
        peer,
        action,
        service,
        name,
        hint,
    } = PREDICATES;
    [epoch, floor, peer, action, service, name, hint]
};

/// One block of a credential, as its encoding has it.
#[derive(Clone, Debug)]
pub(crate) struct Block {
    /// Its checks, in order.
    pub(crate) checks: Vec<Check>,
    /// The strings it adds to the token's symbols, among them every string
    /// its facts, rules and checks hold that Biscuit does not predefine.
    pub(crate) strings: Vec<String>,
    /// The names of the predicates its facts and the heads of its rules
    /// state.
    pub(crate) stated: BTreeSet<String>,
}

impl Block {
    /// The first of its strings that holds a control character or a `"`,
    /// if one does.
    pub(crate) fn unplain(&self) -> Option<&String> {
        self.strings.iter().find(|s| !plain(s))
    }

    /// Whether it adds one string to the token's symbols twice, which the
    /// token library never writes. Its checks would then read one string
    /// under two indices as two strings.
    pub(crate) fn repeats(&self) -> bool {
        let mut seen = BTreeSet::new();
        !self.strings.iter().all(|s| seen.insert(s))
    }

    /// Whether it states a predicate of the request, by a fact or a rule.
    pub(crate) fn states_request(&self) -> bool {
        REQUEST.iter().any(|p| self.stated.contains(*p))
    }
}

/// The blocks of the serialized token `token`, the issued one first, or
/// `None` if its encoding cannot be read.
pub(crate) fn read(token: &[u8]) -> Option<Vec<Block>> {
    let proto = schema::Biscuit::decode(token).ok()?;
    let mut symbols = SymbolTable::new();
    std::iter::once(&proto.authority)
        .chain(&proto.blocks)
        .map(|signed| {
            let block = schema::Block::decode(signed.block.as_slice()).ok()?;
            // A third-party block sees its own symbols only; any other
            // block sees those of the blocks before it too.
            let mut own = SymbolTable::new();
            let table = match signed.external_signature {
                Some(_) => &mut own,
                None => &mut symbols,
            };
            let parsed =
                proto_block_to_token_block::<PublicKey>(&block, None, Some(&mut *table), None)
                    .ok()?;
            let visible: &SymbolTable = table;
            let checks = parsed
                .checks
                .iter()
                .map(|c| Check::convert_from(c, visible).ok())
                .collect::<Option<Vec<_>>>()?;
            let stated = parsed
                .facts
                .iter()
                .map(|f| &f.predicate)
                .chain(parsed.rules.iter().map(|r| &r.head))
                .map(|p| visible.get_symbol(p.name).map(str::to_owned))
                .collect::<Option<BTreeSet<_>>>()?;
            Some(Block {
                checks,
                strings: block.symbols,
                stated,
            })
        })
        .collect()
}

/// The strings of the encoded block `block`, or `None` if it cannot be
/// read.
pub(crate) fn strings_of(block: &[u8]) -> Option<Vec<String>> {
    Some(schema::Block::decode(block).ok()?.symbols)
}

/// The token that `bytes` encode, if they are the one encoding that the
/// token library writes of it, with each field once, in the schema's
/// order, the required ones among them, and none the schema lacks. Bytes
/// that this crate made, or that an issuer's key holders sign for, are
/// read so, so that no other encoding of the same token passes for it.
/// The checker reads a credential as Biscuit does, whichever encoder
/// wrote it.
pub(crate) fn canonical(bytes: &[u8]) -> Option<schema::Biscuit> {
    let token = schema::Biscuit::decode(bytes).ok()?;
    (token.encode_to_vec() == bytes).then_some(token)
}

/// Whether block `index` of the serialized token `token`, as the token
/// library writes it, has a trust scope, on the block or on one of its
/// rules or checks, or `None` if the token has no such block or is not in
/// that encoding. A credential writes its token so, so only bytes that are
/// not a credential's have no answer.
pub(crate) fn has_trust_scopes(token: &[u8], index: usize) -> Option<bool> {
    let proto = canonical(token)?;
    let signed = match index {
        0 => &proto.authority,
        i => proto.blocks.get(i - 1)?,
    };
    let block = schema::Block::decode(signed.block.as_slice()).ok()?;
    let queries = block.checks.iter().flat_map(|c| &c.queries);
    Some(
        !block.scope.is_empty()
            || block
                .rules
                .iter()
                .chain(queries)
                .any(|r| !r.scope.is_empty()),
    )
}

/// Whether `text` holds neither a control character nor a `"`, so that the
/// text the token library prints of it reads as what it is.
pub(crate) fn plain(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() || c == '"')
}

/// The names of the predicates that the queries of `check` read.
pub(crate) fn predicates(check: &Check) -> BTreeSet<String> {
    check
        .queries
        .iter()
        .flat_map(|q| q.body.iter().map(|p| p.name.clone()))
        .collect()
}

/// `N` if `check` is `check if epoch($v), $v <= N`, whatever its variable
/// is named, with `N` an integer that is not negative.
pub(crate) fn epoch_bound(check: &Check) -> Option<u64> {
    let ([v], left, right) = comparison(check, [PREDICATES.epoch])?;
    match right {
        Term::Integer(n) if left == v => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// Whether `check` is `check if floor($f), subject_epoch($e), $f <= $e`,
/// whatever its variables are named.
pub(crate) fn is_floor_check(check: &Check) -> bool {
    matches!(
        comparison(check, [PREDICATES.floor, "subject_epoch"]),
        Some(([f, e], left, right)) if left == f && right == e && f != e
    )
}

/// The variables, and the two sides, of `check` if it is `check if`
/// one query of the predicates `names` in order, each of one variable,
/// and one comparison `left <= right`, with no trust scope.
fn comparison<'a, const N: usize>(
    check: &'a Check,
    names: [&str; N],
) -> Option<([&'a Term; N], &'a Term, &'a Term)> {
    let [query] = check.queries.as_slice() else {
        return None;
    };
    if !matches!(check.kind, CheckKind::One) || !query.scopes.is_empty() || query.body.len() != N {
        return None;
    }
    let mut variables = Vec::with_capacity(N);
    for (predicate, name) in query.body.iter().zip(names) {
        let [variable @ Term::Variable(_)] = predicate.terms.as_slice() else {
            return None;
        };
        if predicate.name != name {
            return None;
        }
        variables.push(variable);
    }
    let [expression] = query.expressions.as_slice() else {
        return None;
    };
    let [
        Op::Value(left),
        Op::Value(right),
        Op::Binary(Binary::LessOrEqual),
    ] = expression.ops.as_slice()
    else {
        return None;
    };
    Some((variables.try_into().ok()?, left, right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Claims, Credential, IssuerKey, Restrictions};

    #[test]
    fn only_the_library_s_encoding_has_an_answer() {
        let issuer = IssuerKey::from_seed(&[1; 32]);
        let issued = Credential::issue(&issuer, &Claims::new("alice", 3)).unwrap();
        let token = issued
            .attenuate(&Restrictions::none().read_only())
            .unwrap()
            .to_bytes();
        assert_eq!(has_trust_scopes(&token, 0), Some(false));
        assert_eq!(has_trust_scopes(&token, 1), Some(false));
        assert_eq!(has_trust_scopes(&token, 2), None);
        assert!(canonical(&token).is_some());
        // No bytes, which decode as a token of empty fields, a field the
        // schema lacks, and bytes that do not decode have no answer.
        let unknown = [token.as_slice(), &[0x48, 0x01]].concat();
        for bytes in [&b""[..], &unknown, &[0xff; 8], &[0x12, 0x05, 0x0a]] {
            assert_eq!(has_trust_scopes(bytes, 0), None, "{bytes:?}");
        }
        for bytes in [&[0xff; 8][..], &[0x12, 0x05, 0x0a]] {
            assert!(read(bytes).is_none(), "{bytes:?}");
        }
    }

    #[test]
    fn a_string_added_twice_is_read_as_a_repeat() {
        let issuer = IssuerKey::from_seed(&[1; 32]);
        let issued = Credential::issue(&issuer, &Claims::new("alice", 3)).unwrap();
        let token = issued
            .attenuate(&Restrictions::none().read_only())
            .unwrap()
            .to_bytes();
        let blocks = read(&token).unwrap();
        assert!(blocks.iter().all(|b| !b.repeats()));
        // The attenuation block with its first string added once more,
        // which Biscuit reads, as its strings are new to the blocks before.
        let mut proto = schema::Biscuit::decode(token.as_slice()).unwrap();
        let mut block = schema::Block::decode(proto.blocks[0].block.as_slice()).unwrap();
        let first = block.symbols[0].clone();
        block.symbols.push(first);
        proto.blocks[0].block = block.encode_to_vec();
        let repeated = read(&proto.encode_to_vec()).unwrap();
        assert!(!repeated[0].repeats() && repeated[1].repeats());
        assert_eq!(repeated[1].checks, blocks[1].checks);
    }
}
