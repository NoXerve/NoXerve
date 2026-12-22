//! One worker against a source that answers at once and in order: runs in
//! which only the size of a step differs give the same.

use super::*;

/// One worker, its storage and one source that has everything and answers
/// at once, in order: the driver of a run in which only the size of a step
/// differs.
struct Alone {
    field: Field,
    machine: Blobs,
    /// The inputs to give, in order.
    inputs: VecDeque<Input>,
    /// Whether a collection is under way.
    collecting: bool,
    /// The chunks asked for, in order.
    asked: Vec<Hash>,
    steps: usize,
    /// The step after which the worker crashes.
    crash: Option<usize>,
}

impl Alone {
    const ME: WorkerId = 1;

    fn new(step: usize, crash: Option<usize>) -> Self {
        let mut field = Field::new(0, 1);
        field.step = step;
        let machine = field.open(Self::ME);
        let mut alone = Alone {
            field,
            machine,
            inputs: VecDeque::new(),
            collecting: false,
            asked: Vec::new(),
            steps: 0,
            crash,
        };
        alone.run(Input::View(vec![1, 2]));
        alone
    }

    fn disk(&mut self) -> &mut Disk {
        self.field.disks.get_mut(&Self::ME).expect("a disk")
    }

    /// Gives `input` and whatever follows from it. Returns whether the
    /// worker crashed on the way, and started again.
    fn run(&mut self, input: Input) -> bool {
        self.inputs.push_back(input);
        while let Some(input) = self.inputs.pop_front() {
            let mut out = Vec::new();
            self.machine.step(input, &mut out);
            for o in out {
                self.carry(o);
            }
            self.steps += 1;
            if self.crash == Some(self.steps) {
                self.machine = self.field.open(Self::ME);
                self.inputs.clear();
                self.collecting = false;
                self.run(Input::View(vec![1, 2]));
                return true;
            }
            if self.inputs.is_empty() && self.machine.is_busy() {
                self.inputs.push_back(Input::Continue);
            }
            if self.inputs.is_empty() && self.collecting {
                self.collecting = self.machine.is_collecting();
                self.inputs
                    .extend(self.collecting.then_some(Input::Collect));
            }
        }
        false
    }

    fn carry(&mut self, o: Output) {
        match o {
            Output::Store(hash, bytes) => {
                self.disk().items.insert(hash, bytes);
            }
            Output::Remove(hash) => {
                self.disk().items.remove(&hash);
            }
            Output::Persist(id, Some(pins)) => {
                self.disk().pins.insert(id, pins);
            }
            Output::Persist(id, None) => {
                self.disk().pins.remove(&id);
            }
            Output::Send(2, BlobMessage::Get { hash, request }) => {
                self.asked.push(hash);
                let all = (0..BLOBS).flat_map(|n| {
                    let (manifest, chunks) = content(n);
                    let hashes = manifest.chunks().to_vec();
                    let items = hashes.into_iter().zip(chunks);
                    items.chain([(manifest.id().0, manifest.encode())])
                });
                let bytes = all
                    .into_iter()
                    .find(|(h, _)| *h == hash)
                    .expect("an item")
                    .1;
                let item = Checked::of(&hash, &bytes);
                self.disk().items.insert(hash, bytes);
                self.inputs
                    .push_back(Input::Checked(2, hash, request, item));
            }
            Output::Send(
                2,
                BlobMessage::Pin {
                    blob,
                    holder,
                    number,
                    ..
                },
            ) => {
                let pinned = BlobMessage::Pinned {
                    blob,
                    holder,
                    number,
                };
                self.inputs.push_back(Input::Receive(2, pinned));
            }
            Output::Send(
                2,
                BlobMessage::Unpin {
                    blob,
                    holder,
                    number,
                },
            ) => {
                let unpinned = BlobMessage::Unpinned {
                    blob,
                    holder,
                    number,
                };
                self.inputs.push_back(Input::Receive(2, unpinned));
            }
            Output::Collect if !self.collecting => {
                self.collecting = true;
                self.inputs.push_back(Input::Collect);
            }
            _ => {}
        }
    }

    /// Gives `input`, again if the worker crashed within it, as a program
    /// does that was not told.
    fn program(&mut self, input: &Input) {
        if self.run(input.clone()) {
            self.run(input.clone());
        }
    }

    fn rounds(&mut self, n: u64) {
        for _ in 0..n {
            self.run(Input::Tick);
        }
    }

    /// Pulls the large blob and one that shares chunks with it, then drops
    /// the large one. Returns the storage after each.
    fn life(&mut self) -> [Disk; 2] {
        let pin = |n| Input::Pin {
            blob: blob(n),
            manifest: None,
            holder: b"a".to_vec(),
        };
        self.program(&pin(BLOBS - 1));
        self.program(&pin(BLOBS - 2));
        self.rounds(GRACE);
        let pulled = self.kept();
        self.program(&Input::Unpin(blob(BLOBS - 1), b"a".to_vec()));
        self.rounds(3 * GRACE);
        [pulled, self.kept()]
    }

    /// The storage, without the numbers of the pins: a start after a crash
    /// numbers its pins anew.
    fn kept(&mut self) -> Disk {
        let mut disk = self.disk().clone();
        for pins in disk.pins.values_mut() {
            for p in &mut pins.pinners {
                p.number = PinNumber::default();
            }
            for m in &mut pins.mine {
                m.number = PinNumber::default();
                for (_, number) in &mut m.sent {
                    *number = PinNumber::default();
                }
            }
        }
        disk
    }
}

#[test]
fn work_split_over_many_steps_gives_what_it_gives_at_once() {
    let mut whole = Alone::new(usize::MAX, None);
    let expected = whole.life();
    let items = |n: u8| content(n).0.chunks().iter().collect::<BTreeSet<_>>().len() + 1;
    let shared = content(BLOBS - 2).0;
    let shared = (shared.chunks().iter().collect::<BTreeSet<_>>().into_iter())
        .filter(|h| content(BLOBS - 1).0.chunks().contains(h))
        .count();
    assert!(shared > 0);
    assert_eq!(
        expected[0].items.len(),
        items(BLOBS - 1) + items(BLOBS - 2) - shared
    );
    assert_eq!(expected[1].items.len(), items(BLOBS - 2));
    for step in [1, 2, 3, 7, 16] {
        let mut split = Alone::new(step, None);
        assert_eq!(split.life(), expected, "{step} chunks a step");
        assert_eq!(split.asked, whole.asked, "{step} chunks a step");
        assert!(split.steps > whole.steps);
        // A crash after any step, the start that follows, and the program
        // that asks again end in the same storage.
        for crash in 1..=split.steps {
            let mut crashed = Alone::new(step, Some(crash));
            let end = crashed.life();
            assert_eq!(end, expected, "{step} chunks a step, a crash after {crash}");
        }
    }
}
