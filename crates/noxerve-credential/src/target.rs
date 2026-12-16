//! Target patterns: what a policy rule or a restriction applies to.

use std::fmt;
use std::str::FromStr;

use crate::Error;

/// A pattern naming services and functions.
///
/// A request names a service id, and for a call also a function
/// (`interface.function`). Its **full name** is the service id, or
/// `service.function` for a call. A pattern is one of:
///
/// - `*`: every target;
/// - a name, for example `org.noxerve.example.hello` or
///   `org.noxerve.example.hello.greet.say`: matches a request whose service id
///   or full name equals it;
/// - a prefix followed by `.*`, for example `org.noxerve.*` or
///   `org.noxerve.example.hello.*`: matches a request whose full name starts
///   with the prefix and a dot.
///
/// So `org.noxerve.example.hello` covers every function of that service and
/// the service itself (for `manage`), while `org.noxerve.example.hello.*`
/// covers its functions only.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Target(String);

/// The three forms of a [`Target`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form<'a> {
    Any,
    Exact(&'a str),
    /// The prefix including its trailing dot.
    Prefix(&'a str),
}

impl Target {
    /// The pattern `*`.
    pub fn any() -> Self {
        Target("*".to_owned())
    }

    /// Parses a pattern. A name is non-empty, has no empty dot-separated
    /// segment, and contains no `*`, whitespace or control character.
    pub fn parse(pattern: &str) -> Result<Self, Error> {
        let bad = || Error::InvalidTarget(pattern.to_owned());
        if pattern == "*" {
            return Ok(Target::any());
        }
        let name = pattern.strip_suffix(".*").unwrap_or(pattern);
        if !valid_name(name) {
            return Err(bad());
        }
        Ok(Target(pattern.to_owned()))
    }

    /// The pattern as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn form(&self) -> Form<'_> {
        if self.0 == "*" {
            Form::Any
        } else if self.0.ends_with(".*") {
            Form::Prefix(&self.0[..self.0.len() - 1])
        } else {
            Form::Exact(&self.0)
        }
    }

    /// Whether the pattern matches a request for `service` with full name
    /// `full_name` (see [`crate::Request::full_name`]).
    pub fn matches(&self, service: &str, full_name: &str) -> bool {
        match self.form() {
            Form::Any => true,
            Form::Exact(name) => name == service || name == full_name,
            Form::Prefix(prefix) => full_name.starts_with(prefix),
        }
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|segment| !segment.is_empty())
        && !name
            .chars()
            .any(|c| c == '*' || c.is_whitespace() || c.is_control())
}

impl FromStr for Target {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Target::parse(s)
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Target({})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_refuses() {
        for ok in ["*", "a", "org.x.svc", "org.x.*", "org.x.svc.greet.say"] {
            assert_eq!(Target::parse(ok).unwrap().as_str(), ok);
        }
        for bad in [
            "", ".", "a.", ".a", "a..b", "a*", "a.*.b", "*.a", ".*", "a b", "a.**", "a\n",
        ] {
            assert!(Target::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn matches_names_and_prefixes() {
        let t = |p: &str| Target::parse(p).unwrap();
        let (svc, call) = ("org.x.svc", "org.x.svc.greet.say");
        assert!(t("*").matches(svc, call));
        assert!(t("org.x.svc").matches(svc, call));
        assert!(t("org.x.svc").matches(svc, svc));
        assert!(t("org.x.svc.greet.say").matches(svc, call));
        assert!(!t("org.x.svc.greet.say").matches(svc, svc));
        assert!(!t("org.x.svc.greet").matches(svc, call));
        assert!(t("org.x.svc.*").matches(svc, call));
        assert!(!t("org.x.svc.*").matches(svc, svc));
        assert!(t("org.x.*").matches(svc, svc));
        assert!(t("org.x.svc.greet.*").matches(svc, call));
        assert!(!t("org.x.sv.*").matches(svc, call));
        assert!(!t("org.x").matches(svc, call));
    }
}
