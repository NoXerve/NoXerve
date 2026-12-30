//! The pieces a graph is drawn with, in the style of the figures in `imgs/`:
//! opaque white cards with a coloured header band over a transparent page,
//! and frames, edges and labels in a grey that reads on a light page and on
//! a dark one. Every coordinate is a whole number and every width comes
//! from a table of character widths, so one input gives the same bytes on
//! every machine.

use super::cards::{Card, Look};

/// The font of the figures.
const FONT: &str = "-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif";
/// Text on a white card.
const INK: &str = "#1f2328";
/// Outlines of cards, and text on a light band.
const DARK: &str = "#303434";
/// Frames, edges and their labels: readable on a light page and a dark one.
pub(crate) const MUTED: &str = "#8c959f";
/// Secondary text on a white card.
const SOFT: &str = "#6e7781";
const WHITE: &str = "#ffffff";
const AMBER: &str = "#f8c02c";
const PALE: &str = "#fdefc4";
const ORANGE: &str = "#fc9c18";
const GREY: &str = "#d5d8dc";

/// The height of a card's header band.
const HEADER: i32 = 26;
/// The distance between two lines of a card.
const LINE: i32 = 17;
/// The space between a card's edge and its text.
const PAD: i32 = 10;
/// The narrowest card.
const MIN_CARD: i32 = 150;
/// The longest text a card shows; longer text ends with an ellipsis.
const MAX_CHARS: usize = 64;

/// An SVG document being written.
pub(crate) struct Svg {
    out: String,
}

impl Svg {
    /// A document of `width` by `height`, described by `title`.
    pub(crate) fn new(width: i32, height: i32, title: &str) -> Self {
        let mut out = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" \
             width=\"{width}\" height=\"{height}\" font-family=\"{FONT}\">\n"
        );
        out.push_str(&format!("<title>{}</title>\n", escape(title)));
        out.push_str(&format!(
            "<defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" \
             markerWidth=\"7\" markerHeight=\"7\" orient=\"auto\">\
             <path d=\"M0,1 L9,5 L0,9 z\" fill=\"{MUTED}\"/></marker></defs>\n"
        ));
        Self { out }
    }

    /// The finished document.
    pub(crate) fn finish(mut self) -> String {
        self.out.push_str("</svg>\n");
        self.out
    }

    fn push(&mut self, element: String) {
        self.out.push_str(&element);
        self.out.push('\n');
    }

    /// A line of text. `anchor` is `start`, `middle` or `end`.
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, x: i32, y: i32, size: i32, fill: &str, anchor: &str, bold: bool, s: &str) {
        let weight = if bold { " font-weight=\"600\"" } else { "" };
        let anchor = if anchor == "start" {
            String::new()
        } else {
            format!(" text-anchor=\"{anchor}\"")
        };
        self.push(format!(
            "<text x=\"{x}\" y=\"{y}\" font-size=\"{size}\" fill=\"{fill}\"{anchor}{weight}>{}</text>",
            escape(&shorten(s))
        ));
    }

    /// A frame around a group of cards, with its label at the top.
    pub(crate) fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, label: &str) {
        self.push(format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"10\" fill=\"none\" \
             stroke=\"{MUTED}\" stroke-width=\"1.5\"/>"
        ));
        self.text(x + w / 2, y + 21, 13, MUTED, "middle", true, label);
    }

    /// An edge from `(x1, y1)` to `(x2, y2)`, ending in an arrow, curved
    /// so that it leaves and arrives upright. A dashed edge goes against
    /// the order of the layers.
    pub(crate) fn edge(&mut self, (x1, y1): (i32, i32), (x2, y2): (i32, i32), dashed: bool) {
        let mid = (y1 + y2) / 2;
        let dash = if dashed {
            " stroke-dasharray=\"5 3\""
        } else {
            ""
        };
        self.push(format!(
            "<path d=\"M{x1},{y1} C{x1},{mid} {x2},{mid} {x2},{y2}\" fill=\"none\" \
             stroke=\"{MUTED}\" stroke-width=\"1.5\"{dash} marker-end=\"url(#arrow)\"/>"
        ));
    }

    /// An edge through `points`, in straight lines, ending in an arrow, for
    /// one that goes around the cards. A dashed edge goes against the order of
    /// the layers.
    pub(crate) fn route(&mut self, points: &[(i32, i32)], dashed: bool) {
        let mut d = String::new();
        for (i, (x, y)) in points.iter().enumerate() {
            d.push_str(&format!("{}{x},{y}", if i == 0 { "M" } else { " L" }));
        }
        let dash = if dashed {
            " stroke-dasharray=\"5 3\""
        } else {
            ""
        };
        self.push(format!(
            "<path d=\"{d}\" fill=\"none\" stroke=\"{MUTED}\" stroke-width=\"1.5\"{dash} \
             marker-end=\"url(#arrow)\"/>"
        ));
    }

    /// The labels of an edge, one per line, on a white box centred on
    /// `(x, y)`.
    pub(crate) fn label(&mut self, (x, y): (i32, i32), labels: &[String]) {
        let (w, h) = label_size(labels);
        let top = y - h / 2;
        self.push(format!(
            "<rect x=\"{}\" y=\"{top}\" width=\"{w}\" height=\"{h}\" rx=\"4\" fill=\"{WHITE}\" \
             stroke=\"{MUTED}\" stroke-width=\"1\"/>",
            x - w / 2
        ));
        for (i, l) in labels.iter().enumerate() {
            self.text(x, top + 14 + 14 * i as i32, 10, INK, "middle", false, l);
        }
    }

    /// `card` at `(x, y)`, `w` wide.
    pub(crate) fn card(&mut self, card: &Card, x: i32, y: i32, w: i32) {
        let h = card_height(card);
        let (band, title, note) = colours(card.look);
        if card.lines.is_empty() {
            self.push(format!(
                "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"6\" fill=\"{band}\"/>"
            ));
        } else {
            self.push(format!(
                "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"6\" fill=\"{WHITE}\"/>"
            ));
            self.push(format!(
                "<path d=\"M{x},{} v-{} a6,6 0 0 1 6,-6 h{} a6,6 0 0 1 6,6 v{} z\" fill=\"{band}\"/>",
                y + HEADER,
                HEADER - 6,
                w - 12,
                HEADER - 6
            ));
        }
        self.text(x + PAD, y + 17, 12, title, "start", true, &card.title);
        if !card.note.is_empty() {
            self.text(x + w - PAD, y + 17, 11, note, "end", false, &card.note);
        }
        for (i, line) in card.lines.iter().enumerate() {
            let base = y + HEADER + 16 + LINE * i as i32;
            let fill = if line.muted { SOFT } else { INK };
            self.text(x + PAD, base, 11, fill, "start", false, &line.text);
            if !line.note.is_empty() {
                self.text(x + w - PAD, base, 11, SOFT, "end", false, &line.note);
            }
        }
        let dash = if card.look == Look::Elsewhere {
            " stroke-dasharray=\"5 3\""
        } else {
            ""
        };
        self.push(format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"6\" fill=\"none\" \
             stroke=\"{DARK}\" stroke-width=\"1.5\"{dash}/>"
        ));
    }
}

