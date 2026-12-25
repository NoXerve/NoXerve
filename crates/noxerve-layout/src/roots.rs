//! The five roots of a node's tree, on each operating system.
//!
//! | Class | Linux, system | Linux, user | macOS, system | macOS, user | Windows, system | Windows, user |
//! |---|---|---|---|---|---|---|
//! | config | `/etc/noxerve` | `$XDG_CONFIG_HOME/noxerve` | `/Library/Application Support/org.noxerve/config` | `~/Library/Application Support/org.noxerve/config` | `%ProgramData%\NoXerve\config` | `%LOCALAPPDATA%\NoXerve\config` |
//! | state | `/var/lib/noxerve` | `$XDG_DATA_HOME/noxerve` | `/Library/Application Support/org.noxerve/state` | `~/Library/Application Support/org.noxerve/state` | `%ProgramData%\NoXerve\state` | `%LOCALAPPDATA%\NoXerve\state` |
//! | cache | `/var/cache/noxerve` | `$XDG_CACHE_HOME/noxerve` | `/Library/Caches/org.noxerve` | `~/Library/Caches/org.noxerve` | `%ProgramData%\NoXerve\cache` | `%LOCALAPPDATA%\NoXerve\cache` |
//! | logs | `/var/log/noxerve` | `$XDG_STATE_HOME/noxerve/logs` | `/Library/Logs/org.noxerve` | `~/Library/Logs/org.noxerve` | `%ProgramData%\NoXerve\logs` | `%LOCALAPPDATA%\NoXerve\logs` |
//! | run | `/run/noxerve` | `$XDG_RUNTIME_DIR/noxerve` | `/var/run/org.noxerve` | `$TMPDIR/org.noxerve` | `%ProgramData%\NoXerve\run` | `%LOCALAPPDATA%\NoXerve\run` |
//!
//! On Linux, the folders that systemd gives a unit come first, in either
//! mode: `$CONFIGURATION_DIRECTORY`, `$STATE_DIRECTORY`,
//! `$CACHE_DIRECTORY`, `$LOGS_DIRECTORY` and `$RUNTIME_DIRECTORY`. An XDG
//! variable that is unset takes its default under `$HOME`; without
//! `$XDG_RUNTIME_DIR`, run is `$XDG_STATE_HOME/noxerve/run`. Other Unix
//! systems follow Linux.
//!
//! Every root taken from the environment must be an absolute path. A
//! variable that holds anything else counts as unset: one with a default
//! takes it (`/tmp` for `$TMPDIR`, `C:\ProgramData` for `%ProgramData%`),
//! and one without (`$HOME`, `%LOCALAPPDATA%`) is [`Error::Missing`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{Class, Error};

/// The five roots of a node's tree: where each [`Class`] lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    /// The root of [`Class::Config`].
    pub config: PathBuf,
    /// The root of [`Class::State`].
    pub state: PathBuf,
    /// The root of [`Class::Cache`].
    pub cache: PathBuf,
    /// The root of [`Class::Logs`].
    pub logs: PathBuf,
    /// The root of [`Class::Run`].
    pub run: PathBuf,
}

/// The operating system whose conventions the roots follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    /// Linux, and the other Unix systems but macOS.
    Linux,
    /// macOS.
    MacOs,
    /// Windows.
    Windows,
}

impl Os {
    /// The system this code runs on; `None` inside WebAssembly.
    pub fn current() -> Option<Os> {
        if cfg!(target_os = "macos") {
            Some(Os::MacOs)
        } else if cfg!(windows) {
            Some(Os::Windows)
        } else if cfg!(unix) {
            Some(Os::Linux)
        } else {
            None
        }
    }
}

/// Whom a node's tree serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// A node: the host runs as an account of its own, and the tree is the
    /// system's.
    System,
    /// One user's machine, for development, tests and examples.
    User,
}

impl Roots {
    /// All five under `root`, each in the folder of its class's name: for
    /// tests, demos and portable installs.
    pub fn under(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        Self {
            config: root.join(Class::Config.name()),
            state: root.join(Class::State.name()),
            cache: root.join(Class::Cache.name()),
            logs: root.join(Class::Logs.name()),
            run: root.join(Class::Run.name()),
        }
    }

