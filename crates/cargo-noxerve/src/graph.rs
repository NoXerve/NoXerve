//! `cargo noxerve graph`: the architecture of services, drawn from what
//! their packages declare and from nothing else, so that a graph changes
//! only when its package does.
//!
//! The graph of one service shows who may call it (`[access]`), what it
//! exports with the law of each function (the component's exports and
//! `[laws]`), its own card (`[service]`, `[workers]`, `[limits]`), the
//! features of NoXerve and WASI it uses (the component's imports, with the
//! functions it imports of each), what its manifest declares (`[state]`,
//! `[holds]`, `[storage]`, `[needs]`, `[capabilities]`, `[combiners]`), and
//! the services it calls (the other services' interfaces it imports, which
//! `[interfaces].imports` declares, and what the kernel interfaces reach).
//! Given several services, it also draws the system graph: each service a
//! node, and each call an edge labelled by the interfaces it goes through.
//!
//! The drawing is SVG in the style of the figures in `imgs/`, laid out in
//! layers by this module, and the same packages give the same bytes,
//! whatever order they are given in.

mod cards;
mod draw;
mod facts;
mod svg;
mod system;
mod text;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::Error;
use cards::Directory;
use facts::Service;

/// The file the system graph is written to. A service's own graph is
/// `<id>-<version>.svg`, as its package is `<id>-<version>.nox`, so the
/// two never share a name.
const SYSTEM_FILE: &str = "system.svg";

/// Reads each of `inputs`, a package or a service directory, and writes the
/// graph of each service into `out`, and the system graph when there are
/// several, printing each file's path; or prints them as text.
pub(crate) fn run(inputs: &[PathBuf], out: &Path, text: bool) -> Result<(), Error> {
    let services = read(inputs)?;
    let directory = Directory::of(&services);
    if text {
        print!("{}", listing(&services, &directory));
        return Ok(());
    }
    std::fs::create_dir_all(out)?;
    for (path, svg) in drawings(&services, &directory)? {
        let path = out.join(path);
        std::fs::write(&path, svg)?;
        println!("{}", path.display());
    }
    Ok(())
}

/// The services of `inputs`, sorted by id.
fn read(inputs: &[PathBuf]) -> Result<Vec<Service>, Error> {
    let mut services = Vec::new();
    for input in inputs {
        let service =
            Service::load(input).map_err(|e| format!("reading {}: {e}", input.display()))?;
        services.push(service);
    }
    services.sort_by(|a, b| a.id().cmp(b.id()));
    if let Some(pair) = services.windows(2).find(|w| w[0].id() == w[1].id()) {
        return Err(format!("{} is given twice", pair[0].id()).into());
    }
    Ok(services)
}

/// Each drawing, with the name of its file. A name is refused unless it is
/// one plain file name, of letters, digits, `.`, `_`, `+` and `-`, not
/// starting with `.`, since a package's version is not checked as a
/// semantic version, and a hostile one could otherwise name a file outside
/// `-o`. Two drawings whose names differ only in case are refused too, as
/// the file systems of macOS and Windows take them for one file.
fn drawings(services: &[Service], directory: &Directory) -> Result<Vec<(String, String)>, Error> {
    let mut out: Vec<(String, String)> = services
        .iter()
        .map(|s| {
            (
                format!("{}-{}.svg", s.id(), s.manifest.service.version),
                draw::service(s, directory),
            )
        })
        .collect();
    if services.len() > 1 {
        out.push((SYSTEM_FILE.to_string(), draw::system(services, directory)));
    }
    let mut names = std::collections::BTreeSet::new();
    for (name, _) in &out {
        let plain = !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c));
        if !plain {
            return Err(format!(
                "the graph's file name `{}` is not a plain file name, and a service's id and \
                 version may hold only letters, digits, `.`, `_`, `+` and `-`",
                name.escape_debug()
            )
            .into());
        }
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(format!("two graphs would be written to {name}").into());
        }
    }
    Ok(out)
}

/// The text listing: each service, then the calls between them when there
/// are several.
fn listing(services: &[Service], directory: &Directory) -> String {
    let mut out: String = services
        .iter()
        .map(|s| text::service(s, directory))
        .collect();
    if services.len() > 1 {
        out.push_str(&text::system(services, directory));
    }
    out
}