/// The header band's fill, the title's and the note's, of each look.
fn colours(look: Look) -> (&'static str, &'static str, &'static str) {
    match look {
        Look::Service => (DARK, WHITE, GREY),
        Look::Export => (AMBER, DARK, DARK),
        Look::Feature | Look::Elsewhere => (PALE, DARK, SOFT),
        Look::Kernel => (ORANGE, DARK, DARK),
        Look::Declared => (GREY, DARK, SOFT),
        Look::Caller => (WHITE, DARK, SOFT),
    }
}

/// The width and height of `card`.
pub(crate) fn card_size(card: &Card) -> (i32, i32) {
    let mut w = PAD * 2 + width(&card.title, 12, true);
    if !card.note.is_empty() {
        w += 14 + width(&card.note, 11, false);
    }
    for line in &card.lines {
        let mut lw = PAD * 2 + width(&line.text, 11, false);
        if !line.note.is_empty() {
            lw += 16 + width(&line.note, 11, false);
        }
        w = w.max(lw);
    }
    (w.max(MIN_CARD), card_height(card))
}

fn card_height(card: &Card) -> i32 {
    match card.lines.len() {
        0 => HEADER,
        n => HEADER + LINE * n as i32 + 8,
    }
}

/// The width and height of the box of an edge's labels.
pub(crate) fn label_size(labels: &[String]) -> (i32, i32) {
    let w = labels
        .iter()
        .map(|l| width(l, 10, false))
        .max()
        .unwrap_or(0);
    (w + 12, 14 * labels.len() as i32 + 6)
}

/// The width of `s` at `size` pixels: a table of the widths of the
/// characters in a sans-serif font, in thousandths of the size, so that
/// every machine measures alike.
pub(crate) fn width(s: &str, size: i32, bold: bool) -> i32 {
    let thousandths: i32 = shorten(s)
        .chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | '(' | ')' | '[' | ']'
            | '{' | '}' | '/' => 300,
            'f' | 't' | 'r' | ' ' | '-' => 360,
            'm' | 'w' | '@' => 840,
            'M' | 'W' => 880,
            'A'..='Z' => 680,
            '0'..='9' => 560,
            _ if c.is_ascii() => 550,
            _ => 620,
        })
        .sum();
    let thousandths = if bold {
        thousandths * 106 / 100
    } else {
        thousandths
    };
    (thousandths * size + 999) / 1000
}

/// `s`, cut to [`MAX_CHARS`] characters with an ellipsis.
fn shorten(s: &str) -> String {
    if s.chars().count() <= MAX_CHARS {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(MAX_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// `c`, or U+FFFD for a control character, a bidirectional override or
/// isolate, or the noncharacter U+FFFE or U+FFFF, any of which would break
/// a line of the listing, make the SVG invalid, or show text in another
/// order than it is.
pub(crate) fn clean(c: char) -> char {
    match c {
        '\u{0}'..='\u{1f}'
        | '\u{7f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}'
        | '\u{fffe}'
        | '\u{ffff}' => '\u{fffd}',
        _ => c,
    }
}

/// `s` with the characters XML gives a meaning escaped, and each one
/// [`clean`] replaces replaced.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().map(clean) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}
