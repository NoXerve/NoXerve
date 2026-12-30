//! The layout of a graph: layers of blocks from top to bottom, each layer
//! centred, and edges from one layer to the next. A service's graph has a
//! layer for who may call it, one for what it exports, its own card, and a
//! layer of what it imports, declares and calls. The system graph puts each
//! service on the layer below the deepest service that calls it, and an
//! edge that skips a layer goes around the cards, in a lane to their right.

use super::cards::{self, Card, Directory, Section};
use super::facts::Service;
use super::svg::{self, Svg};
use super::system::System;

/// The space around the drawing.
const MARGIN: i32 = 20;
/// The space between two cards of a section.
const CARD_GAP: i32 = 12;
/// The space between a section's frame and its cards.
const SECTION_PAD: i32 = 14;
/// The height of a section's label, above its cards.
const SECTION_LABEL: i32 = 32;
/// The space between two blocks of a layer.
const BLOCK_GAP: i32 = 24;
/// The space between the layers of a service's graph.
const SERVICE_GAP: i32 = 40;
/// The space between the layers of the system graph, which holds the
/// labels of its edges.
const SYSTEM_GAP: i32 = 76;
/// The space between the lanes of the edges that skip a layer, and between
/// the first lane and the cards.
const LANE_GAP: i32 = 18;
/// The sweeps that order each layer of the system graph by the places of
/// its neighbours.
const SWEEPS: usize = 4;

/// A block of a layer: a card, or a framed section of cards.
enum Block<'a> {
    Card(&'a Card),
    Section(&'a Section),
}

/// Where a block is drawn.
#[derive(Clone, Copy)]
struct Placed {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Placed {
    fn top(self) -> (i32, i32) {
        (self.x + self.w / 2, self.y)
    }

    fn bottom(self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h)
    }
}

impl Block<'_> {
    fn size(&self) -> (i32, i32) {
        match self {
            Block::Card(card) => svg::card_size(card),
            Block::Section(section) => {
                let (cols, rows) = grid(section);
                let inner = cols.iter().sum::<i32>() + CARD_GAP * (cols.len() as i32 - 1);
                let label = svg::width(section.title, 13, true);
                let w = inner.max(label) + 2 * SECTION_PAD;
                let h = SECTION_LABEL
                    + rows.iter().sum::<i32>()
                    + CARD_GAP * (rows.len() as i32 - 1)
                    + SECTION_PAD;
                (w, h)
            }
        }
    }

    fn draw(&self, out: &mut Svg, at: Placed) {
        match self {
            Block::Card(card) => out.card(card, at.x, at.y, at.w),
            Block::Section(section) => {
                out.frame(at.x, at.y, at.w, at.h, section.title);
                let (cols, rows) = grid(section);
                let inner = cols.iter().sum::<i32>() + CARD_GAP * (cols.len() as i32 - 1);
                let left = at.x + (at.w - inner) / 2;
                for (i, card) in section.cards.iter().enumerate() {
                    let (col, row) = (i % cols.len(), i / cols.len());
                    let x = left + cols[..col].iter().sum::<i32>() + CARD_GAP * col as i32;
                    let y = at.y
                        + SECTION_LABEL
                        + rows[..row].iter().sum::<i32>()
                        + CARD_GAP * row as i32;
                    out.card(card, x, y, cols[col]);
                }
            }
        }
    }
}

/// The widths of the columns of a section's cards and the heights of its
/// rows: up to three cards side by side, then as many columns as rows.
fn grid(section: &Section) -> (Vec<i32>, Vec<i32>) {
    let n = section.cards.len().max(1);
    let columns = if n <= 3 {
        n
    } else {
        (1..n).find(|c| c * c >= n).unwrap_or(n)
    };
    let mut cols = vec![0; columns];
    let mut rows = vec![0; n.div_ceil(columns)];
    for (i, card) in section.cards.iter().enumerate() {
        let (w, h) = svg::card_size(card);
        cols[i % columns] = cols[i % columns].max(w);
        rows[i / columns] = rows[i / columns].max(h);
    }
    (cols, rows)
}

/// Places `layers` from top to bottom, `gap` apart, each centred: the
/// drawing's width and height, and where each block goes.
fn place(layers: &[Vec<Block>], gap: i32) -> (i32, i32, Vec<Vec<Placed>>) {
    let sizes: Vec<Vec<(i32, i32)>> = layers
        .iter()
        .map(|l| l.iter().map(Block::size).collect())
        .collect();
    let row_width = |row: &Vec<(i32, i32)>| {
        row.iter().map(|(w, _)| w).sum::<i32>() + BLOCK_GAP * (row.len() as i32 - 1).max(0)
    };
    let width = sizes.iter().map(row_width).max().unwrap_or(0) + 2 * MARGIN;
    let mut y = MARGIN;
    let mut placed = Vec::new();
    for row in &sizes {
        let mut x = (width - row_width(row)) / 2;
        let mut layer = Vec::new();
        for &(w, h) in row {
            layer.push(Placed { x, y, w, h });
            x += w + BLOCK_GAP;
        }
        y += row.iter().map(|(_, h)| *h).max().unwrap_or(0) + gap;
        placed.push(layer);
    }
    (width, y - gap + MARGIN, placed)
}

