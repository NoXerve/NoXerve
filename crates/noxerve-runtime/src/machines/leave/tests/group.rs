//! The `leave` machine among model workers, under random schedules: links
//! open late, hold frames back and close; workers crash, start again with
//! empty maps, leave the view and come back, and leave the group too. The
//! model carries out what the machine gives as the mesh does
//! (`mesh/leave.rs`), each piece of it at any later moment.
//!
//! The promise: if the leave ends with a worker that holds the maps, one
//! start of that worker showed for every map, while it stayed, that it
//! holds each entry.

use super::*;

const MAPS: [&str; 3] = ["a", "b", "c"];
const OTHERS: [WorkerId; 3] = [2, 3, 4];

type Entries = BTreeSet<u64>;

/// What one attempt asked: each question's map, with what its answer showed
/// to be missing.
type Questions = BTreeMap<u64, (String, Entries)>;

/// One random choice after another.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }

    fn some(&mut self, of: u64) -> Entries {
        (0..of).filter(|_| self.below(2) == 0).collect()
    }
}

/// A frame between the leaver and another worker.
#[derive(Clone, Debug)]
enum Frame {
    /// `map-delta`.
    Entries(String, Entries),
    /// `map-hand-over`.
    Question(String, u64),
    /// `map-held`, with the copy in place of its digest.
    Held(String, u64, Entries),
    /// `map-leaving`.
    Leaving(u64),
}

/// One start of another worker.
#[derive(Clone, Debug, Default)]
struct Start {
    leaves: bool,
    holds: BTreeMap<String, Entries>,
    /// What it held of each map when it last answered that it stays.
    showed: BTreeMap<String, Entries>,
}

/// A link to one start of a worker.
#[derive(Debug)]
struct Link {
    to: WorkerId,
    start: usize,
    open: bool,
    there: VecDeque<Frame>,
    back: VecDeque<Frame>,
}

/// Something under way at the leaver, which happens at some later moment.
#[derive(Debug)]
enum Task {
    Carry(Output),
    Step(Input),
}

/// How answers are taken for what the leaver asked.
#[derive(Clone, Copy, PartialEq)]
enum Rule {
    /// An answer is to the question it names.
    Numbered,
    /// A planted bug: an answer is to the newest question about its map.
    NewestOfTheMap,
}

struct Group {
    rng: Rng,
    rule: Rule,
    machine: Leave,
    mine: BTreeMap<String, Entries>,
    /// Every start of each worker; only the last one can be up.
    starts: BTreeMap<WorkerId, Vec<Start>>,
    up: BTreeSet<WorkerId>,
    links: Vec<Link>,
    /// The attempts as the driver keeps them: the link and the questions.
    asked: BTreeMap<u64, (usize, Questions)>,
    tasks: Vec<Task>,
    over: Option<Option<WorkerId>>,
    /// How often, of 100 events, something goes wrong.
    faults: usize,
}

impl Group {
    fn new(seed: u64, rule: Rule) -> Self {
        let mut rng = Rng::new(seed);
        let maps = 1 + rng.below(MAPS.len());
        let mine: BTreeMap<String, Entries> = MAPS[..maps]
            .iter()
            .map(|m| (m.to_string(), (0..1 + rng.below(4) as u64).collect()))
            .collect();
        let mut group = Self {
            rng,
            rule,
            machine: Leave::default(),
            mine,
            starts: BTreeMap::new(),
            up: BTreeSet::new(),
            links: Vec::new(),
            asked: BTreeMap::new(),
            tasks: Vec::new(),
            over: None,
            faults: [1, 3, 10, 25][seed as usize % 4],
        };
        for w in OTHERS {
            group.start(w);
        }
        let width = 1 + group.rng.below(2);
        group.step(Input::Start {
            maps: group.mine.keys().cloned().collect(),
            workers: OTHERS.to_vec(),
            width,
        });
        group
    }

