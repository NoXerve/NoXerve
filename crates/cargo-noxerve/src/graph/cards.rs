//! The facts of a service as cards in sections, which the drawing and the
//! text listing both show, so the two never say different things.

use std::collections::{BTreeMap, BTreeSet};

use noxerve_pkg::component::{is_kernel_interface, platform_interface};
use noxerve_pkg::{Assign, HoldScope, Mode, Placement, Who};

use super::facts::{Service, function_name};

/// One card: a title, a note beside it, and lines.
pub(crate) struct Card {
    pub(crate) title: String,
    pub(crate) note: String,
    pub(crate) lines: Vec<Line>,
    pub(crate) look: Look,
}

/// One line of a card: its text, and a note at its end.
pub(crate) struct Line {
    pub(crate) text: String,
    pub(crate) note: String,
    /// Where the line comes from rather than what it says, in a softer ink.
    pub(crate) muted: bool,
}

/// What a card shows, which sets its colours.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// The service itself.
    Service,
    /// An interface it exports.
    Export,
    /// A feature of NoXerve or WASI it imports.
    Feature,
    /// A kernel interface it imports.
    Kernel,
    /// What its manifest declares.
    Declared,
    /// Something outside the service: another service, or one not given.
    Elsewhere,
    /// Who may call it.
    Caller,
}

/// A titled group of cards.
pub(crate) struct Section {
    pub(crate) title: &'static str,
    pub(crate) cards: Vec<Card>,
}

/// Which of the services given exports each interface, for the calls
/// between them.
pub(crate) struct Directory {
    exporters: BTreeMap<String, Vec<String>>,
}

impl Directory {
    pub(crate) fn of(services: &[Service]) -> Self {
        let mut exporters: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for s in services {
            for e in &s.exports {
                exporters
                    .entry(e.name.clone())
                    .or_default()
                    .push(s.id().to_string());
            }
        }
        Self { exporters }
    }

    /// The ids of the services given that export `interface`, sorted.
    pub(crate) fn exporters(&self, interface: &str) -> &[String] {
        self.exporters.get(interface).map_or(&[], Vec::as_slice)
    }
}

impl Line {
    pub(crate) fn new(text: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            note: note.into(),
            muted: false,
        }
    }

    pub(crate) fn muted(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            note: String::new(),
            muted: true,
        }
    }
}

impl Card {
    pub(crate) fn new(title: impl Into<String>, note: impl Into<String>, look: Look) -> Self {
        Self {
            title: title.into(),
            note: note.into(),
            lines: Vec::new(),
            look,
        }
    }
}

/// The card of the service itself: what `[service]`, `[workers]` and
/// `[limits]` say, and the platform interfaces it exports.
pub(crate) fn service_card(s: &Service) -> Card {
    let m = &s.manifest;
    let svc = &m.service;
    let mut card = Card::new(&svc.name, &svc.version, Look::Service);
    card.lines.push(Line::muted(&svc.id));
    let level = if svc.target_level == svc.min_level {
        format!("API level {}", svc.min_level)
    } else {
        format!("API levels {} to {}", svc.min_level, svc.target_level)
    };
    let mode = match svc.mode {
        Mode::User => "user mode",
        Mode::Kernel => "kernel mode",
    };
    card.lines.push(Line::new(mode, level));
    card.lines.push(Line::new("world", &svc.world));
    let w = &m.workers;
    let count = match (w.placement, w.max) {
        (Placement::PerNode, _) => "one per node".to_string(),
        (Placement::Distributed, Some(max)) if max == w.min => format!("{max}"),
        (Placement::Distributed, Some(max)) => format!("{} to {max}", w.min),
        (Placement::Distributed, None) => format!("at least {}", w.min),
    };
    card.lines.push(Line::new(
        "workers",
        format!("{count}, {} replicas", w.replicas),
    ));
    card.lines.push(Line::new(
        "memory",
        format!("{} MiB each", m.limits.memory_mb),
    ));
    if !s.platform_exports.is_empty() {
        card.lines
            .push(Line::new("platform exports", s.platform_exports.join(", ")));
    }
    card
}

