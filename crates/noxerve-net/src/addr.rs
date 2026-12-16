//! Link-qualified addresses: `quic://host:port`, `unix:///path` and
//! `shm:///path`.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::str::FromStr;

use crate::LinkError;

/// Where a worker can be reached, qualified by the link that reaches it.
///
/// Written as a URL-like string:
///
/// * `quic://host:port`: QUIC over UDP. `host` is an IP address (IPv6 in
///   brackets, as in `quic://[::1]:43100`) or a DNS name; the port is
///   required.
/// * `unix:///path`: a Unix domain socket at the absolute path `/path`. The
///   path is taken literally (no percent-decoding).
/// * `shm:///path`: shared memory between two worker processes on the same
///   node, set up over a Unix domain socket at the absolute path `/path`.
///
/// `Display` writes the same form back, so an address survives a round trip
/// through text, such as a program's arguments.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LinkAddr {
    /// QUIC over UDP.
    Quic {
        /// An IP address or a DNS name, without brackets.
        host: String,
        /// The UDP port.
        port: u16,
    },
    /// A Unix domain socket.
    Unix {
        /// The socket's absolute path.
        path: PathBuf,
    },
    /// Shared memory, set up over a Unix domain socket.
    Shm {
        /// The absolute path of the socket the link is set up over.
        path: PathBuf,
    },
}

impl LinkAddr {
    /// A QUIC address for a socket address.
    pub fn quic(addr: SocketAddr) -> Self {
        LinkAddr::Quic {
            host: addr.ip().to_string(),
            port: addr.port(),
        }
    }

    /// A Unix-socket address for a path.
    pub fn unix(path: impl Into<PathBuf>) -> Self {
        LinkAddr::Unix { path: path.into() }
    }

    /// A shared-memory address, set up over the Unix socket at `path`.
    pub fn shm(path: impl Into<PathBuf>) -> Self {
        LinkAddr::Shm { path: path.into() }
    }

    /// The scheme: `"quic"`, `"unix"` or `"shm"`.
    pub fn scheme(&self) -> &'static str {
        match self {
            LinkAddr::Quic { .. } => "quic",
            LinkAddr::Unix { .. } => "unix",
            LinkAddr::Shm { .. } => "shm",
        }
    }
}

impl FromStr for LinkAddr {
    type Err = LinkError;

    fn from_str(s: &str) -> Result<Self, LinkError> {
        let invalid = |reason| LinkError::InvalidAddr {
            addr: s.to_owned(),
            reason,
        };
        if let Some(rest) = s.strip_prefix("quic://") {
            let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
                let (host, after) = bracketed
                    .split_once(']')
                    .ok_or_else(|| invalid("missing `]` after an IPv6 address"))?;
                let port = after
                    .strip_prefix(':')
                    .ok_or_else(|| invalid("missing `:port`"))?;
                if host.parse::<std::net::Ipv6Addr>().is_err() {
                    return Err(invalid("not an IPv6 address inside `[...]`"));
                }
                (host, port)
            } else {
                let (host, port) = rest
                    .rsplit_once(':')
                    .ok_or_else(|| invalid("missing `:port`"))?;
                if host.contains(':') {
                    return Err(invalid("an IPv6 address must be written in `[...]`"));
                }
                (host, port)
            };
            if host.is_empty() {
                return Err(invalid("missing host"));
            }
            if host.contains(['/', '?', '#', '@']) {
                return Err(invalid("a QUIC address has only a host and a port"));
            }
            let port = port.parse().map_err(|_| invalid("bad port"))?;
            Ok(LinkAddr::Quic {
                host: host.to_owned(),
                port,
            })
        } else if let Some(path) = s.strip_prefix("unix://") {
            if !path.starts_with('/') {
                return Err(invalid("a Unix socket path must be absolute: unix:///path"));
            }
            Ok(LinkAddr::Unix { path: path.into() })
        } else if let Some(path) = s.strip_prefix("shm://") {
            if !path.starts_with('/') {
                return Err(invalid(
                    "a shared-memory socket path must be absolute: shm:///path",
                ));
            }
            Ok(LinkAddr::Shm { path: path.into() })
        } else {
            Err(invalid(
                "unknown scheme (expected quic://, unix:// or shm://)",
            ))
        }
    }
}

impl fmt::Display for LinkAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkAddr::Quic { host, port } => {
                if host.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6()) {
                    write!(f, "quic://[{host}]:{port}")
                } else {
                    write!(f, "quic://{host}:{port}")
                }
            }
            LinkAddr::Unix { path } => write!(f, "unix://{}", path.display()),
            LinkAddr::Shm { path } => write!(f, "shm://{}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(s: &str) -> LinkAddr {
        let addr: LinkAddr = s.parse().unwrap();
        assert_eq!(addr.to_string(), s);
        addr
    }

    #[test]
    fn parses_and_prints() {
        assert_eq!(
            round_trip("quic://192.168.1.10:43100"),
            LinkAddr::Quic {
                host: "192.168.1.10".into(),
                port: 43100
            }
        );
        assert_eq!(
            round_trip("quic://[::1]:43100"),
            LinkAddr::Quic {
                host: "::1".into(),
                port: 43100
            }
        );
        round_trip("quic://[::]:0");
        round_trip("quic://node-3.example:43100");
        assert_eq!(
            round_trip("unix:///run/noxerve/w1.sock"),
            LinkAddr::unix("/run/noxerve/w1.sock")
        );
        assert_eq!(
            round_trip("shm:///run/noxerve/w1.sock"),
            LinkAddr::shm("/run/noxerve/w1.sock")
        );
        assert_eq!(
            LinkAddr::quic("[::1]:5".parse().unwrap()).to_string(),
            "quic://[::1]:5"
        );
    }

    #[test]
    fn rejects_bad_addresses() {
        for bad in [
            "192.168.1.10:43100",
            "tcp://1.2.3.4:5",
            "quic://1.2.3.4",
            "quic://:5",
            "quic://1.2.3.4:99999",
            "quic://::1:5",
            "quic://[::1:5",
            "quic://[nothost]:5",
            "quic://host/path:5",
            "unix://relative.sock",
            "shm://relative.sock",
        ] {
            assert!(bad.parse::<LinkAddr>().is_err(), "{bad} should not parse");
        }
    }
}