/// The graph of one service, as SVG.
pub(crate) fn service(s: &Service, directory: &Directory) -> String {
    let above = cards::above(s);
    let card = cards::service_card(s);
    let below = cards::below(s, directory);
    let mut layers: Vec<Vec<Block>> = above.iter().map(|sec| vec![Block::Section(sec)]).collect();
    layers.push(vec![Block::Card(&card)]);
    if !below.is_empty() {
        layers.push(below.iter().map(Block::Section).collect());
    }
    let (width, height, placed) = place(&layers, SERVICE_GAP);
    let mut out = Svg::new(width, height, &service_title(s, &above, &below));
    for pair in placed.windows(2) {
        for a in &pair[0] {
            for b in &pair[1] {
                out.edge(a.bottom(), b.top(), false);
            }
        }
    }
    for (layer, row) in layers.iter().zip(&placed) {
        for (block, &at) in layer.iter().zip(row) {
            block.draw(&mut out, at);
        }
    }
    out.finish()
}

/// What the graph of `s` shows, in sentences, for its `<title>`.
fn service_title(s: &Service, above: &[Section], below: &[Section]) -> String {
    let svc = &s.manifest.service;
    let mut title = format!(
        "The architecture of {}, {} {}, in {} mode.",
        svc.name, svc.id, svc.version, svc.mode
    );
    for section in above.iter().chain(below) {
        let names: Vec<&str> = section.cards.iter().map(|c| c.title.as_str()).collect();
        title.push_str(&format!(" {}, {}.", section.title, names.join("; ")));
    }
    title
}

/// The graph of the calls between `services`, as SVG.
pub(crate) fn system(services: &[Service], directory: &Directory) -> String {
    let system = System::of(services, directory);
    let n = system.nodes.len();
    let mut callees = vec![Vec::new(); n];
    let mut callers = vec![Vec::new(); n];
    for e in &system.edges {
        callees[e.from].push(e.to);
        callers[e.to].push(e.from);
    }
    let layer = layers(&callees);
    let rows = order(&layer, &callers, &callees);
    let mut pos = vec![0; n];
    for row in &rows {
        for (i, &v) in row.iter().enumerate() {
            pos[v] = i;
        }
    }
    let blocks: Vec<Vec<Block>> = rows
        .iter()
        .map(|row| row.iter().map(|&v| Block::Card(&system.nodes[v])).collect())
        .collect();
    let (mut width, mut height, placed) = place(&blocks, SYSTEM_GAP);
    // An edge that skips a layer goes around the cards, in a lane of its
    // own to the right of them all, and turns into its lane below the
    // whole row it leaves, or above it when it goes up. Its labels sit in
    // its lane, each below any other lane's labels it would overlap.
    let right = placed
        .iter()
        .flatten()
        .map(|p| p.x + p.w)
        .max()
        .unwrap_or(0);
    let top = |l: usize| placed[l].iter().map(|p| p.y).min().unwrap_or(0);
    let bottom = |l: usize| placed[l].iter().map(|p| p.y + p.h).max().unwrap_or(0);
    let mut lanes = 0;
    let mut taken: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut routes = Vec::new();
    for e in &system.edges {
        let (from, to) = (layer[e.from], layer[e.to]);
        let a = placed[from][pos[e.from]];
        let b = placed[to][pos[e.to]];
        let down = to > from;
        let (start, end) = if down {
            (a.bottom(), b.top())
        } else {
            (a.top(), b.bottom())
        };
        if to.abs_diff(from) <= 1 {
            let mid = ((start.0 + end.0) / 2, (start.1 + end.1) / 2);
            routes.push((vec![start, end], !down, mid, &e.labels));
            continue;
        }
        lanes += 1;
        let lane = right + LANE_GAP * lanes;
        let turn = SYSTEM_GAP / 4;
        let (leave, arrive) = if down {
            (bottom(from) + turn, top(to) - turn)
        } else {
            (top(from) - turn, bottom(to) + turn)
        };
        let points = vec![
            start,
            (start.0, leave),
            (lane, leave),
            (lane, arrive),
            (end.0, arrive),
            end,
        ];
        let (label_w, label_h) = svg::label_size(&e.labels);
        let x0 = lane - label_w / 2;
        let x1 = x0 + label_w;
        let mut y = (leave + arrive) / 2 - label_h / 2;
        while let Some(below) = taken
            .iter()
            .filter(|r| x0 < r.2 && r.0 < x1 && y < r.3 && r.1 < y + label_h)
            .map(|r| r.3 + LANE_GAP / 3)
            .max()
        {
            y = below;
        }
        taken.push((x0, y, x1, y + label_h));
        width = width.max(x1 + MARGIN);
        height = height.max(y + label_h + MARGIN);
        routes.push((points, !down, (lane, y + label_h / 2), &e.labels));
    }
    let mut title = format!(
        "The calls between {}.",
        system.names[..services.len()].join(", ")
    );
    for sentence in system.sentences() {
        title.push_str(&format!(" {sentence}."));
    }
    let mut out = Svg::new(width, height, &title);
    for (points, back, _, _) in &routes {
        match points.as_slice() {
            [start, end] => out.edge(*start, *end, *back),
            points => out.route(points, *back),
        }
    }
    for (block, at) in blocks.iter().flatten().zip(placed.iter().flatten()) {
        block.draw(&mut out, *at);
    }
    for (_, _, at, labels) in routes {
        out.label(at, labels);
    }
    out.finish()
}

