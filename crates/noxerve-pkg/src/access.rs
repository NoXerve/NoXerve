//! Who may call a function: the values of the manifest's `[access]`.

use serde::{Deserialize, Serialize};

/// One entry of an `[access]` list: who may call a function. A call is
/// allowed if any entry of the function's list lets its caller in, or the
/// root cluster's own policy allows it; the runtime library checks before the
/// function runs, and refuses with `denied`.
///
/// In the manifest each entry is text: `anyone`, `authenticated`,
/// `group:<name>` or `subject:<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Who {
    /// Every admitted caller, with or without a credential.
    Anyone,
    /// Every caller whose credential the trust set vouches for, whoever it
    /// names.
    Authenticated,
    /// A caller whose credential puts it in this group.
    Group(String),
    /// A caller whose credential names this subject.
    Subject(String),
}

impl Who {
    /// Whether this entry lets in a caller: `None` for a caller without a
    /// valid credential, or the subject and groups its credential names.
    pub fn admits(&self, caller: Option<(&str, &[String])>) -> bool {
        match (self, caller) {
            (Who::Anyone, _) => true,
            (_, None) => false,
            (Who::Authenticated, Some(_)) => true,
            (Who::Group(g), Some((_, groups))) => groups.iter().any(|x| x == g),
            (Who::Subject(s), Some((subject, _))) => s == subject,
        }
    }
}

impl std::fmt::Display for Who {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Who::Anyone => f.write_str("anyone"),
            Who::Authenticated => f.write_str("authenticated"),
            Who::Group(g) => write!(f, "group:{g}"),
            Who::Subject(s) => write!(f, "subject:{s}"),
        }
    }
}

impl std::str::FromStr for Who {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let named = |name: &str, make: fn(String) -> Who| {
            if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c.is_control()) {
                Err(format!(
                    "`{s}` names no {}",
                    s.split(':').next().unwrap_or("")
                ))
            } else {
                Ok(make(name.to_owned()))
            }
        };
        match s {
            "anyone" => Ok(Who::Anyone),
            "authenticated" => Ok(Who::Authenticated),
            _ => match s.split_once(':') {
                Some(("group", name)) => named(name, Who::Group),
                Some(("subject", name)) => named(name, Who::Subject),
                _ => Err(format!(
                    "unknown caller `{s}`: expected \"anyone\", \"authenticated\", \
                     \"group:<name>\" or \"subject:<name>\""
                )),
            },
        }
    }
}

impl Serialize for Who {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Who {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}