/// The sections above the service's card: who may call it, then what it
/// exports.
pub(crate) fn above(s: &Service) -> Vec<Section> {
    let mut sections = Vec::new();
    // Who may call each function, by its interface and its name, since
    // two interfaces may export functions of one name.
    let mut callers: BTreeMap<&Who, BTreeSet<(&str, &str)>> = BTreeMap::new();
    let mut all = BTreeSet::new();
    for e in &s.exports {
        for f in &e.functions {
            all.insert((e.name.as_str(), f.name.as_str()));
            for who in &f.access {
                callers
                    .entry(who)
                    .or_default()
                    .insert((e.name.as_str(), f.name.as_str()));
            }
        }
    }
    if !callers.is_empty() {
        let cards = callers
            .into_iter()
            .map(|(who, functions)| {
                let mut card = Card::new(who.to_string(), "", Look::Caller);
                card.lines.push(Line::muted(match who {
                    Who::Anyone => "every admitted caller".to_string(),
                    Who::Authenticated => "a caller the trust set vouches for".to_string(),
                    Who::Group(g) => format!("a caller in the group {g}"),
                    Who::Subject(n) => format!("the caller named {n}"),
                }));
                if functions == all {
                    card.lines.push(Line::new("every function", ""));
                } else {
                    card.lines.extend(
                        functions
                            .into_iter()
                            .map(|(i, f)| Line::new(function_name(f), i)),
                    );
                }
                card
            })
            .collect();
        sections.push(Section {
            title: "Who may call it",
            cards,
        });
    }
    if !s.exports.is_empty() {
        let cards = s
            .exports
            .iter()
            .map(|e| {
                let mut card = Card::new(&e.name, "", Look::Export);
                for f in &e.functions {
                    let law = if f.unchecked {
                        format!("{}, unchecked", f.law)
                    } else {
                        f.law.clone()
                    };
                    card.lines.push(Line::new(function_name(&f.name), law));
                }
                card
            })
            .collect();
        sections.push(Section {
            title: "What it exports",
            cards,
        });
    }
    sections
}

/// The sections below the service's card: the features it imports, what
/// its manifest declares, and the services it calls.
pub(crate) fn below(s: &Service, directory: &Directory) -> Vec<Section> {
    let sections = [
        Section {
            title: "NoXerve and WASI features it imports",
            cards: features(s),
        },
        Section {
            title: "What its manifest declares",
            cards: declared(s),
        },
        Section {
            title: "Services it calls",
            cards: calls(s, directory),
        },
    ];
    sections
        .into_iter()
        .filter(|section| !section.cards.is_empty())
        .collect()
}

/// What a graph says of an interface the component imports for its types
/// alone, with none of its functions.
const TYPES_ONLY: &str = "types only";

/// A card for each platform interface it imports, with the functions it
/// imports of it, and one for each WASI package, with its interfaces.
fn features(s: &Service) -> Vec<Card> {
    let mut cards = Vec::new();
    let mut wasi: BTreeMap<&str, Card> = BTreeMap::new();
    let mut versions: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for i in &s.imports {
        if let Some(short) = platform_interface(&i.name) {
            let look = if is_kernel_interface(&i.name) {
                Look::Kernel
            } else {
                Look::Feature
            };
            let mut card = Card::new(platform_title(short), "", look);
            card.lines.push(Line::muted(&i.name));
            if i.functions.is_empty() {
                card.lines.push(Line::new(TYPES_ONLY, ""));
            }
            card.lines
                .extend(i.functions.iter().map(|f| Line::new(function_name(f), "")));
            cards.push(card);
        } else if let Some(rest) = i.name.strip_prefix("wasi:") {
            let (package, interface) = rest.split_once('/').unwrap_or((rest, ""));
            let (interface, version) = interface.split_once('@').unwrap_or((interface, ""));
            let card = wasi.entry(package).or_insert_with(|| {
                let mut card = Card::new(wasi_title(package), "WASI", Look::Feature);
                card.lines.push(Line::muted(format!("wasi:{package}")));
                card
            });
            if !version.is_empty() {
                versions.entry(package).or_default().insert(version);
            }
            let count = match i.functions.len() {
                0 => TYPES_ONLY.to_string(),
                1 => "1 function".to_string(),
                n => format!("{n} functions"),
            };
            card.lines.push(Line::new(interface, count));
        }
    }
    // Each package's first line names it with the versions it is imported
    // at.
    for (package, versions) in versions {
        let versions: Vec<&str> = versions.into_iter().collect();
        if let Some(card) = wasi.get_mut(package) {
            card.lines[0].text = format!("wasi:{package}@{}", versions.join(", @"));
        }
    }
    cards.extend(wasi.into_values());
    cards
}

/// What a platform interface gives, by its short name.
fn platform_title(short: &str) -> String {
    match short {
        "group" => "This worker and its group",
        "peer" => "Calls to its own workers",
        "call" => "Calls and callables",
        "values" => "Values",
        "types" => "Types",
        "state" => "Replicated state",
        "hold" => "Holds",
        "log" => "Logging",
        "dynamic" => "Calls to any service",
        "manage" => "Managing the deployment",
        other => other,
    }
    .to_string()
}

