//! The four version numbers of NoXerve, each its own type, so that one is
//! never taken for another.
//!
//! | Type | What it versions | Checked |
//! |---|---|---|
//! | [`ProtocolVersion`] | the envelope: the frames between workers | in the hello, against the [`ProtocolRange`] a release speaks |
//! | [`ApiLevel`] | what a service may import: `noxerve:platform@1.L` | by the packer, against the component's imports, and when a worker loads, against the node's level |
//! | [`Release`] | NoXerve's own release, a signed package | by whoever rolls it out, such as a service manager |
//! | [`ServiceVersion`] | a service's own package | by the packer, against the service's previous version |
//!
//! Each moves on its own. A release may add an API level, and states the
//! range of protocol versions it speaks; a service states the API levels it
//! needs, `min-level` and `target-level` in its manifest.
//!
//! Today a hello still carries one protocol version, and a worker speaks
//! only its own ([`ProtocolRange::SPOKEN`]). Hellos that carry a range, so
//! that two releases can talk during a rolling update, come with a later
//! protocol version.

#![forbid(unsafe_code)]

use std::fmt;

use serde::{Deserialize, Serialize};

/// The version of the envelope: the frames workers send each other.
///
/// It changes once per release at most: every change to a frame that is
/// not yet released shares one number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion(u32);

impl ProtocolVersion {
    /// The envelope this release speaks. Raise it with every change of a
    /// frame's fields, or of what an answer lets its receiver do, once per
    /// release.
    pub const CURRENT: Self = Self(11);

    /// The protocol version `version`.
    pub const fn new(version: u32) -> Self {
        Self(version)
    }

    /// The number, as a hello carries it.
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// The protocol versions one end speaks, both ends of the range included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProtocolRange {
    from: ProtocolVersion,
    to: ProtocolVersion,
}

impl ProtocolRange {
    /// What this release speaks: its own version only, until hellos carry
    /// a range.
    pub const SPOKEN: Self = Self {
        from: ProtocolVersion::CURRENT,
        to: ProtocolVersion::CURRENT,
    };

    /// The versions from `from` to `to`; `None` if `to` is below `from`.
    pub const fn new(from: ProtocolVersion, to: ProtocolVersion) -> Option<Self> {
        if from.0 <= to.0 {
            Some(Self { from, to })
        } else {
            None
        }
    }

    /// The oldest version in the range.
    pub const fn oldest(self) -> ProtocolVersion {
        self.from
    }

    /// The newest version in the range.
    pub const fn newest(self) -> ProtocolVersion {
        self.to
    }

    /// Whether the range holds `version`.
    pub const fn contains(self, version: ProtocolVersion) -> bool {
        self.from.0 <= version.0 && version.0 <= self.to.0
    }

    /// The version two ends with these ranges speak: the newest that both
    /// hold. `None` if the ranges do not meet, and the two cannot talk.
    pub fn meet(self, other: Self) -> Option<ProtocolVersion> {
        let newest = self.to.min(other.to);
        (newest >= self.from.max(other.from)).then_some(newest)
    }
}

impl fmt::Display for ProtocolRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.from == self.to {
            write!(f, "{}", self.from)
        } else {
            write!(f, "{} to {}", self.from, self.to)
        }
    }
}

/// An API level: what a service may import from NoXerve.
///
/// Level L is the WIT package `noxerve:platform@1.L.0`. Today's platform
/// WIT, `noxerve:platform@0.1.0`, predates levels and counts as level 1;
/// the first release of NoXerve as a WebAssembly library publishes it as
/// `1.1.0`. Levels start at 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct ApiLevel(u32);

impl ApiLevel {
    /// Level 1: today's platform, `noxerve:platform@0.1.0`.
    pub const FIRST: Self = Self(1);

    /// Level 2: level 1, and calls from async exports with values as
    /// elements, `noxerve:platform@1.2.0`.
    pub const SECOND: Self = Self(2);

    /// The newest level this release serves. A worker whose package needs
    /// more is refused when it loads.
    pub const NEWEST: Self = Self::SECOND;

    /// Level `level`; `None` for 0.
    pub const fn new(level: u32) -> Option<Self> {
        if level == 0 { None } else { Some(Self(level)) }
    }

    /// The number of the level.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The version of `noxerve:platform` at this level, `1.L.0`.
    pub fn platform_version(self) -> semver::Version {
        semver::Version::new(1, u64::from(self.0), 0)
    }

    /// The level that a version of `noxerve:platform` stands for: `1.L.x`
    /// is level L, and `0.1.x`, from before levels, is level 1. `None` for
    /// any other version, and for text that is no version.
    pub fn of_platform_version(version: &str) -> Option<Self> {
        let v = semver::Version::parse(version).ok()?;
        match (v.major, v.minor) {
            (0, 1) => Some(Self::FIRST),
            (1, minor) => Self::new(u32::try_from(minor).ok()?),
            _ => None,
        }
    }
}

