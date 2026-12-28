//! The checks and strings of a credential's blocks, read from Biscuit's
//! encoding. The text that the token library prints for people writes
//! strings without escaping them, so a string can hold what reads as a
//! check there. No decision of the checker reads that text.

use std::collections::BTreeSet;

use biscuit_auth::PublicKey;
use biscuit_auth::builder::{Binary, Check, CheckKind, Convert, Op, Term};
use biscuit_auth::datalog::SymbolTable;
use biscuit_auth::format::convert::proto_block_to_token_block;
use biscuit_auth::format::schema;
use prost::Message;

/// One block of a credential, as its encoding has it.
#[derive(Clone, Debug)]
pub(crate) struct Block {
    /// Its checks, in order.
    pub(crate) checks: Vec<Check>,
    /// The strings it adds to the token's symbols, among them every string
    /// its facts, rules and checks hold that Biscuit does not predefine.
    pub(crate) strings: Vec<String>,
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
            Some(Block {
                checks,
                strings: block.symbols,
            })
        })
        .collect()
}

/// The strings of the encoded block `block`, or `None` if it cannot be
/// read.
pub(crate) fn strings_of(block: &[u8]) -> Option<Vec<String>> {
    Some(schema::Block::decode(block).ok()?.symbols)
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
    let ([v], left, right) = comparison(check, ["epoch"])?;
    match right {
        Term::Integer(n) if left == v => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// Whether `check` is `check if floor($f), subject_epoch($e), $f <= $e`,
/// whatever its variables are named.
pub(crate) fn is_floor_check(check: &Check) -> bool {
    matches!(
        comparison(check, ["floor", "subject_epoch"]),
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
