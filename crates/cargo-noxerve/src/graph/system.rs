//! The system graph of several services: each service a node, and an edge
//! for each service that calls another, labelled by the interfaces it
//! calls it through. What no service given exports, and what the kernel
//! interfaces reach, are nodes of their own.

use std::collections::BTreeMap;

use super::cards::{self, Card, Directory, Line, Look};
use super::facts::Service;

/// The nodes and edges of the system.
pub(crate) struct System {
    /// The nodes: the services, sorted by id, then the others in the order
    /// the services first reach them.
    pub(crate) nodes: Vec<Card>,
    /// How the text listing names each node.
    pub(crate) names: Vec<String>,
    /// The calls, sorted by caller, then callee.
    pub(crate) edges: Vec<Edge>,
}

/// One service calling another node.
pub(crate) struct Edge {
    pub(crate) from: usize,
    pub(crate) to: usize,
    /// The interfaces it calls through, sorted.
    pub(crate) labels: Vec<String>,
}

impl System {
    /// The system of `services`, sorted by id.
    pub(crate) fn of(services: &[Service], directory: &Directory) -> Self {
        let mut nodes: Vec<Card> = services.iter().map(node).collect();
        let mut names: Vec<String> = services.iter().map(|s| s.id().to_string()).collect();
        let index: BTreeMap<&str, usize> = services
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id(), i))
            .collect();
        let mut others: BTreeMap<String, usize> = BTreeMap::new();
        let mut other = |key: &str, card: Card, name: String| -> usize {
            *others.entry(key.to_string()).or_insert_with(|| {
                nodes.push(card);
                names.push(name);
                nodes.len() - 1
            })
        };
        let mut edges: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
        for (i, s) in services.iter().enumerate() {
            // An interface imported for its types alone is no call.
            for import in s.calls().filter(|c| !c.functions.is_empty()) {
                let exporters: Vec<usize> = directory
                    .exporters(&import.name)
                    .iter()
                    .map(|id| index[id.as_str()])
                    .filter(|&t| t != i)
                    .collect();
                let targets = if exporters.is_empty() {
                    let mut card = Card::new(&import.name, "", Look::Elsewhere);
                    card.lines
                        .push(Line::muted("exported by a package not given"));
                    let name = format!("a service not given that exports {}", import.name);
                    vec![other(&format!("exporter:{}", import.name), card, name)]
                } else {
                    exporters
                };
                for t in targets {
                    edges.entry((i, t)).or_default().push(import.name.clone());
                }
            }
            for (short, title) in cards::reaches() {
                if s.imports_platform(short) {
                    let mut card = Card::new(title, "", Look::Elsewhere);
                    card.lines
                        .push(Line::muted(format!("through noxerve:platform/{short}")));
                    let t = other(&format!("reach:{short}"), card, title.to_lowercase());
                    edges.entry((i, t)).or_default().push(short.to_string());
                }
            }
        }
        let edges = edges
            .into_iter()
            .map(|((from, to), mut labels)| {
                labels.sort();
                labels.dedup();
                Edge { from, to, labels }
            })
            .collect();
        Self {
            nodes,
            names,
            edges,
        }
    }

    /// Each call as a sentence, for the text listing and the drawing's
    /// title.
    pub(crate) fn sentences(&self) -> Vec<String> {
        self.edges
            .iter()
            .map(|e| {
                format!(
                    "{} calls {} through {}",
                    self.names[e.from],
                    self.names[e.to],
                    e.labels.join(", ")
                )
            })
            .collect()
    }
}

/// The node of a service: its name and version, its id, its mode and what
/// it exports.
fn node(s: &Service) -> Card {
    let svc = &s.manifest.service;
    let mut card = Card::new(&svc.name, &svc.version, Look::Service);
    card.lines.push(Line::muted(&svc.id));
    card.lines.push(Line::new(format!("{} mode", svc.mode), ""));
    card.lines
        .extend(s.exports.iter().map(|e| Line::new(&e.name, "")));
    card
}
