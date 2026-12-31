//! Every order of one catch-up over one link, over the real `pins` state
//! machine, the real rule of what a part of an answer names ([`Part`]) and
//! the real rule by which a worker keeps the questions it answered not
//! complete ([`KeptQuestions`]). Once nothing is on its way, the asker
//! waits for nobody.
//!
//! Worker 1 lost its state and asks workers 2 and 3 for their pins. The
//! model has one link from the asker to each worker, which carries its
//! frames in order both ways, unless a search lets the frames on the way
//! back be taken in any order. Other links of the asker to the holder show
//! only as they close, and carry nothing. A worker answers each question by a task of its own, and the
//! tasks end in any order, each with the answer its state gives as it ends.
//! It offers the pins it holds after the question's place, in order, to a
//! part, as the runtime's driver reads them, and keeps the last question of
//! each link whose answer was not complete, to answer it again once its
//! answer can be complete (a push). A list of workers is named as its
//! question comes.
//!
//! Worker 2 holds pins at three places. Worker 3 is not in its view at
//! first, and holds none. Its entry into 2's view turns the pin at the last
//! place, to a set without 2 that 3 is in, from named into left out, so
//! answers to the same question name fewer pins after it. Apart from that,
//! 2's first view comes to be complete at any step. The world closes
//! another link of 1 to 2 at most twice, and 1 asks again for what that
//! link carried; nothing went over it, so each time two copies of a
//! question are on their way at once. Each search runs with parts that hold
//! every pin, and with parts that hold one, which say `more`. Those are
//! the larger searches, which the protocol workflow runs in release.
//!
//! The model checks that the catch-up ends, and not what it learns. Worker
//! 3 holds no pin of its own set, so the pin that 2 leaves out once 3 is in
//! its view is one that nobody names, which no group whose workers keep
//! their state has. What a catch-up learns is checked by the searches of
//! first sets and of a lost set, and by the scripted tests of the `pins`
//! machine.
//!
//! A link keeps the order of its frames, and a catch-up does not rely on
//! it, as a search that lets answers overtake each other shows. The order
//! only spares questions.
//!
//! Not modelled are links that close and take what they carry, which the
//! growth simulations have, as a question asked again on the link that
//! opens is one more copy here, and starts, of the asker or of the others.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use noxerve_machine::Machine;
use noxerve_placement::WorkerId;

use super::pins::{
    Asked, Digests, Input, KeptQuestions, List, Object, Output, Part, PinnedSet, Pins, Place,
    Ranges, loss_tree_of,
};

/// The worker that catches up.
const ASKER: WorkerId = 1;

/// The worker whose answers change as the third enters its view.
const HOLDER: WorkerId = 2;

/// The third worker.
const THIRD: WorkerId = 3;

/// The id of the asker's listing, and its start.
const LISTING: u64 = 7;

/// The id of the one link to the asker, as each answerer knows it.
const LINK: u64 = 1;

/// How often the world closes another link of the asker to the holder.
const CLOSES: u8 = 2;

/// What a pin takes in a part.
const PIN: usize = 2;

/// What a part of one pin may take. A pin larger than a part has a part of
/// its own.
const ONE_PIN: usize = 1;

/// What a part that holds every pin may take.
const EVERY_PIN: usize = 1_000;

/// The most worlds a search visits before it gives up.
const LIMIT: usize = 2_000_000;

/// A question for pins after a place, and whether for all of them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Question {
    after: Option<Place>,
    all: bool,
}

/// What goes from the asker to a worker.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Ask {
    Pins(Question),
    Workers {
        universe: Option<Asked>,
        view: Option<Asked>,
    },
}

/// What goes back.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Reply {
    Pins {
        after: Option<Place>,
        pins: Vec<(Place, PinnedSet)>,
        more: bool,
        knows: Digests,
        complete: bool,
    },
    Workers {
        universe: Option<Ranges>,
        view: Option<Ranges>,
    },
}