    /// A start of worker `w`, with a part of what the leaver holds.
    fn start(&mut self, w: WorkerId) {
        if self.up.insert(w) {
            let holds = self.mine.keys().cloned().map(|m| (m, self.rng.some(4)));
            let start = Start {
                holds: holds.collect(),
                ..Start::default()
            };
            self.starts.entry(w).or_default().push(start);
        }
    }

    fn step(&mut self, input: Input) {
        for o in super::step(&mut self.machine, input) {
            match o {
                Output::Over(holder) => {
                    assert!(self.over.replace(holder).is_none(), "over twice");
                }
                o => self.tasks.push(Task::Carry(o)),
            }
        }
    }

    /// Whether the promise holds, see the module documentation.
    fn keeps(&self) -> bool {
        let Some(Some(w)) = self.over else {
            return true;
        };
        self.starts[&w].iter().any(|start| {
            (self.mine.iter())
                .all(|(m, mine)| start.showed.get(m).is_some_and(|s| s.is_superset(mine)))
        })
    }

    fn close(&mut self, link: usize) {
        let l = &mut self.links[link];
        l.open = false;
        l.there.clear();
        l.back.clear();
        let lost: Vec<u64> = (self.asked.iter())
            .filter(|(_, (l, _))| *l == link)
            .map(|(&n, _)| n)
            .collect();
        for n in lost {
            self.asked.remove(&n);
            self.tasks.push(Task::Step(Input::Lost(n)));
        }
    }

    fn crash(&mut self, w: WorkerId) {
        self.up.remove(&w);
        for link in 0..self.links.len() {
            if self.links[link].to == w && self.links[link].open {
                self.close(link);
            }
        }
    }

    fn carry(&mut self, o: Output) {
        match o {
            Output::Ask {
                to,
                attempt,
                questions,
            } => {
                if !self.up.contains(&to) {
                    self.step(Input::Lost(attempt));
                    return;
                }
                let start = self.starts[&to].len() - 1;
                let pooled = self.links.iter().position(|l| l.open && l.to == to);
                let link = pooled.unwrap_or_else(|| {
                    self.links.push(Link {
                        to,
                        start,
                        open: true,
                        there: VecDeque::new(),
                        back: VecDeque::new(),
                    });
                    self.links.len() - 1
                });
                for (&n, map) in &questions {
                    let question = Frame::Question(map.clone(), n);
                    self.links[link].there.push_back(question);
                }
                let questions = questions.into_iter();
                let questions = questions.map(|(n, m)| (n, (m, Entries::new())));
                self.asked.insert(attempt, (link, questions.collect()));
            }
            Output::Tell { answered, next } => {
                let told = self.asked.values_mut().find_map(|(link, questions)| {
                    let (map, lacks) = questions.remove(&answered)?;
                    questions.insert(next, (map.clone(), Entries::new()));
                    Some((*link, map, lacks))
                });
                if let Some((link, map, lacks)) = told {
                    let there = &mut self.links[link].there;
                    there.push_back(Frame::Entries(map.clone(), lacks));
                    there.push_back(Frame::Question(map, next));
                }
            }
            Output::Over(_) => unreachable!("not a task"),
        }
    }

    /// The next frame on `link` reaches the other worker.
    fn arrives(&mut self, link: usize) {
        let l = &mut self.links[link];
        let Some(frame) = l.there.pop_front() else {
            return;
        };
        let start = &mut self.starts.get_mut(&l.to).expect("a start")[l.start];
        match frame {
            Frame::Entries(map, entries) => {
                if !start.leaves {
                    start.holds.entry(map).or_default().extend(entries);
                }
            }
            Frame::Question(_, n) if start.leaves => l.back.push_back(Frame::Leaving(n)),
            Frame::Question(map, n) => {
                let copy = start.holds[&map].clone();
                start.showed.insert(map.clone(), copy.clone());
                l.back.push_back(Frame::Held(map, n, copy));
            }
            Frame::Held(..) | Frame::Leaving(_) => unreachable!("an answer"),
        }
    }