/// What a WASI package gives, by its name.
fn wasi_title(package: &str) -> String {
    match package {
        "filesystem" => "Files",
        "clocks" => "Clocks",
        "random" => "Randomness",
        "sockets" => "Network",
        "cli" => "Command line",
        "io" => "Streams",
        "http" => "HTTP",
        other => other,
    }
    .to_string()
}

/// The cards of `[state]`, `[holds]`, `[storage]`, `[needs]`,
/// `[capabilities]` and `[combiners]`, each when it declares something.
fn declared(s: &Service) -> Vec<Card> {
    let m = &s.manifest;
    let mut cards = Vec::new();
    let mut card = Card::new("State", "[state]", Look::Declared);
    for (name, st) in &m.state {
        let mut note = format!("{:?}", st.kind).to_lowercase();
        if let Some(key) = &st.key {
            note.push_str(&format!(", key {key}"));
        }
        if let Some(r) = st.replicas {
            note.push_str(&format!(", {r} replicas"));
        }
        card.lines.push(Line::new(name, note));
    }
    cards.push(card);
    let mut card = Card::new("Holds", "[holds]", Look::Declared);
    for (name, h) in &m.holds {
        let mut note = match h.assign {
            Assign::Contend => "workers contend".to_string(),
            Assign::Runtime => "NoXerve assigns".to_string(),
        };
        if h.scope == HoldScope::Machine {
            note.push_str(", one per node");
        }
        if let Some(v) = h.voters {
            note.push_str(&format!(", {v} voters"));
        }
        if h.lend {
            note.push_str(", lent to clients");
        }
        card.lines.push(Line::new(name, note));
    }
    cards.push(card);
    let mut card = Card::new("Storage", "[storage]", Look::Declared);
    if let Some(d) = m.storage.data {
        card.lines
            .push(Line::new("/data", format!("{} MiB, kept", d.size_mb)));
    }
    if let Some(c) = m.storage.cache {
        card.lines.push(Line::new(
            "/cache",
            format!("{} MiB, may be emptied", c.size_mb),
        ));
    }
    if s.assets {
        card.lines.push(Line::new("/assets", "read-only"));
    }
    cards.push(card);
    let mut card = Card::new("Needs", "[needs]", Look::Declared);
    for f in &m.needs.features {
        card.lines.push(Line::new(f, "feature"));
    }
    for (what, n) in &m.needs.at_least {
        card.lines.push(Line::new(what, format!("at least {n}")));
    }
    cards.push(card);
    let mut card = Card::new("Capabilities", "[capabilities]", Look::Declared);
    for n in &m.capabilities.network {
        card.lines.push(Line::new("network", n));
    }
    if m.capabilities.process {
        card.lines.push(Line::new("process", "starts processes"));
    }
    cards.push(card);
    let mut card = Card::new("Combiners", "[combiners]", Look::Declared);
    for (name, c) in &m.combiners {
        let laws: Vec<&str> = c.laws.iter().map(|l| l.as_str()).collect();
        let laws = if laws.is_empty() {
            "in a fixed order".to_string()
        } else {
            laws.join(", ")
        };
        card.lines.push(Line::new(name, laws));
    }
    cards.push(card);
    cards.retain(|c| !c.lines.is_empty());
    cards
}

/// A card for each interface of another service it imports, with the
/// functions it calls and the services given that export it, and one for
/// what the kernel interfaces reach.
fn calls(s: &Service, directory: &Directory) -> Vec<Card> {
    let mut cards = Vec::new();
    for i in s.calls() {
        let mut card = Card::new(&i.name, "", Look::Elsewhere);
        // A service may export what it imports, as one that wraps another
        // does; it never calls itself through it.
        let exporters: Vec<&String> = directory
            .exporters(&i.name)
            .iter()
            .filter(|id| id.as_str() != s.id())
            .collect();
        if exporters.is_empty() {
            card.lines
                .push(Line::muted("exported by a package not given"));
        } else {
            card.lines.extend(
                exporters
                    .iter()
                    .map(|id| Line::muted(format!("exported by {id}"))),
            );
        }
        if i.functions.is_empty() {
            card.lines.push(Line::new(TYPES_ONLY, ""));
        }
        card.lines
            .extend(i.functions.iter().map(|f| Line::new(function_name(f), "")));
        cards.push(card);
    }
    for (short, title) in reaches() {
        if s.imports_platform(short) {
            let mut card = Card::new(title, "", Look::Elsewhere);
            card.lines
                .push(Line::muted(format!("through noxerve:platform/{short}")));
            cards.push(card);
        }
    }
    cards
}

/// The kernel interfaces that reach other services, and what each reaches.
/// `dynamic` calls any service by its id, which no package declares ahead.
pub(crate) fn reaches() -> [(&'static str, &'static str); 2] {
    [
        ("dynamic", "Any service by its id"),
        ("manage", "The service manager"),
    ]
}