    /// The roots on `os` in `mode`, with `env` giving each environment
    /// variable's value.
    pub fn of(
        os: Os,
        mode: Mode,
        env: impl Fn(&'static str) -> Option<OsString>,
    ) -> Result<Self, Error> {
        let env = |name: &'static str| env(name).filter(|v| !v.is_empty());
        match os {
            Os::Linux => linux(mode, &env),
            Os::MacOs => mac_os(mode, &env),
            Os::Windows => windows(mode, &env),
        }
    }

    /// The roots on this system in `mode`, from this process's
    /// environment.
    pub fn here(mode: Mode) -> Result<Self, Error> {
        let os = Os::current().ok_or(Error::NoSystem)?;
        Self::of(os, mode, std::env::var_os)
    }

    /// The root of `class`.
    pub fn get(&self, class: Class) -> &Path {
        match class {
            Class::Config => &self.config,
            Class::State => &self.state,
            Class::Cache => &self.cache,
            Class::Logs => &self.logs,
            Class::Run => &self.run,
        }
    }

    /// These roots, with the root of `class` at `path`: one class on a disk
    /// of its own.
    pub fn with(mut self, class: Class, path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        match class {
            Class::Config => self.config = path,
            Class::State => self.state = path,
            Class::Cache => self.cache = path,
            Class::Logs => self.logs = path,
            Class::Run => self.run = path,
        }
        self
    }
}

/// The value of an environment variable that must hold a Unix path from
/// the root; `None` if it holds anything else, as XDG asks.
fn unix_path(value: Option<OsString>) -> Option<PathBuf> {
    value
        .filter(|v| v.as_encoded_bytes().first() == Some(&b'/'))
        .map(PathBuf::from)
}

/// The value of an environment variable that must hold a Windows path
/// from the root, `C:\…` or `\\server\…`; `None` if it holds anything
/// else.
fn windows_path(value: Option<OsString>) -> Option<PathBuf> {
    value
        .filter(|v| {
            let b = v.as_encoded_bytes();
            let drive = b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'\\' | b'/');
            let unc = b.starts_with(br"\\") || b.starts_with(b"//");
            drive || unc
        })
        .map(PathBuf::from)
}

fn linux(mode: Mode, env: &dyn Fn(&'static str) -> Option<OsString>) -> Result<Roots, Error> {
    // systemd joins several folders of one kind with `:`: the first is the
    // unit's own.
    let systemd = |name: &'static str| {
        unix_path(env(name)).map(|p| {
            let first = p.to_str().and_then(|s| s.split_once(':'));
            let first = first.map(|(first, _)| PathBuf::from(first));
            first.unwrap_or(p)
        })
    };
    let mut roots = match mode {
        Mode::System => Roots {
            config: "/etc/noxerve".into(),
            state: "/var/lib/noxerve".into(),
            cache: "/var/cache/noxerve".into(),
            logs: "/var/log/noxerve".into(),
            run: "/run/noxerve".into(),
        },
        Mode::User => {
            let home = || unix_path(env("HOME")).ok_or(Error::Missing("HOME"));
            let xdg = |name: &'static str, default: &[&str]| -> Result<PathBuf, Error> {
                match unix_path(env(name)) {
                    Some(path) => Ok(path),
                    None => Ok(crate::join(&home()?, default)),
                }
            };
            let state_home = xdg("XDG_STATE_HOME", &[".local", "state"])?;
            Roots {
                config: xdg("XDG_CONFIG_HOME", &[".config"])?.join("noxerve"),
                state: xdg("XDG_DATA_HOME", &[".local", "share"])?.join("noxerve"),
                cache: xdg("XDG_CACHE_HOME", &[".cache"])?.join("noxerve"),
                logs: crate::join(&state_home, &["noxerve", "logs"]),
                run: match unix_path(env("XDG_RUNTIME_DIR")) {
                    Some(dir) => dir.join("noxerve"),
                    None => crate::join(&state_home, &["noxerve", "run"]),
                },
            }
        }
    };
    for (class, name) in [
        (Class::Config, "CONFIGURATION_DIRECTORY"),
        (Class::State, "STATE_DIRECTORY"),
        (Class::Cache, "CACHE_DIRECTORY"),
        (Class::Logs, "LOGS_DIRECTORY"),
        (Class::Run, "RUNTIME_DIRECTORY"),
    ] {
        if let Some(path) = systemd(name) {
            roots = roots.with(class, path);
        }
    }
    Ok(roots)
}

fn mac_os(mode: Mode, env: &dyn Fn(&'static str) -> Option<OsString>) -> Result<Roots, Error> {
    let (library, run) = match mode {
        Mode::System => (
            PathBuf::from("/Library"),
            PathBuf::from("/var/run/org.noxerve"),
        ),
        Mode::User => {
            let home = unix_path(env("HOME")).ok_or(Error::Missing("HOME"))?;
            let tmp = unix_path(env("TMPDIR")).unwrap_or_else(|| PathBuf::from("/tmp"));
            (home.join("Library"), tmp.join("org.noxerve"))
        }
    };
    let support = crate::join(&library, &["Application Support", "org.noxerve"]);
    Ok(Roots {
        config: support.join("config"),
        state: support.join("state"),
        cache: crate::join(&library, &["Caches", "org.noxerve"]),
        logs: crate::join(&library, &["Logs", "org.noxerve"]),
        run,
    })
}

fn windows(mode: Mode, env: &dyn Fn(&'static str) -> Option<OsString>) -> Result<Roots, Error> {
    let base = match mode {
        Mode::System => {
            windows_path(env("ProgramData")).unwrap_or_else(|| r"C:\ProgramData".into())
        }
        Mode::User => windows_path(env("LOCALAPPDATA")).ok_or(Error::Missing("LOCALAPPDATA"))?,
    };
    Ok(Roots::under(base.join("NoXerve")))
}