    /// The next answer on `link` reaches the leaver.
    fn answered(&mut self, link: usize) {
        let from = self.links[link].to;
        let Some(frame) = self.links[link].back.pop_front() else {
            return;
        };
        let input = match frame {
            Frame::Held(map, mut question, copy) => {
                let here = self.asked.values_mut().filter(|(l, _)| *l == link);
                let mut here = here.flat_map(|(_, questions)| questions.iter_mut());
                let found = match self.rule {
                    Rule::Numbered => here.find(|(n, _)| **n == question),
                    Rule::NewestOfTheMap => here.filter(|(_, (m, _))| *m == map).last(),
                };
                let Some((_, (_, lacks))) = found else {
                    return;
                };
                *lacks = self.mine[&map].difference(&copy).copied().collect();
                let equal = lacks.is_empty();
                if self.rule == Rule::NewestOfTheMap
                    && let Some(asked) = self.machine.asked.get(&from)
                    && let Some((&n, _)) = asked.open.iter().find(|(_, (m, _))| *m == map)
                {
                    question = n;
                }
                answer(from, question, equal)
            }
            Frame::Leaving(question) => Input::Leaves { from, question },
            Frame::Entries(..) | Frame::Question(..) => unreachable!("no answer"),
        };
        self.tasks.push(Task::Step(input));
    }

    fn task(&mut self) {
        if !self.tasks.is_empty() {
            let i = self.rng.below(self.tasks.len());
            match self.tasks.swap_remove(i) {
                Task::Carry(o) => self.carry(o),
                Task::Step(input) => self.step(input),
            }
        }
    }

    /// Something happens: a frame moves, or a task of the leaver goes on,
    /// or, if `faults`, something goes wrong.
    fn happens(&mut self, faults: bool) {
        let w = OTHERS[self.rng.below(OTHERS.len())];
        let link = self.rng.below(self.links.len().max(1));
        let open = self.links.get(link).is_some_and(|l| l.open);
        if !faults || self.rng.below(100) >= self.faults {
            match self.rng.below(10) {
                0..4 => self.task(),
                4..6 if open => self.arrives(link),
                6..9 if open => self.answered(link),
                9 => self.step(Input::Round),
                _ => {}
            }
            return;
        }
        match self.rng.below(10) {
            0 | 1 if open => self.close(link),
            2 => self.crash(w),
            3 | 4 => self.start(w),
            // The view learns of it whenever it does.
            5 | 6 => self.step(Input::Gone(w)),
            7 | 8 => self.step(Input::Joined(w)),
            9 if self.up.contains(&w) => {
                let last = self.starts.get_mut(&w).expect("a start").last_mut();
                last.expect("a start").leaves = true;
            }
            _ => {}
        }
    }
}

/// Runs a group for each seed, `events` of them with faults. Returns how
/// often a worker was said to hold the maps, and how often that was wrong.
fn runs(seeds: std::ops::Range<u64>, rule: Rule, events: usize) -> (usize, usize) {
    let (mut taken, mut wrong) = (0, 0);
    for seed in seeds {
        let mut group = Group::new(seed, rule);
        for event in 0..20_000 {
            if group.over.is_some() {
                break;
            }
            // Once nothing more goes wrong, the leave ends.
            group.happens(event < events);
        }
        let over = group.over.unwrap_or_else(|| panic!("seed {seed}: no end"));
        taken += usize::from(over.is_some());
        wrong += usize::from(!group.keeps());
    }
    (taken, wrong)
}

#[test]
fn a_worker_said_to_hold_the_maps_holds_them() {
    // Without faults, some worker always takes the maps.
    assert_eq!(runs(0..400, Rule::Numbered, 0), (400, 0));
    let (taken, wrong) = runs(0..20_000, Rule::Numbered, 400);
    assert_eq!(wrong, 0);
    assert!((5_000..19_500).contains(&taken), "{taken} of 20,000");
}

#[test]
fn an_answer_taken_for_the_newest_question_is_found() {
    let (taken, wrong) = runs(0..20_000, Rule::NewestOfTheMap, 400);
    assert!(wrong > 0, "none of {taken} was wrong");
}