/// The layer of each node, given the nodes each calls, which is one below
/// the deepest node that calls it, over the calls that remain once each call
/// that closes a cycle is left out. The calls a depth-first walk in the
/// order of the nodes finds going back to a node it is still in are the
/// ones left out.
fn layers(callees: &[Vec<usize>]) -> Vec<usize> {
    let n = callees.len();
    // 0: not reached yet, 1: on the walk's path, 2: done.
    let mut state = vec![0u8; n];
    let mut kept = vec![Vec::new(); n];
    let mut into = vec![0usize; n];
    for root in 0..n {
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        let mut path = vec![(root, 0)];
        while let Some(&(v, i)) = path.last() {
            if let Some(&w) = callees[v].get(i) {
                path.last_mut().expect("a node on the path").1 += 1;
                if state[w] != 1 {
                    kept[v].push(w);
                    into[w] += 1;
                }
                if state[w] == 0 {
                    state[w] = 1;
                    path.push((w, 0));
                }
            } else {
                state[v] = 2;
                path.pop();
            }
        }
    }
    // The calls kept have no cycle, so take the nodes in a topological order,
    // the first in the order of the nodes among those ready, and put each
    // callee below its caller.
    let mut layer = vec![0; n];
    let mut ready: std::collections::BTreeSet<usize> = (0..n).filter(|&v| into[v] == 0).collect();
    while let Some(v) = ready.pop_first() {
        for &w in &kept[v] {
            layer[w] = layer[w].max(layer[v] + 1);
            into[w] -= 1;
            if into[w] == 0 {
                ready.insert(w);
            }
        }
    }
    layer
}

/// The nodes of each layer in order: first in the order of the nodes, then
/// each sorted by the mean place of its callers in the layers above it,
/// then of its callees in the layers below it, in turn, the node's own
/// order breaking ties.
fn order(layer: &[usize], callers: &[Vec<usize>], callees: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let depth = layer.iter().max().map_or(0, |d| d + 1);
    let mut rows = vec![Vec::new(); depth];
    for (v, &l) in layer.iter().enumerate() {
        rows[l].push(v);
    }
    let mut pos = vec![0i64; layer.len()];
    for row in &rows {
        for (i, &v) in row.iter().enumerate() {
            pos[v] = i as i64;
        }
    }
    for sweep in 0..SWEEPS {
        let down = sweep % 2 == 0;
        let levels: Vec<usize> = if down {
            (1..depth).collect()
        } else {
            (0..depth.saturating_sub(1)).rev().collect()
        };
        for l in levels {
            let mut keyed: Vec<(i64, usize)> = rows[l]
                .iter()
                .map(|&v| {
                    let near: Vec<i64> = if down { &callers[v] } else { &callees[v] }
                        .iter()
                        .filter(|&&u| if down { layer[u] < l } else { layer[u] > l })
                        .map(|&u| pos[u] * 1000)
                        .collect();
                    let key = if near.is_empty() {
                        pos[v] * 1000
                    } else {
                        near.iter().sum::<i64>() / near.len() as i64
                    };
                    (key, v)
                })
                .collect();
            keyed.sort();
            rows[l] = keyed.into_iter().map(|(_, v)| v).collect();
            for (i, &v) in rows[l].iter().enumerate() {
                pos[v] = i as i64;
            }
        }
    }
    rows
}