/// A worker asked, and the link between it and the asker.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Answerer {
    pins: Pins,
    /// The pins it holds, by place.
    holds: Vec<(Place, PinnedSet)>,
    /// The questions it keeps, each by whether it asks for all pins.
    kept: KeptQuestions<bool>,
    /// The questions its tasks answer, and whether each is a push; sorted,
    /// as they end in any order.
    tasks: Vec<(Question, bool)>,
    /// What the link carries to it, and back.
    to: VecDeque<Ask>,
    back: VecDeque<Reply>,
}

/// One step of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// The first frame on the way to a worker comes.
    Ask(WorkerId),
    /// A task of a worker ends, and its answer goes.
    Answer(WorkerId, usize),
    /// A frame on the way back from a worker comes to the asker. It is the
    /// first, or any one when frames may overtake each other.
    Reply(WorkerId, usize),
    /// The third worker enters the holder's view.
    Enter,
    /// The holder's first view is complete.
    Complete,
    /// Another link of the asker to the holder closes.
    Close,
}

/// What a search lets a run do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Rules {
    /// What a part may take.
    budget: usize,
    /// Frames on the way back from a worker may overtake each other.
    reorder: bool,
}

/// A state of the run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct World {
    rules: Rules,
    asker: Pins,
    workers: BTreeMap<WorkerId, Answerer>,
    entered: bool,
    complete: bool,
    closes: u8,
    learned: bool,
}

/// Where the pin of key `k` of the register is.
fn at(k: u8) -> Place {
    (Object::Register("r".into()), vec![k])
}

fn answerer(me: WorkerId, view: &[WorkerId], holds: Vec<(Place, PinnedSet)>) -> Answerer {
    let mut pins = Pins::new(me, 1);
    pins.restore([1, 2, 3], false);
    pins.step(Input::View(view.to_vec()), &mut Vec::new());
    Answerer {
        pins,
        holds,
        kept: KeptQuestions::default(),
        tasks: Vec::new(),
        to: VecDeque::new(),
        back: VecDeque::new(),
    }
}

impl World {
    fn new(rules: Rules) -> Self {
        let set = |s: &[WorkerId]| PinnedSet::first(s.to_vec());
        let holds = vec![
            (at(0), set(&[2, 3])),
            (at(1), set(&[2, 3])),
            (at(2), set(&[1, 3])),
        ];
        let mut third = answerer(THIRD, &[1, 2, 3], Vec::new());
        third.pins.step(Input::Complete, &mut Vec::new());
        let mut asker = Pins::new(ASKER, LISTING);
        asker.restore([2, 3], true);
        asker.step(Input::View(vec![1, 2, 3]), &mut Vec::new());
        asker.step(Input::Complete, &mut Vec::new());
        let mut w = World {
            rules,
            asker,
            workers: BTreeMap::from([(HOLDER, answerer(HOLDER, &[1, 2], holds)), (THIRD, third)]),
            entered: false,
            complete: false,
            closes: CLOSES,
            learned: false,
        };
        let catch_up = Input::CatchUp {
            declares: true,
            members: vec![HOLDER, THIRD],
            lost: false,
        };
        w.give_asker(catch_up);
        w
    }

    /// Gives the asker `input`, and sends what it asks.
    fn give_asker(&mut self, input: Input) {
        let mut out = Vec::new();
        self.asker.step(input, &mut out);
        for o in out {
            match o {
                Output::Ask { to, after, all, .. } => {
                    let to = self.workers.get_mut(&to).expect("a worker");
                    to.to.push_back(Ask::Pins(Question { after, all }));
                }
                Output::AskWorkers {
                    to, universe, view, ..
                } => {
                    let to = self.workers.get_mut(&to).expect("a worker");
                    to.to.push_back(Ask::Workers { universe, view });
                }
                Output::Learned(_) => self.learned = true,
                _ => {}
            }
        }
    }

    /// Gives worker `id` `input`, and answers again what it pushes.
    fn give_worker(&mut self, id: WorkerId, input: Input) {
        let w = self.workers.get_mut(&id).expect("a worker");
        let mut out = Vec::new();
        w.pins.step(input, &mut out);
        for o in out {
            if let Output::Push(asker) = o {
                for (_, all, after) in w.kept.take(asker) {
                    w.tasks.push((Question { after, all }, true));
                }
                w.tasks.sort();
            }
        }
    }