impl fmt::Display for ApiLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl TryFrom<u32> for ApiLevel {
    type Error = NoSuchLevel;

    fn try_from(level: u32) -> Result<Self, Self::Error> {
        Self::new(level).ok_or(NoSuchLevel)
    }
}

impl From<ApiLevel> for u32 {
    fn from(level: ApiLevel) -> u32 {
        level.0
    }
}

/// Level 0 was asked for: levels start at 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoSuchLevel;

impl fmt::Display for NoSuchLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("API levels start at 1")
    }
}

impl std::error::Error for NoSuchLevel {}

/// A release of NoXerve itself: the signed package that nodes roll out.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Release(semver::Version);

impl Release {
    /// This release: the version of the crates it is built from.
    pub fn current() -> Self {
        Self(
            semver::Version::parse(env!("CARGO_PKG_VERSION"))
                .expect("the workspace's version is a semantic version"),
        )
    }

    /// The release that `text`, a semantic version, names.
    pub fn parse(text: &str) -> Result<Self, semver::Error> {
        semver::Version::parse(text).map(Self)
    }

    /// The semantic version.
    pub fn version(&self) -> &semver::Version {
        &self.0
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// The version of a service: `[service] version` in its manifest, chosen
/// by its author, whose steps the packer checks against what changed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServiceVersion(semver::Version);

impl ServiceVersion {
    /// The service version that `text`, a semantic version, names.
    pub fn parse(text: &str) -> Result<Self, semver::Error> {
        semver::Version::parse(text).map(Self)
    }

    /// The semantic version.
    pub fn version(&self) -> &semver::Version {
        &self.0
    }
}

impl fmt::Display for ServiceVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(from: u32, to: u32) -> ProtocolRange {
        ProtocolRange::new(ProtocolVersion::new(from), ProtocolVersion::new(to)).unwrap()
    }

    #[test]
    fn a_release_speaks_its_own_protocol_version_only() {
        let current = ProtocolVersion::CURRENT;
        assert!(ProtocolRange::SPOKEN.contains(current));
        for other in [current.get() - 1, current.get() + 1] {
            assert!(!ProtocolRange::SPOKEN.contains(ProtocolVersion::new(other)));
        }
        assert_eq!(
            ProtocolRange::SPOKEN.meet(ProtocolRange::SPOKEN),
            Some(current)
        );
    }

    #[test]
    fn two_ranges_speak_the_newest_version_both_hold() {
        assert_eq!(
            range(10, 12).meet(range(11, 13)),
            Some(ProtocolVersion::new(12))
        );
        assert_eq!(
            range(11, 13).meet(range(10, 12)),
            Some(ProtocolVersion::new(12))
        );
        assert_eq!(range(10, 11).meet(range(12, 13)), None);
        assert_eq!(
            ProtocolRange::new(ProtocolVersion::new(2), ProtocolVersion::new(1)),
            None
        );
        assert_eq!(range(10, 12).to_string(), "10 to 12");
    }

    #[test]
    fn a_platform_version_names_its_level() {
        let level = |v: &str| ApiLevel::of_platform_version(v).map(ApiLevel::get);
        assert_eq!(level("0.1.0"), Some(1));
        assert_eq!(level("0.1.4"), Some(1));
        assert_eq!(level("1.1.0"), Some(1));
        assert_eq!(level("1.17.0"), Some(17));
        assert_eq!(level("1.17.2"), Some(17));
        for none in ["1.0.0", "0.2.0", "2.1.0", "", "x", "1.1"] {
            assert_eq!(level(none), None, "{none}");
        }
        let seventeen = ApiLevel::new(17).unwrap();
        assert_eq!(seventeen.platform_version().to_string(), "1.17.0");
        assert_eq!(
            ApiLevel::of_platform_version(&seventeen.platform_version().to_string()),
            Some(seventeen)
        );
    }

    #[test]
    fn levels_start_at_one() {
        assert_eq!(ApiLevel::new(0), None);
        assert_eq!(ApiLevel::try_from(0), Err(NoSuchLevel));
        assert_eq!(ApiLevel::try_from(1), Ok(ApiLevel::FIRST));
    }

    #[test]
    fn releases_and_service_versions_are_semantic() {
        assert!(Release::current().version().major < 1_000);
        assert!(Release::parse("17.1.0").unwrap() < Release::parse("17.2.0").unwrap());
        assert!(ServiceVersion::parse("banana").is_err());
        assert_eq!(ServiceVersion::parse("2.3.0").unwrap().to_string(), "2.3.0");
    }
}
