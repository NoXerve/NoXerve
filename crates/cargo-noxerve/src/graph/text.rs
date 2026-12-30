//! The graph as a list of lines, for `--text`: the same cards the drawing
//! shows, each a line with its lines nested under it.

use super::cards::{self, Card, Directory};
use super::facts::Service;
use super::svg::clean;
use super::system::System;

/// The listing of one service.
pub(crate) fn service(s: &Service, directory: &Directory) -> String {
    let mut out = String::new();
    card(&mut out, 0, &cards::service_card(s));
    let above = cards::above(s);
    let below = cards::below(s, directory);
    for section in above.iter().chain(&below) {
        out.push_str(&format!("  - {}\n", section.title));
        for c in &section.cards {
            card(&mut out, 2, c);
        }
    }
    out
}

/// The listing of the calls between `services`.
pub(crate) fn system(services: &[Service], directory: &Directory) -> String {
    let mut out = String::from("- The calls between the services\n");
    let sentences = System::of(services, directory).sentences();
    if sentences.is_empty() {
        out.push_str("  - none\n");
    }
    for sentence in sentences {
        out.push_str(&format!("  - {}\n", join(&sentence, "")));
    }
    out
}

fn card(out: &mut String, depth: usize, c: &Card) {
    let indent = "  ".repeat(depth);
    out.push_str(&format!("{indent}- {}\n", join(&c.title, &c.note)));
    for line in &c.lines {
        out.push_str(&format!("{indent}  - {}\n", join(&line.text, &line.note)));
    }
}

/// A line of the listing, with each character [`clean`] replaces replaced.
fn join(text: &str, note: &str) -> String {
    let line = if note.is_empty() {
        text.to_string()
    } else {
        format!("{text}, {note}")
    };
    line.chars().map(clean).collect()
}