    /// Worker `id` answers `question`, as the runtime's driver does.
    fn answer(&mut self, id: WorkerId, question: Question, pushed: bool) {
        let budget = self.rules.budget;
        let w = self.workers.get_mut(&id).expect("a worker");
        let p = &w.pins;
        let view = p.view_with(ASKER);
        let after = question.after.clone();
        let mut part = Part::new(id, ASKER, question.all, &view, after, budget);
        for (place, set) in &w.holds {
            if !part.offer(place.clone(), set.clone(), PIN) {
                break;
            }
        }
        let knows = p.digests(ASKER, loss_tree_of([]).digest());
        part.waits(!p.answers_in_full(ASKER));
        let (all, place) = (question.all, question.after.clone());
        let incomplete = w.kept.answered((ASKER, LINK), all, place, &part);
        let whole = part.whole();
        w.back.push_back(Reply::Pins {
            after: question.after.clone(),
            more: part.more(),
            complete: whole,
            pins: part.into_pins(),
            knows,
        });
        let answered = Input::Answered {
            asker: ASKER,
            view: knows.view,
            fresh: !pushed && question.after.is_none(),
            whole,
        };
        self.give_worker(id, answered);
        if incomplete {
            let (asker, start, lost) = (ASKER, LISTING, false);
            self.give_worker(id, Input::Incomplete { asker, start, lost });
        }
    }

    /// The steps that can come next.
    fn steps(&self) -> Vec<Step> {
        let mut steps = Vec::new();
        for (&id, w) in &self.workers {
            if !w.to.is_empty() {
                steps.push(Step::Ask(id));
            }
            for (i, task) in w.tasks.iter().enumerate() {
                if i == 0 || w.tasks[i - 1] != *task {
                    steps.push(Step::Answer(id, i));
                }
            }
            let ways = if self.rules.reorder { w.back.len() } else { 1 };
            for (i, frame) in w.back.iter().enumerate().take(ways) {
                if i == 0 || w.back[i - 1] != *frame {
                    steps.push(Step::Reply(id, i));
                }
            }
        }
        if !self.entered {
            steps.push(Step::Enter);
        }
        if !self.complete {
            steps.push(Step::Complete);
        }
        if self.closes > 0 {
            steps.push(Step::Close);
        }
        steps
    }

    fn take(&mut self, step: &Step) {
        match *step {
            Step::Ask(id) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                match w.to.pop_front().expect("a frame") {
                    Ask::Pins(question) => {
                        w.tasks.push((question, false));
                        w.tasks.sort();
                        self.give_worker(id, Input::Asked(ASKER));
                    }
                    Ask::Workers { universe, view } => {
                        let p = &w.pins;
                        let universe = universe.map(|a| p.ranges(List::Universe, ASKER, &a));
                        let view = view.map(|a| p.ranges(List::View, ASKER, &a));
                        w.back.push_back(Reply::Workers { universe, view });
                    }
                }
            }
            Step::Answer(id, i) => {
                let w = self.workers.get_mut(&id).expect("a worker");
                let (question, pushed) = w.tasks.remove(i);
                self.answer(id, question, pushed);
            }
            Step::Reply(from, i) => {
                let w = self.workers.get_mut(&from).expect("a worker");
                let input = match w.back.remove(i).expect("a frame") {
                    Reply::Pins {
                        after,
                        pins,
                        more,
                        knows,
                        complete,
                    } => Input::Listed {
                        id: LISTING,
                        from,
                        start: 1,
                        after,
                        pins,
                        more,
                        knows,
                        complete,
                        lost: false,
                    },
                    Reply::Workers { universe, view } => Input::Workers {
                        id: LISTING,
                        from,
                        universe,
                        view,
                        losses: None,
                    },
                };
                self.give_asker(input);
            }
            Step::Enter => {
                self.entered = true;
                self.give_worker(HOLDER, Input::View(vec![1, 2, 3]));
            }
            Step::Complete => {
                self.complete = true;
                self.give_worker(HOLDER, Input::Complete);
            }
            Step::Close => {
                self.closes -= 1;
                self.give_asker(Input::Closed(HOLDER));
            }
        }
    }
}

