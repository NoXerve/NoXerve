//! The laws of functions: what a caller may do when it does not know
//! whether a call ran.

use serde::{Deserialize, Serialize};

/// What running a function twice does: the law an exported function
/// declares. The callee's law decides whether the runtime library may send
/// a call again, never a flag the caller sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Law {
    /// Changes nothing. Implies `idempotent`: a call may be retried, sent
    /// to a second worker (hedged) or run concurrently with others.
    ReadOnly,
    /// Running it twice has the effect of running it once: a call may be
    /// retried and hedged.
    Idempotent,
    /// Runs at most once per call: never retried, never hedged.
    Once,
}

impl Law {
    /// Every law, from the one that licenses the most.
    pub const ALL: [Law; 3] = [Law::ReadOnly, Law::Idempotent, Law::Once];

    /// The law's name in `[laws]`: `read-only`, `idempotent` or `once`.
    pub fn as_str(self) -> &'static str {
        match self {
            Law::ReadOnly => "read-only",
            Law::Idempotent => "idempotent",
            Law::Once => "once",
        }
    }

    /// Whether a call may be sent more than once: retried after a failure
    /// or hedged with a second copy. True for `read-only` and `idempotent`.
    pub fn may_repeat(self) -> bool {
        matches!(self, Law::ReadOnly | Law::Idempotent)
    }
}

impl std::fmt::Display for Law {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Law {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Law::ALL
            .into_iter()
            .find(|l| l.as_str() == s)
            .ok_or_else(|| {
                format!("unknown law `{s}`: expected \"read-only\", \"idempotent\" or \"once\"")
            })
    }
}

/// One entry of `[laws]`: a function's law, and for a `once` function
/// optionally the parameter that names each effect.
///
/// In the manifest an entry is the law alone (`"read-only"`) or a table
/// (`{ law = "once", effect-key = "order-id" }`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct FunctionLaw {
    /// The law.
    pub law: Law,
    /// The parameter whose value names the call's effect. Only for `once`.
    pub effect_key: Option<String>,
}

impl From<Law> for FunctionLaw {
    fn from(law: Law) -> Self {
        FunctionLaw {
            law,
            effect_key: None,
        }
    }
}

impl<'de> Deserialize<'de> for FunctionLaw {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = FunctionLaw;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    "a law (\"read-only\", \"idempotent\" or \"once\") or a table \
                     { law = .., effect-key = .. }",
                )
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<FunctionLaw, E> {
                s.parse::<Law>().map(FunctionLaw::from).map_err(E::custom)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<FunctionLaw, A::Error> {
                use serde::de::Error;
                let (mut law, mut effect_key) = (None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "law" => {
                            let s: String = map.next_value()?;
                            law = Some(s.parse::<Law>().map_err(A::Error::custom)?);
                        }
                        "effect-key" => effect_key = Some(map.next_value::<String>()?),
                        other => {
                            return Err(A::Error::unknown_field(other, &["law", "effect-key"]));
                        }
                    }
                }
                Ok(FunctionLaw {
                    law: law.ok_or_else(|| A::Error::missing_field("law"))?,
                    effect_key,
                })
            }
        }
        d.deserialize_any(Visitor)
    }
}
