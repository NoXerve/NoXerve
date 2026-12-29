//! Combiners a service declares, with the laws `cargo noxerve pack` checks
//! on the compiled component, and the checks a manifest leaves out, each
//! with its written reason (`[combiners]` and `[unchecked]`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Law, Manifest};

/// A law a combiner ⊕ declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CombinerLaw {
    /// (a ⊕ b) ⊕ c = a ⊕ (b ⊕ c), so parts may be grouped any way.
    Associative,
    /// a ⊕ b = b ⊕ a, so parts may be combined in the order they arrive.
    Commutative,
    /// a ⊕ a = a, so a part may be combined more than once.
    Idempotent,
}

impl CombinerLaw {
    /// Every law, in the order the packer checks them.
    pub const ALL: [CombinerLaw; 3] = [
        CombinerLaw::Associative,
        CombinerLaw::Commutative,
        CombinerLaw::Idempotent,
    ];

    /// The law's name in the manifest.
    pub fn as_str(self) -> &'static str {
        match self {
            CombinerLaw::Associative => "associative",
            CombinerLaw::Commutative => "commutative",
            CombinerLaw::Idempotent => "idempotent",
        }
    }
}

impl std::fmt::Display for CombinerLaw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `[combiners.<name>]`, a function of the component that combines two
/// values of one type into one, and the laws it declares. A combiner that
/// declares all three is a merge. One that declares neither `associative`
/// nor `commutative` is combined in a fixed order, by key or by worker
/// rank.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Combiner {
    /// The exported function that combines, keyed as `[laws]` keys it. It
    /// takes two values of one type and gives one of the same type, and
    /// its law is `read-only`.
    pub combine: String,
    /// The laws it declares.
    #[serde(default)]
    pub laws: Vec<CombinerLaw>,
    /// Its results may differ in their bits with the order of its parts,
    /// as a sum of floats does. The order laws are then checked only on
    /// inputs whose arithmetic is exact.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nondeterministic: bool,
}

/// The `[unchecked]` key of the combiner `name`.
pub fn unchecked_combiner(name: &str) -> String {
    format!("combiners.{name}")
}

/// Checks `[combiners]` and `[unchecked]` against the manifest alone.
pub(crate) fn check_manifest(manifest: &Manifest) -> Result<(), String> {
    for (name, c) in &manifest.combiners {
        if !is_name(name) {
            return Err(format!(
                "[combiners] `{name}`: a combiner's name is lowercase letters, digits and `-`"
            ));
        }
        let mut laws = c.laws.clone();
        laws.sort();
        laws.dedup();
        if laws.len() != c.laws.len() {
            return Err(format!("[combiners] `{name}` names a law twice"));
        }
        let ordered = |l: &CombinerLaw| *l != CombinerLaw::Idempotent;
        if c.nondeterministic && !c.laws.iter().any(ordered) {
            return Err(format!(
                "[combiners] `{name}` is declared `nondeterministic`, but declares neither \
                 `associative` nor `commutative`, so NoXerve combines it in a fixed order and \
                 its results never depend on one"
            ));
        }
    }
    for (key, reason) in &manifest.unchecked {
        if reason.trim().is_empty() {
            return Err(format!(
                "[unchecked] `{key}` gives no reason: write why its laws cannot be checked"
            ));
        }
        if let Some(name) = key.strip_prefix("combiners.")
            && !manifest.combiners.contains_key(name)
        {
            return Err(format!(
                "[unchecked] `{key}` names a combiner that [combiners] does not declare"
            ));
        }
    }
    Ok(())
}

/// The problems of `[combiners]` and `[unchecked]` against the functions
/// the component exports, keyed as `[laws]` keys them.
pub(crate) fn check_functions(
    manifest: &Manifest,
    functions: &BTreeMap<String, Vec<String>>,
    problems: &mut Vec<String>,
) {
    for (name, c) in &manifest.combiners {
        match functions.get(&c.combine) {
            None => problems.push(format!(
                "[combiners] `{name}` combines with `{}`, which the component does not export",
                c.combine
            )),
            Some(params) if params.len() != 2 => problems.push(format!(
                "[combiners] `{name}` combines with `{}`, which takes {} parameters, not two",
                c.combine,
                params.len()
            )),
            Some(_) => match manifest.laws.get(&c.combine).map(|l| l.law) {
                Some(Law::ReadOnly) | None => {}
                Some(law) => problems.push(format!(
                    "[combiners] `{name}` combines with `{}`, whose law is `{law}`, but a \
                     combiner changes nothing, so its law is `read-only`",
                    c.combine
                )),
            },
        }
    }
    for key in manifest.unchecked.keys() {
        if key.starts_with("combiners.") {
            continue;
        }
        match manifest.laws.get(key).map(|l| l.law) {
            _ if !functions.contains_key(key) => problems.push(format!(
                "[unchecked] names `{key}`, which the component does not export"
            )),
            Some(Law::Once) => problems.push(format!(
                "[unchecked] names `{key}`, whose law is `once`, which the packer does not check"
            )),
            _ => {}
        }
    }
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests;