/// What a search found.
#[derive(Debug, Default)]
struct Found {
    states: usize,
    /// The worlds in which nothing more can happen.
    ended: usize,
    /// The steps to a world in which nothing more can happen and the asker
    /// still waits.
    stuck: Option<Vec<Step>>,
}

/// Visits every world, depth first.
fn search(rules: Rules) -> Found {
    let mut found = Found::default();
    let mut seen = BTreeSet::new();
    let mut path = Vec::new();
    visit(World::new(rules), &mut seen, &mut path, &mut found);
    found
}

fn visit(w: World, seen: &mut BTreeSet<u64>, path: &mut Vec<Step>, found: &mut Found) {
    let mut h = DefaultHasher::new();
    w.hash(&mut h);
    if found.stuck.is_some() || !seen.insert(h.finish()) {
        return;
    }
    found.states += 1;
    assert!(found.states <= LIMIT, "more than {LIMIT} worlds");
    let steps = w.steps();
    if steps.is_empty() {
        found.ended += 1;
        if !w.learned {
            found.stuck = Some(path.clone());
        }
        return;
    }
    for step in steps {
        let mut next = w.clone();
        next.take(&step);
        path.push(step);
        visit(next, seen, path, found);
        path.pop();
    }
}

/// Searches every world with parts of `budget` bytes, and frames on the
/// way back that keep their order or not, and checks that the catch-up
/// ends in each that ends.
fn ends(budget: usize, reorder: bool) {
    let rules = Rules { budget, reorder };
    let found = search(rules);
    eprintln!("{rules:?}: {} worlds, {} ended", found.states, found.ended);
    assert!(found.ended > 0, "{rules:?}: {found:?}");
    assert!(found.stuck.is_none(), "{rules:?}: {found:?}");
}

/// With every order of tasks and frames, and two links that close, the
/// asker catches up once nothing is on its way, with parts that hold every
/// pin. It finds the asker that ignores an answer after a place past the
/// last it has, and asks nothing (the plant
/// `ignores-an-answer-past-its-place`). Then two copies of the first
/// question are on their way, the answer to the first names three pins,
/// and a link that closes asks for what follows the third. The answer to
/// the second copy, after the third worker entered the view, names two, so
/// the answer to the third question and its push follow a place past the
/// last the asker has, and nothing else is on its way.
#[test]
fn a_catch_up_ends_once_nothing_is_on_its_way() {
    ends(EVERY_PIN, false);
}

/// The same with parts of one pin, which say `more`, a larger search
/// that the protocol workflow runs in release. It finds a part
/// that names nothing as it has no room, and says `more` (the plant
/// `a-part-without-room-names-nothing`). The asker takes the next such
/// part for a late copy, and asks nothing more.
#[test]
#[ignore = "millions of states"]
fn a_catch_up_in_parts_of_one_pin_ends_once_nothing_is_on_its_way() {
    ends(ONE_PIN, false);
}

/// The same, while the answers of a link overtake each other, with parts
/// that hold every pin. A catch-up does not rely on the order of a link
/// (docs/protocol.md, section 9.5, parts).
#[test]
fn a_catch_up_ends_with_answers_out_of_order() {
    ends(EVERY_PIN, true);
}

/// The same with parts of one pin, as the protocol workflow runs it. It
/// finds the rule by which a part that says `more` forgot the question
/// kept for a push (the plant `forgets-a-kept-question-on-more`). Two
/// links that close leave copies of the question for the second part on
/// their way, and the asker asks for the third part once one copy is
/// answered. The holder answers that question, not complete as its first
/// view is not, and keeps it to push. Then it answers a later copy, whose
/// part says `more`, and so forgot the question kept. That part overtakes
/// the one before it, the asker takes it for a late copy, and the part not
/// complete as the end of the answer, and waits for a push that is no
/// longer kept.
#[test]
#[ignore = "millions of states"]
fn a_catch_up_in_parts_of_one_pin_ends_with_answers_out_of_order() {
    ends(ONE_PIN, true);
}
