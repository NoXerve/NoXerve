# Judging each call as of what its caller saw

Status: planned, and decided by the owner, with the amendment of effect keys for joint actions, the surface of objects for every object, the triggers of advances and the defaults this document states. Refusal for room in joint actions is decided by the owner, room by age (2026-12-29). The changes the joint-action model needed are decided by the owner (2026-12-30), in rules 1, 4, 6, 7 and 10 of section 6, the points of its safety and liveness that follow from them, the rule of room of section 7 and the checks of section 10. Each is marked where it stands, and the end of section 6 names what each replaced. No question is open. It builds on keyed objects ([sdk-next.md](sdk-next.md#objects-one-live-copy-per-key)), holds ([replication.md](replication.md#hold-leaderless-quorum)), effect keys ([foundations.md](foundations.md#r8-effect-keys)) and the fair shares of [users.md](users.md#fair-shares), and changes none of them beyond that amendment and that surface. The objects it defines are in the ontology ([foundations.md, section 19](foundations.md#19-objects-revisions-and-joint-actions-planned)).

A caller acts on what it has seen, and what it has seen is already old when its call arrives. A player aims at where a moving target was drawn on the screen, an editor changes the paragraph as it was shown, a bidder offers against the price that was quoted. This document gives every call one more field, its **as-of**, which says what its caller had seen, and one rule for how the worker that holds the state uses it. The rule is the same for a game, a shared document and a market, and the same at 3 nodes as at 3,000.

- [The rule](#the-rule)
- [Terms](#terms)
- [1. The as-of of a call](#1-the-as-of-of-a-call)
- [2. Order at each object](#2-order-at-each-object)
- [3. Judging against the past](#3-judging-against-the-past)
- [4. The lookback](#4-the-lookback)
- [5. Late calls inside the lookback](#5-late-calls-inside-the-lookback)
- [6. Actions across several objects](#6-actions-across-several-objects)
- [7. Fairness](#7-fairness)
- [8. Where it lives](#8-where-it-lives)
- [9. What it costs](#9-what-it-costs)
- [10. How it is checked](#10-how-it-is-checked)
- [The decision checklist](#the-decision-checklist)
- [What NoXerve does not build](#what-noxerve-does-not-build)

## The rule

**Every call carries what its caller had seen of the objects it touches, and the holder of each object applies the call to the present in its order of admission, judged against what its caller saw when that is inside the object's declared lookback, and against the present otherwise.** An as-of names, for each keyed object the call touches whose type keeps a past, the revision of it that the caller last saw, as that object's holder issued it, and an offset after that revision that only a caller with a clock can measure. The holder admits calls in its own order, never in an order the as-of claims. An object type declares its **lookback** W, and its holder keeps the revisions of the last W periods besides the present. It runs each call's method against the revision its caller saw when that revision is still kept, and against the present otherwise, saying which. Whatever the method decides is applied to the present, so no published revision is ever rewritten, and nothing a caller was told is ever taken back. A call whose as-of cannot be true is refused before its method runs, with a reason that names the cause. A lookback of 0 keeps no past and judges every call against the present in the order of admission, so an object without a past works as one without this rule does. An action that must change several objects together takes effect at all of them or at none, by each holder's own judgement and a rule every holder computes alike, with no coordinator and no clock.

The rule generalizes what NoXerve already does for state. A `map` write names the register value it was made from, its premise, and its counter carries what its writer had merged, so the map judges it by what its writer knew ([mixing rule M3](foundations.md#mixing-rungs)). A `compare_and_set` takes the exact read it was made from. Rule M8 has a write carry what its reads saw. The as-of carries the same fact on every call, for the state a keyed object holds.

## Terms

- A **keyed object**, or **object**, is one live copy of state per key, kept by NoXerve under a hold per key ([sdk-next.md](sdk-next.md#objects-one-live-copy-per-key)). Its **holder** is the worker that holds that key's hold, and acts under the hold's **epoch**. Each object has one holder at a time.
- An object's saved state is a linearizable store fenced by the hold's epoch, and a new holder raises its epoch before it loads, so it loads every revision any earlier holder saved (**raise, then load**).
- A **revision** of an object is its state after one **intake**, the calls admitted since the revision before it. Revisions are numbered by a counter that runs on across holders and never goes back, and each is issued under the epoch of the holder that made it, so a revision is named by the pair (epoch, revision number).
- The **advance** of an object type is an event in the object's admission sequence, admitted like any call, that closes the intake before it and runs the method the type names for it. The type's **trigger** says when an advance is admitted, as a condition on events, every call, every k calls, all of its registered participants' inputs, or a rate, which the host's timer keeps and which is the type's **pace**. A trigger that counts calls or inputs also declares a **ceiling**, a rate at which the timer advances the object if the count has not. A type that declares no advance closes an intake with every call.
- The **as-of** of a call is a list of **entries**, each the (object, epoch, revision) of the newest revision of an object the call touches that the caller saw, and one **offset**, a count in the type's declared unit of how long after its revision of the called object the caller acted. The type's **offset limit** bounds it.
- The **lookback** W of an object type is how many periods back a call may be judged, declared with the type and the same for every caller, where a revision lasts the `elapsed` periods its advance received, and 1 for a revision of a counting trigger or a raise. The **ring** is the present and the revisions before it whose summed periods are at most W, so at most W + 1 revisions.
- The **judged revision** of a call at an object is the revision its entry names when that revision is in the ring, and the present otherwise, in which case the call is **beyond the ring**.
- A caller's **shown revision** at an object is the highest revision it has shown it saw there, by the cursor it acknowledged on its watch of the object and, for a client, by the entries of its earlier calls.
- A **lull** of an object is a moment when its holder neither applies an intake nor saves a revision.
- A **joint action** is a call that changes several objects together. Each object's change is a **leg**, and a holder that accepts its leg **pledges** it. Each joint action has a **ticket**, taken when it starts, and its **rank** is fixed by it.

## 1. The as-of of a call

**Rule.** A caller's NoXerve sends at most 8 entries, one for each object the call touches whose type has a lookback above 0, each copied from a revision that object's holder published, and one offset. An object the call **touches** is the object its key routes to, or one whose handle the call passes, whether to read it, to call it or as a participant (section 6).

**What an entry is.** An entry is (object, epoch, revision), where the object is named by its place in the call. For a `call`, place 0 is the object the call's key routes to. For an `invoke`, place 0 is the object whose method made the callable, and there is none for a callable that no object's method made. Place i is the i-th object handle in the call's table of handles ([handles.md](handles.md#across-workers)). So an entry costs no name. Only a holder issues revisions, and a caller only repeats one it received, in a reply, a watch batch or a snapshot passed on to it. A holder checks only the entry about its own object, against its own counter and its ring, so no entry needs a signature, and no caller can mint a revision that a holder will believe (section 4).

**Why this form.** A call depends on the few objects it touches, never on everything its caller has seen.

- **Its size grows with the objects named, never with the nodes.** A list of what a caller had seen of every writer costs one entry per writer, and exact knowledge of which events are ordered needs that many in general ([L30](facts.md#layer-4-state)). At 3,000 nodes and 8 bytes a counter, that would be about 24 KB on every call. An as-of of at most 8 entries is the same size at 3 nodes and at 3,000.
- **No counter is merged by maximum from what callers send.** One counter for a whole service, raised to the largest value any call carries, would let one forged value near the top of its range move every object of the service at once. Objects are not comparable on one counter either, since a busy object's counter would decide how far in the past a quiet one is judged. Each holder numbers its own object.
- **Entries go only where they are used.** A type with a lookback of 0 has no past to judge against, so no caller sends it an entry, and its replies carry no revision.
- **No entry is dropped by age.** Past the eighth, in the call's order of places, an object the call touches has no entry and is judged against the present and told so, with no refusal when the service is packed, since a function that takes a list of handles cannot be bounded by its signature. Every entry sent is either about an object the call touches, or refused (section 4).

**The offset.** Services read no clock, so the offset is the caller's own data. A client's program, which may read its device's clock, measures how long after it applied the named revision of the called object its user acted, and passes that count with the call. NoXerve's client component reads no clock. The type declares the offset's unit and its limit, and a holder clamps an offset above the limit to the limit. An offset only places the call after the revision it names, for a method that interpolates, such as where a moving thing was between two revisions. It never orders a call, never chooses the intake a call joins and never decides whether a call is admitted. This is what NoXerve takes from timing inputs within a step. A shot fired a third of the way from one revision to the next carries an offset of a third of a step, clamped to the limit, and the method that judges it receives that offset and places the shot there, interpolating where its target was at that fraction. A worker cannot set an offset, since its WIT has no parameter for one. A worker that calls on behalf of a client passes the client's offset on unchanged with the client's entries, since they are one fact about one action, and the clamp bounds whatever a client sends.

**How the entries are filled.** The author writes none of it.

- **In a worker.** A reply from an object whose type has a lookback carries the (epoch, revision) its call was applied in, or read at. NoXerve keeps, for each call tree, the newest revision of each such object the tree has seen, from the as-of of the call it serves and from the replies it gets, and puts the entries for the objects an outgoing call touches on that call. The memory is bounded by the call tree's own calls. A worker learns which types have a lookback from the service's description ([protocol.md, section 9.9](protocol.md#99-service-descriptions-and-calls-between-services)).
- **In a client that sees snapshots.** Each snapshot of such an object, by a watch ([replication.md](replication.md#watching-state)) or passed on by a program at the edge, carries the (epoch, revision) it shows. The client's entry for the object is the newest snapshot it has applied to what its user sees. A client that shows a blend of two snapshots names the older one, and its offset says how far past it the user acted. A program at the edge that relays snapshots to devices carries each pair to the device and back unchanged, and calls for each device under a start of its own for that device ([sdk-next.md](sdk-next.md#exactly-once-in-noxerve)), so that each device has its own shown revision (section 4).
- **Pacing, without a clock.** A reply's `at`, beside the caller's own entry, tells the caller how many revisions behind it was, and whether it was beyond the ring. A client sets how far ahead it predicts, and how long it shows each snapshot, from that, so it keeps pace with the holder with no clock shared between them.
- **An empty as-of.** A call that touches no object with a lookback, or whose caller saw none of them, carries no entries and offset 0, which on the wire is the absent field (section 8) and costs nothing. An object with a lookback that the call touches with no entry is judged against the present, as a call beyond the ring is, and the method is told so. Having seen nothing gives a caller no claim on the past.

## 2. Order at each object

**Rule.** The holder applies the calls of each intake in its order of admission. The as-of plays no part in it.

- **Admission is the order.** The worker admits waiting calls by its fair order, which serves accounts by their weights and, within one originating account, runs calls in the order they came ([users.md](users.md#fair-order-on-a-worker)). The holder applies them in that order. A claim of having acted earlier is the one thing every caller would make, and an order taken from it rewards whoever claims most boldly, and invites forged claims. So the as-of decides what a call is judged against (section 3), never where it goes. Within one originating account, calls are admitted in the order they arrived, so a call behind one of its account's calls that waits for a fetch waits for that fetch too. That is a wait on an event, and forms no cycle, since a holder serves a fetch at once.
- **An intake ends on an event.** An advance is an event in the object's admission sequence, admitted like any call, and the calls admitted since the last advance are applied in their order of admission, followed by the advance's method, in one revision. Their replies leave when that revision is saved. A call's wait for its intake's advance ends on that advance event, no wait that guesses at a failure ends on a pace, and order within an intake stays admission.
- **One rule of triggers, for every type.** Any object type may declare an advance, with one of four triggers.
  - **`every-call`.** Each call is its own intake, as for a type that declares no advance. Documents, chats and ledgers of transfers advance this way, and so does an order book with a lookback of 0.
  - **`every = k`.** An advance is admitted after every k calls, or when the timer of its ceiling advances it, whichever comes first, as a counting window does.
  - **`all-of`.** An advance is admitted once every registered participant's input has arrived, or when the timer of its ceiling advances it, whichever comes first, participants being a set of calling accounts that the object's own state names and its methods change, so a lockstep game or simulation advances by its inputs alone while they come. A participant's input is its first call admitted since the last advance, matched by its calling account, which is who a participant is to the service, where a start would change with every reconnection. A second call of that account in the same intake waits for the next intake. This needs no as-of entry, so it works with a lookback of 0. The advance's method receives which participants sent, so the service decides what a missing input means.
  - **A ceiling for every counting trigger.** `every = k` and `all-of` each declare a ceiling, such as `ceiling-hz = 2`, and `cargo noxerve pack` refuses a counting trigger without one. A silent participant only slows the object to its ceiling, and a call that removes it applies at the next timer advance at the latest. This adds no new kind of wait, since the timer's advance is the same event a rate trigger has.
  - **`rate-hz`.** The host's timer inserts advance events into the admission sequence at the declared rate, a number that may be below one for rounds an hour apart. A schedule, a frequent batch auction that clears every k ms, a settlement or billing round, a sampling or aggregation window and a simulated world that moves on with time advance this way. This is the one trigger in which physical time enters.
- **Physical time decides nothing about a result.** A call's result depends only on its as-of, its arguments, the reads fetched for it and the intake it is admitted into, and which intake it joins is its place in the admission order, as it is for every call. No method reads a clock, and every value a clock produces, where an advance lands, `elapsed` and a client's offset, is an input saved with its intake, so a replay gives the same result, and only the host's driver reads the clock (planned, [as-of.md](as-of.md#2-order-at-each-object)). A timer's advance event is the object's own in the worker's fair order, admitted ahead of every call that arrives after it, so the calls admitted before it form its intake. The rate is the only place a duration enters, it is declared, and what the service sees is a revision number and a count of periods.
- **Elapsed periods.** The advance's method receives `elapsed`, the whole number of periods of its rate since the last advance, at least 1, and always 1 for counting triggers, whichever event admitted the advance. It is saved with the intake, so a replay gets the same. A world steps by elapsed times its period, and a schedule runs a job whose ticks were missed once, seeing how many passed. `elapsed` comes from the current holder's clock alone, and a successor's first advance counts from its own raise, so periods during a handover or while the object had no holder are not counted. That is a limit, kept because no time is carried from one machine to another ([L5](facts.md#beneath-the-stack-the-environment), [decisions.md](decisions.md#the-decision-checklist), question 3). The lookback counts periods, so a throttled pace keeps its bound in time with no clock read in judging, and the ring's memory stays bounded by W + 1 revisions, since every revision lasts at least one period.
- **The rate is a declaration, and the host keeps it as well as it can.** Each worker has one timer for all the paced objects it holds, at the host's own resolution and behind one host import of its driver ([foundations.md, section 16](foundations.md#16-state-machines-and-drivers)), and runs each pace as close to its declaration as it can. When it cannot keep up, `elapsed` carries the truth, 2 instead of 1, so a world stays correct at a lower resolution, and nothing else adapts. A pace is bounded by fuel and by its account's fair share of the replication band, charged to the object's account, since budgets count stocks, never rates ([users.md](users.md#fair-shares)). A pace past its account's share is slowed by the same fair-share rule, again with an honest `elapsed`. The rate each object achieves is reported in its status.
- **The pace moves with the object, and has no single point.** No caller can call the advance, and no program outside NoXerve drives it. On a handover the successor continues from the saved revision and takes the pace over, counting its first period from its own raise. A former holder's pace stops with its hold, since its saves are fenced. While the object has no holder its pace stops, and the programs of the group's workers are told, as for any object without a holder.
- **Rest.** A paced object rests while it is idle, if its type says so, which is while its intake is empty, it holds no pledge and its outbox is empty, each ended by an event, and its next call wakes it. Rest is allowed only for a type whose advance on an empty intake changes nothing, or whose method steps by `elapsed`, so that one advance after a rest does what the skipped ones would have. A woken world learns from `elapsed` how long it rested, when its holder did not change during the rest. Whether an advance after a rest does what the skipped ones would have is a property the type declares with `rest_when_idle`, not a law NoXerve tests.
- **A schedule is an object with a pace.** The planned schedule base service, which runs jobs once per tick, is an object whose advance has a `rate-hz` trigger. Each advance is a numbered tick, a revision, and its jobs run as consequences keyed by (object, revision, index), so each job runs once per advance by effect keys and the outbox, a missed tick folded into one run. There is one pace mechanism, not two.
- **An apply never waits on another object.** A method reads only its own object and state whose key is known before it runs, an object whose handle its call passes or a key fixed in its code, whose read set the SDK's macro declares statically. NoXerve fetches each such object or key when the call is admitted, at the revision the call's as-of names if that object's ring still holds it, and at its last published revision otherwise, which its holder serves at once, pledged or not. That fetch is a wait in the room before the intake, never inside an apply. A fetch that names an as-of entry goes through the checks of section 4 at the object fetched, and a refusal there, such as `as-of-ahead` or `as-of-behind-shown`, refuses the whole call before it runs. The (epoch, revision) read is saved with every call, and the value read only where the ring is a call log, the one form that runs calls again, counted in its C and charged to the caller, so a replay of an intake reads exactly what the first run read. No standing watch is kept for reads, and a cache of fetched revisions is only an optimization, keyed by revision. A read whose key the method computes is refused when the service is compiled, or is a joint action with that object. Every kind of state outside the method's own object follows this rule, registers, maps and other services among them. Inside an apply, a read of it is fetched at admission and saved with the call, and a change to it or a call to it leaves in the outbox.
- **Changes to other objects are consequences, saved before they leave.** A method's calls that change other objects return nothing to it. They are saved with its revision, in the object's outbox, each keyed by (object, revision, index), and sent once that revision is saved, since an effect is final when its revision is saved (section 5). A holder sends each again, a successor after a handover too, until its target acknowledges it. Each runs under an effect key derived from that (object, revision, index), since the root of the call that caused it may have closed, and each is charged to the account of that call. That charge is known once the method has run, and a call whose account cannot cover its outbox entries is discarded alone, with `quota`, while the rest of its intake applies unchanged.
- **The outbox is bounded and unordered.** A sender drops a consequence once its target acknowledges it, and tells the target, as a floor for that sending object, the revision r below which every consequence it sent was taken, so the target collects its records of that sender's consequences below r. Both the outbox and those records are thus bounded by the consequences in flight. A target that answers `busy` is waited for as a root waits for a grant, outside any apply or save, so a full target holds back no revision. Consequences have no order among them, even from one object to one target, and a service that needs one carries it in its own data. The consequences of an account that is erased are dropped from every outbox, since erasure ends what the account left, and what was dropped is counted in the erasure's audit record (decided).

So an apply and its save end by themselves, and a lull always comes.

**A handover.** The hold moves an object's authority by epoch, one holder at a time ([foundations.md](foundations.md#10-holds-and-fences)).

- **A revision is published only after it is saved.** A reply, a watch batch or a snapshot carries a revision only once the holder's save of it, fenced by its epoch, is done. Objects save before every reply ([sdk-next.md](sdk-next.md#objects-one-live-copy-per-key)).
- **The epoch raise is itself a revision, with no advance.** A new holder of epoch e + 1 raises, then loads the last revision h that was saved, and issues h + 1 under epoch e + 1 as its first revision, with no calls in it. Then it admits calls.
- **No (epoch, revision) is ever issued twice.** Every revision of epoch e was saved under e's fence, and the new holder loads after its raise, so no revision of e is above h. The successor issues only revisions above h, under e + 1. A pair names its epoch, so a revision number used under two epochs would still be two pairs. And the holder refuses an entry (e, r) whose epoch is in its ring with r above that epoch's last revision (section 4), so a pair that a former holder never saved cannot be repeated to the new one.
- **The present, the callers' shown revisions, open pledges and the outbox move with the object, in one step.** They are part of the object's saved state, so the successor loads the state, what its callers have shown, its pending legs and its unacknowledged consequences together, and an object and its authority never move apart. The ring's older revisions are in the saved state too, and the successor loads them from the replicas as calls first need them, so a handover does not wait for the whole ring. A call whose judged revision is not loaded yet waits for that load, an event.
- **Two handovers of one object are serial.** The hold grants one epoch at a time, and each grant names the holder before it ([replication.md](replication.md#hold-leaderless-quorum)), so a second handover cannot begin before the first one's epoch exists.
- **A former holder** that gets a call answers `unavailable`, never a definite refusal, even for an entry above its own counter, since that entry may be the new holder's. The call is sent again to the holder.
- **No extra hysteresis.** Placement already moves a key only when it passes its bound of load, and that bound keeps an object from moving back and forth, to be measured with objects that have a lookback.
- **Calls in flight at the old holder** fail as a lost worker's do, and are sent again under their effect keys ([sdk-next.md](sdk-next.md#exactly-once-in-noxerve)). The successor judges them with the ring that moved, as the old holder would have.

## 3. Judging against the past

**Rule.** The holder runs a call's method against two things, the present, which the method changes, and the judged revision, which it only reads. The method's changes take effect in the present, in the revision the call's intake makes.

So a method answers two questions with one body. What did the caller see, read from the judged revision, and what follows now, written to the present. A shot is tested against where its target was drawn, and the damage lands on the target as it is. An edit is placed against the paragraph its writer saw, and goes into the text as it is now. A bid is checked against the quote its bidder saw, and fills against the book as it stands.

**Two judgements that conflict.** Each call is judged against what its caller saw and applied to the present in the order of admission, and neither is undone for the other. If a late shot on a target arrives after that target's own move to cover was applied, the shot is judged against where the target was drawn for the shooter, and its damage lands on the target as it now stands. If two players shoot each other in one intake, each is judged against what it saw, and both apply in the order of admission. The method sees the present as well as the past, so where the present makes an action meaningless, such as damage to a target that is already gone, the service says what follows, by the same code for every caller. The lookback is how far such a disagreement can reach, which is why it is a setting of fairness and of security (section 4).

**Only the as-of and the object decide.** Everything that affects how a call is judged comes from its as-of, its arguments, the object's ring and the reads fetched for it at admission and saved with it, never from anything kept on the caller's side that the holder cannot see. A judgement that depended on hidden caller state would differ between caller and holder in a way neither could detect.

**What the holder keeps.** The ring, at most W + 1 revisions, pruned by their periods and never by a clock, in one of three forms, chosen by NoXerve per type from the measured sizes.

- **Copies.** W + 1 copies of the encoded state. A past revision is read at once.
- **Undo deltas, with a copy every K revisions.** The present, a full copy every K revisions, and for each revision between them the old values its intake overwrote. A past revision is rebuilt from the nearest copy after it by undoing at most K deltas.
- **The call log.** A copy every K revisions and the calls of each intake after it, which rebuild any revision by running at most K intakes again. This is the form of an object saved as a log of its calls, and needs every call to be deterministic given its arguments (rule D1, [decisions.md](decisions.md#one-method-noxerve-as-a-webassembly-library)).

Each save appends the new revision's delta and the shown revisions that changed, and rewrites neither the ring nor the others. The bound and its charge are in [section 9](#9-what-it-costs). A ring that does not fit its account's quota, or the platform's limit in bytes, is refused when the object is created. It never runs shorter than declared, since a lookback that shrank under load would be a rule that changed with load.

## 4. The lookback

**Rule.** An object type declares its lookback W, counted in periods of its advances and never read from a clock, and 0 unless it says otherwise. W, the offset's unit and its limit are public in the type's description, the same for every caller.

| An entry for this object that | is |
|---|---|
| names a revision in the ring | judged against that revision |
| names a revision older than the ring, or is missing | judged against the present, and the method and the reply say it was beyond the ring, with the revision the entry named |
| cannot be true | refused before the method runs, with the reason, as below |

**A lookback of 0.** The ring is the present alone. Every call is judged against the present, in the order of admission, with no entries sent, no shown revisions kept and no revision in its replies. Such an object ignores any entries a call carries, so it refuses none of them and its counts stay empty. The rule is the same, at its zero value.

**Beyond the ring, the present.** A call whose entry is older than the ring is judged against the present and told so. It is never judged against the oldest revision the ring holds, because that is the revision a forged entry would aim at. A judgement at the ring's edge would hand every slow or lying caller the deepest reach into the past the lookback allows. A caller that is too far behind still acts, against the present, which favours whoever its action is about. The method sees that the call was beyond the ring and may refuse it in its own terms, such as an edit whose base the ring no longer holds.

**What cannot be true is refused.** Before any method runs and before an effect key is claimed, the holder refuses a call with `refused` and one of these reasons, together with the object's present (epoch, revision), so that the caller can try again with a true as-of.

| Reason | The as-of |
|---|---|
| `as-of-ahead` | names an epoch above the holder's, or a revision above its present, which the holder never issued |
| `as-of-never-issued` | names a revision in the ring under an epoch that did not issue it |
| `as-of-behind-shown` | names a revision in the ring below the caller's shown revision |
| `as-of-too-long` | has more than 8 entries |
| `as-of-repeated` | names one object twice |
| `as-of-untouched` | names an object the call does not touch |

A refusal is definite, since the call never ran. Only the object's holder refuses, and a former holder answers `unavailable` (section 2).

**The shown revision.** A caller's shown revision at an object is the highest of the cursor it acknowledged on its watch of the object and, where its calls are numbered, the entries of its calls numbered before this one. Only a client's calls are numbered, by their request ids, so for a client both count, and for a worker it is its acknowledged watch cursor alone. A shown revision is never raised by a reply's `at`, since a client may get a reply before its watch shows that revision, and a client's call is compared only with its calls numbered before it, so frames that arrive out of order are not refused. The caller is the start its call tree belongs to, a client's start, a device's start at an edge, or a worker's for one account, so callers without a credential, who share the empty account, each still have their own. A shown revision matters only inside the ring, since an entry below the ring is judged against the present anyway, so the holder keeps one only for callers that called within the ring, and drops it when it leaves the ring.

**What NoXerve can and cannot stop.** Inside the ring, any caller may name any revision it was ever sent, and a new start has no shown revision. The shown revision only stops one start from going back on what it has already shown. NoXerve refuses every claim that cannot be true, and what it cannot refuse is a claim that could be true. W is the declared limit of that, so W bounds what a lie can buy as much as it bounds how late an honest caller may be. A service sets W for what a stale view of its state may be allowed to decide.

- **A world of moving things that players aim at.** A lookback of a few hundred milliseconds of advances at its rate lets a player hit what was drawn, and lets a liar pick a moment no further back.
- **A shared document.** A large lookback with the `every-call` trigger, since judging an edit is placing it against the text its writer saw, and the past of a document is cheap to keep as deltas. Its callers drive its lookback, so W bounds how many edits back a base may be, not how long ago, and an edit on a base the ring no longer holds is placed against the present, which its method may refuse.
- **A batch auction that clears on a pace.** A lookback of 0, with a `rate-hz` advance every k ms that clears the orders of its intake together at one price, so every order of one interval stands alike, whenever it arrived within it.
- **An order book.** A lookback of 0. A stale price honoured would be a free option for whoever is slowest against whoever quoted, so orders state their limits in their arguments instead, which judges them against what the bidder meant rather than what it saw.

**Judgement counts.** For each calling account, reason and number of revisions behind, the holder counts the calls it refused and the calls it judged beyond the ring, and folds the counts into its next revision. It also keeps a record of each refused call, with the caller, its entry and the present, charged to the calling account, and folds an account's records into its counts once that account's room for them is used. Whether a lookback is fair can only be checked from the attempts it refused or judged late, and these counts and records are that evidence, for the service and its users. A call one revision behind at a lookback of 0 never reaches them, since no entry is sent.

A platform maximum `W_max` of 1,024 revisions, and a limit on a ring in bytes set with the worker's memory bound, bound every lookback, both measured, and an object whose ring would pass either is refused when it is created (decided).

## 5. Late calls inside the lookback

**Rule.** A late call is judged by running its method once, against the revision its caller saw and the present. Nothing published is run again or rewritten.

- **Deterministic.** The method's run reads the judged revision, the present, the reads fetched and saved for it, its arguments and draws by pedigree, so a copy of the call, a successor, or the simulator running it again from the same inputs gets the same outcome (D1). Rebuilding a revision from undo deltas or from the call log is deterministic as well.
- **No effect twice.** The call's effects are claimed under its effect key, as every change is ([sdk-next.md](sdk-next.md#exactly-once-in-noxerve)). A copy of the call, a retry after a holder changed, or a caller that sends it again finds the record and answers with the first run's outcome. A late call is not a new kind of run, only a run that reads an older revision.
- **What callers who already had an answer see.** Nothing changes for them. Their calls were applied to revisions that are published and saved, and a late call applies after them, to the present. No answer is revised and no message to another object is ever retracted, so nothing cascades from one object to another.
- **When effects become final.** When the revision that holds them is saved, and each runs once under its key. Nothing waits for the lookback to pass, because the lookback never reaches into revisions to change them. A late call costs no other call any latency.
- **The bound on work.** A late call costs one run of its method, and a read of one revision of the ring, which costs nothing with copies, at most K undone deltas, or at most K intakes run again from the call log. Its fuel is the caller's (section 7).

## 6. Actions across several objects

An action that involves several objects is one of two things, and NoXerve gives each one rule. Reads across several objects are not atomic in either. A method that reads two objects sees each at the revision fetched for its call (section 2).

**Consequences, by calls.** Most actions that reach a second object are a consequence of a change at the first. A shot from a player held in one region at a target held in another changes the shooter's region (it fired) and asks the target's region to judge a hit. The shooter's region applies its own change and calls the target's region, and that call carries the client's entry for the target's region, which the client's call named. The target's holder judges the hit against the revision its shooter saw, inside its own lookback, as any call (sections 3 and 4). Each object judges only its own entry, and the two need agree on nothing, since each change stands on its own. A chain of consequences that comes back, A calling B and B calling A, is the service's own code, each step a new call paid as fuel by its account, and ends when the code or that account's share does. It is no livelock of NoXerve, whose part of each step ends.

**Joint actions, by pledges.** Some changes must happen at every object or at none, above all a transfer of value, a debit at one object and a credit at another. Every transfer of value between objects goes through this rule, which is the only way NoXerve offers to change two objects together. Its participants are objects of the method's own installation (decided), at most 8 of them, since a holder follows the holds of its own group and takes `joint-leg` and `joint-answer` frames only from the current holder of the object they speak for, as it knows it by following that object's hold.

1. **Legs are judged in lulls.** A leg, and a joint call at its own object, is judged against the object's last saved revision in a lull, never inside an apply, so a pledge always falls between two revisions. Calls admitted to an intake that waits for its advance are not yet applied, so they do not hold a leg back. A leg or a joint call that arrives while its object applies or saves waits in the object's room, admitted and unstarted, for the next lull. It never waits for an advance. A joint call starts only once its object is free, in a lull with no pledge open, and takes its ticket as it starts (rule 6), so a call that waits in the room holds no ticket, and no pledge of its own object is ever younger than the action it begins. *(Decided, 2026-12-30.)*
2. **In a lull, the fair order chooses.** The waiting legs and the waiting intake compete by the worker's fair order, by account, as any calls do ([users.md](users.md#fair-order-on-a-worker)). Rank orders the legs only among themselves, so when the fair order next serves a leg, it is the oldest one waiting.
3. **The method records legs and decides nothing with them.** The method runs in a lull of the object its call is routed to. Each call it makes on a participant records that participant's leg, and returns nothing, so no method waits for a leg, and only the outcome decides. The method's own changes to its object are that object's leg, pledged when the method returns.
4. **An attempt is saved before its legs leave.** The action's id is (the call's effect key, attempt). The method's object saves the attempt with its own pledge, then claims each leg's sending as an effect under the action's id and the leg's place ([foundations.md](foundations.md#r8-effect-keys)), then sends it. A leg carries the action's id, its ticket, its place, the function and the hash of its arguments, the list of participants and the as-of entry for that participant. Once the method's object has saved its pledge of the attempt, whatever the attempt's stage, it sends the leg again, the same leg under the same id, to any participant whose answer it lacks, until every participant has the outcome, whenever a link to it opens and whenever it has a new holder, and the method's own successor does the same when it loads the attempt. A participant that already answered gets its saved answer back (rule 5), so a leg is applied once and sent as often as needed, and a leg lost with a link or a holder is never waited for. *(Decided, 2026-12-30.)*
5. **Each holder judges its leg, and pledges or refuses.** A free object runs the leg against its judged revision and its present, as any call. A leg whose entry is beyond the ring is judged against the present and its method told so, and that method may refuse its leg, which aborts the action. If the leg's method accepts, the holder **pledges**, which is to save the pledged leg, not yet applied, with the action's id. Otherwise it refuses, and saves that. A leg whose action id the holder already holds, with the same function and argument hash, gets the answer saved for it, and one with another function or argument hash is refused as `invalid`, never pledged.
6. **An object holds one pledge, and the older action wins.** Each worker of the group keeps a **ticket counter**, a chain, saved in its data directory beside its proofs ([protocol.md, section 9.5](protocol.md#95-replicated-state)), and reserves a block of tickets with one write, so a restart never begins it again from 0. A new action takes the counter plus one at the worker where its method first runs, and keeps that **ticket** in its saved attempt for every attempt, so a successor keeps it too. Every joint frame carries its sender's counter, and a worker raises its counter to the largest it sees, and to the largest ticket saved with an object it loads, so a successor's counter starts at least at the highest ticket saved with the objects it holds. *(Decided, 2026-12-30.)* No caller supplies a ticket. The **rank** of an action is (its ticket, its id), and a lower ticket ranks higher, so the older action is the higher. A leg that meets an open pledge of a younger action waits in the object's room for its outcome, an event. A leg that meets one of an older action is refused at once, and the saved refusal names that action. When that pledge ends, the holder tells the refused action's object so with `joint-ended`. The notice follows only from what is saved, the refusal and the outcome of the pledge it names, and no note in memory, so it is sent again whenever a link to the refused action's object opens and whenever that object has a new holder, and a successor of the refusing object that loads an ended pledge sends it too. A retry waits for these notices alone (rule 10), so none is lost with a link or a holder. A leg of attempt k + 1 tells its holder that the action's attempts up to k aborted, since the method's object sends it only after their outcome (rule 10). The holder drops their legs from its room and releases a pledge it holds for one of them, with the outcome abort, so a participant whose answers for attempt k are late never refuses the retry by its own action's pledge. *(Decided from the saved refusal to here, 2026-12-30.)*

   *Refusal for room, room by age (decided, 2026-12-29).* Admitting a leg reserves room for its answer in the leg's account, and an answer's room frees at its outcome, but for the attempt's own answer at its origin, which keeps its room until the origin holds every participant's answer. What is kept of an answer after that is charged as the other records of the link are. Answers and the legs that wait with their room reserved have a share of the account's room of their own, which the account's ordinary calls never take, so a stream of its calls cannot keep its legs out. Room never reorders actions. A leg whose account has no room at the object is refused by rank if it meets an older pledge. Otherwise, while a younger action holds any of that room, by an answer whose outcome is not known or a leg admitted with its room reserved, the leg waits as it would behind a younger pledge, and its wait is charged to its link, not to the account. Room that frees goes to the oldest leg of the account that waits there, in the same step, and nothing is admitted to the account's room at that object while an older leg of the account waits there, neither a leg, nor a call that begins an action, nor a retry. Since an attempt keeps its room at its origin until every participant has answered, the attempts whose legs may wait anywhere are bounded by each account's room at their origins, and so are the waits. Once only older actions hold that room, the leg gets `no-room` and its holder pledges nothing. A `no-room` is saved before it leaves, as every answer is. Its record is charged to the link, not to the account, and names the leg's account. Copies of the leg, answers sent again, asks and collection then work as for a refusal by rank, and the origin counts it as a refusal and aborts the attempt. For each such record, once the account has room again, the holder owes the attempt's object `joint-room`. It sends it once room frees, and again whenever the link to that object opens and whenever either end has a new holder. A retry waits for it (rule 10). The answer of an attempt that has already ended is ignored at its origin.
7. **Each holder sends its saved answer to every other participant, with the answers it holds.** An answer leaves only after it is saved, and carries the set of participants whose answers its sender holds. A receiver that holds answers the sender lacks sends them back, and a participant that saves its own answer asks the others for those it lacks, so answers travel only to where they are missing. A participant that receives an answer for an action it has no leg of yet keeps it within the account's room, and may drop it when that room is short. Its own answer, once saved, carries the set of answers it holds, which lacks the dropped one, so every participant that holds it sends it back by the rule above, and the action never waits on an answer dropped for room. *(Decided, 2026-12-30.)*
8. **Each holder computes the outcome alone,** as the AND of every participant's answer, committing when all pledged and aborting when any refused. On commit it applies its leg first in its next revision. On abort it releases the pledge. It saves the outcome and tells the others that it has it.
9. **While its pledge is open, an object makes no other change.** Its other calls wait, admitted and unstarted, in the object's room under the rule of room ([users.md](users.md#admission)), never in one of a worker's task slots ([sdk-next.md](sdk-next.md#many-calls-at-once-in-one-worker)), and its reads go on. On an object with a lookback, its advance waits too, so a joint action holds back the object's next revision until its outcome.
10. **An attempt refused by rank goes again, and stops when its call does.** When an attempt aborts and every refusal it met was by rank, the method's object sends the action again as attempt + 1, with the same ticket, once it holds every participant's answer to the attempt, or refused its own leg and sent none, and the notice has come that every pledge that refused it ended, wherever it was refused. A refusal for room (rule 6) is retried the same way. The retry also waits for `joint-room` from each holder that refused it for room, and for room for its own answer at its own object. So an attempt of an older action refuses another action at most once at each object they share. The attempt's number and its stage, open, waiting for those notices, or ended, are saved with it, so a successor of the method's object neither starts a retry its predecessor started nor forgets one it owed. The answers and notices it waits for are sent again to a new holder (rules 4, 6 and 7). *(Decided from the wait for every answer to here, but for the room, 2026-12-30.)* An action that a leg's own method refused ends with that refusal, which its caller gets. Once the call is cut short, by its root closing or its deadline passing, no new attempt starts, and the action's outcome is its last attempt's.
11. **A joint action changes only its participants.** A leg makes no call that changes anything else, and the SDK refuses a joint method that makes one (section 8). So nothing outside the participants ever sees a leg that may yet abort.

The holders keep each action's records until every participant has said it has the outcome, and collect them then by the floors of effect records ([foundations.md](foundations.md#r8-effect-keys)), so the records an object keeps are bounded by its open actions and the effect records' windows.

**A caller that does not know the outcome (decided).** A caller whose call was cut short or whose reply was lost does not know whether its transfer took effect, and the action may still be open. A reply that ends without an outcome names the action, and a read of a participant shows its open pledge with the action's id. The rule for paying is to send the same call again under the same effect key, which waits for the action's outcome and returns it, and never pays twice, while the action's records are kept. Once the floors have collected them, a copy answers that the outcome is unknown, as the amendment of effect keys for joint actions says ([foundations.md](foundations.md#amendment-for-joint-actions)), and the caller reads the objects. A call under a new effect key is a new transfer.

**Safety.** Every claim below follows from saved answers and from the order of messages, never from a clock.

- **All or none.** A participant's answer is saved before it is sent and never changes, since a successor loads it with the object (section 2). Every participant therefore computes the AND over the same answers, and commits if and only if every other does. No leg is applied where another was refused, and none is half applied.
- **No leg twice.** A participant keeps the action ids and places it has pledged, committed or released, with the function and argument hash of each, so a copy of the action or a retry under the same id gets the answer saved, and applies nothing again. A leg's sending is claimed as an effect of its saved attempt, and a copy gets the answer saved, so a leg is applied once and sent as often as needed. *(Decided, 2026-12-30.)* A new transfer is a new action, with a new effect key. So the duplication of value that a transfer across two objects invites is impossible by construction.
- **One order at every object.** Take two joint actions X and Y that both commit and share objects A and B. Each object holds at most one open pledge, so at A one of the two was released before the other was pledged. Say X was released at A before Y was pledged there. Suppose Y came first at B instead, so Y's release at B came before X's pledge at B. Y's release at B happened after B received A's answer for Y, which A sent after pledging Y. X's answer from B was sent after B pledged X, and A released X only after receiving it. That is a chain of events, each sent or received before the next, in which Y was pledged at A, then released at B, then X was pledged at B, then released at A. So Y was pledged at A before X was released there, which contradicts X's release coming first. Hence X precedes Y at B as at A. The relation "precedes at some shared object" therefore has no cycle of two, and the same chain argument, applied around any longer cycle, closes on itself in the same way, so committed actions take one order at every object, however many they are.
- **Consequences.** A consequence is an ordinary call to one object, safe by the single-object rule, saved in its sender's outbox until acknowledged, and taken once by its effect key.

**Liveness.** A joint action ends once each participant's hold has a holder and links stay up long enough, the conditions under which any hold makes progress ([L1](facts.md#beneath-the-stack-the-environment)), and every wait in it ends on an event.

- **What a wait points to.** In a joint action a wait points to one of three things, the outcome of a younger action's pledge, a save in progress, or its object's next lull. A method never waits for a leg and an apply never waits on another object (section 2), so no apply or save waits on a pledge. A save ends while its object has a holder, and a lull comes once the apply or save in progress ends. In a lull, the fair order serves every account with waiting work in turn by its weight, and the oldest leg waiting first among legs.
- **No deadlock.** Ranks are a strict total order fixed for each action, and every wait on an outcome points to a younger action, so waits form no cycle. The youngest open attempt waits for no outcome, only for saves and lulls, so each of its legs is judged, and it ends. The attempts that waited for it then go on, and by induction over the attempts open at any moment, every one of them ends.
- **Only an older action refuses.** An open attempt is refused by rank only on meeting the pledge of an older action already open, and a refused attempt goes again only once every pledge that refused it has ended. *(Decided, 2026-12-30.)* Of two open actions only the younger can be refused by the older, never each by the other, and a retry keeps its rank, so no schedule of retries lifts one action past another.
- **Finitely many actions are older.** A worker's counter rises with every action it begins and is saved, so it issues each ticket once across its restarts, and actions with a ticket at most t number at most t for each start that issues tickets. A restart continues its worker's counter, so only workers new to the group, or without a data directory, add starts. A joint action's life is bounded by its call's deadline, so finitely many starts begin within it, and finitely many actions are older than X. The counter also spreads on joint frames, so once X's legs have reached its participants, a worker whose own action meets one of X's objects learns from that object's answer a counter at least X's ticket, and the actions it begins after that are younger than X. No membership frame needs to carry the counter. A counter seeded only from what a restarted worker hears once admitted would stay at 0 until it heard, and would need membership to carry it. A rank by (start, counter) would put every action of one start before or after all of another's, so one worker would win or lose against another for ever.
- **The oldest keeps what it gets, and every action ends.** Take the finitely many actions at least as old as X, by induction from the oldest. Once every action older than Y has ended, no open action is older than Y, so no attempt of Y is refused by rank. Y waits at each of its objects only for saves, lulls and the outcomes of younger actions, is the oldest leg waiting in each lull, and never loses a pledge, since a pledge is never taken back. So Y ends, committed or refused by a method's own judgement, after at most the retries that older actions and room caused. A refusal for room ends when room frees, which the rule of room gives an account within its share, and the argument assumes the action's own account is within its share. By induction X ends.
- **An answer is not lost with a holder.** A participant's saved answer is sent again to a new holder of each other participant, which it learns by following their holds ([replication.md](replication.md#watching-state), the `hold` row), and when a link to a participant opens, and a participant that lacks an answer asks for it. So an answer that left its sender at all reaches every participant through any one that holds it and lives. A leg that a holder received but did not answer before it was lost is sent again to its successor, since its attempt is saved (rule 4), and the successor judges it as new. A leg is applied once and sent as often as needed. *(Decided, 2026-12-30.)*
- **The one block.** An action waits only while some participant whose answer never left it has no holder, because the majority of that object's replicas is lost for good, its fault bound ([L18](facts.md#layer-4-state)). No other participant can decide for it, since that participant may have saved a pledge. NoXerve tells the programs of the participants' workers which action waits and on which object, as a founding that waits on a worker down for good is told ([E5](facts.md#links-membership-and-joining)), and the caller's deadline ends the caller's own wait, with an outcome that may or may not have taken effect, which it settles by reading the objects ([sdk-next.md](sdk-next.md#exactly-once-in-noxerve)).

**Why this needs no coordinator.** The object where the method runs sends the legs, but it decides nothing for the others. Every participant decides its own leg, every participant computes the outcome, and every participant is a replicated object under a hold, so none is a single process whose loss leaves an outcome unknown. A commit whose coordinator holds the decision blocks when that coordinator fails ([L24](facts.md#layer-4-state)). Here the decision is a function of answers that each participant has saved and sends to whichever participant lacks them.

**What must be model checked.** Agreement on joint actions rests on no existing rule of NoXerve. It is a new runtime primitive, and it is built only after a model check in `noxerve-check` passes, with the plants that must fail it ([section 10](#10-how-it-is-checked)).

**Changes decided 2026-12-30.** The joint-action model of section 10 needed each of these, and found the failure it names without it. The owner decided them on 2026-12-30, and each is marked where it stands. Each replaced or added to the first decided text as follows.

1. **Rule 1.** Added that a joint call starts only once its object is free.
2. **Rule 4.** Added that legs go again, since the first text sent no leg again.
3. **Rule 6.** Replaced the refusing holder's "note, in the refused action's account's room, to tell the refused action's object when that pledge ends" with a notice that follows from the saved refusal, and section 7's "the notes of refusals" as room. Added the successor's counter and the release of earlier attempts.
4. **Rule 7.** Replaced asking for a dropped answer again "when it saves its own".
5. **Rule 10.** Replaced going again "on the first notice that what refused it has ended".
6. **Safety and liveness.** Reworded "No leg twice", "Only an older action refuses" and "An answer is not lost with a holder".
7. **Section 10.** Added `a_committed_leg_is_applied` and `an_older_attempt_refuses_an_action_once_at_each_object`, replaced "a pledge" that refused a retry with "every pledge", and named and extended the plants.

## 7. Fairness

**Rule.** No caller buys a place, a deeper past or another caller's room with its as-of, and each pays for the work its own calls cause.

- **Order cannot be claimed.** Order is the worker's admission, by its fair order (section 2). An as-of changes what a call is judged against, never where it goes.
- **The past cannot be stretched.** The lookback is the same for every caller, set by the object type, and counted in periods of revisions, which advance only on the type's declared trigger, by the same rule for every caller. No account or class of caller has a longer one. A claim beyond it is judged against the present, and a claim that cannot be true is refused (section 4).
- **The work is the caller's.** Fetching the objects a call reads, the consequences a call leaves, reading the ring, undoing deltas and running intakes again for a late call are the call's fuel, counted to its calling account in the worker's fair order ([users.md](users.md#fair-order-on-a-worker)). A caller that is always late, truly or not, spends its own share.
- **Room is shared by the rule of room.** The calls waiting in an intake or behind a pledge, the shown revisions, the refusal records, the answers kept early and the pledges an account holds are room *(decided, 2026-12-30)*, split by weight between the accounts that use them ([users.md](users.md#admission)). An account above its share while another waits gets `busy`, definitely, so one account's stream of calls cannot fill an object.
- **Joint actions take turns by age, inside the fair order.** In a lull the fair order chooses between accounts, and rank chooses only between legs, the oldest first. A refused attempt goes again with its own ticket, so it only grows older than the actions begun after it (section 6).
- **Fairness can be checked.** The judgement counts and refusal records say, per account, what was refused and what was judged late (section 4).

## 8. Where it lives

**In the envelope.** These fields join whichever envelope version is unreleased when they are built, under that version, never a version of their own ([protocol.md, section 9.1](protocol.md#91-the-envelope)).

| Frame | New field | Type | Meaning |
|---|---|---|---|
| `call`, `invoke` | `as-of` | array of unsigned integers, optional | the offset, then three integers per entry, the object's place in the call, the epoch and the revision. Absent means no entries and offset 0, by the default rule of section 9.1 |
| `reply` | `at` | array of two unsigned integers, optional | the (epoch, revision) the call was applied in or read at, on replies from objects whose type has a lookback |
| `reply`, failure | `as-of-refusal` | map of `reason` (text) and `at`, optional | for a call refused by section 4, the reason and the object's present (epoch, revision); the failure's kind is `invalid` |
| `joint-leg` | `action` (effect key and attempt), `ticket`, `place`, `participants`, `as-of`, `function`, `args`, `args-hash` | | a leg of a joint action, sent by the holder of the method's object |
| `joint-answer` | `action`, `participant`, `pledged`, `blocker`, `holds` | | a participant's saved answer, to every other participant, sent again to a new holder and sent back to a participant that lacks it; `blocker` names the older action that refused it, or room, and `holds` the participants whose answers the sender holds |
| `joint-ask` | `action`, `holds` | | a participant that saved its answer asks for the answers it lacks |
| `joint-ended` | `action`, `refused` | | the holder that refused an attempt by rank tells that attempt's object that the pledge which refused it has ended |
| `joint-room` | `action`, `account` | | under rule 6's refusal for room, a holder that saved `no-room` for an attempt tells that attempt's object that room for the account is free again |
| `joint-outcome` | `action`, `participant` | | a participant has the outcome, so the others may collect the action's records |

Every `joint-*` frame also carries `counter`, its sender's ticket counter, at most 9 bytes. A watch batch of an object whose type has a lookback carries the (epoch, revision) it shows.

**In WIT level 2.** Level 2 is not released either, so its types may still change ([packages.md](packages.md#api-levels)).

- `call.call` and `call.invoke` keep their signatures. NoXerve fills a worker's as-of from its call tree, so no component names a revision or sets an offset.
- A new interface, `as-of`, is imported by components whose object types declare a lookback. Its `seen` returns, for the object a method runs on or a participant it names, the judged revision's encoded state, whether the call was beyond the ring, the revision the entry named, and the clamped offset.
- The `failure` of level 2 gains the case `as-of`, with the reason and the object's present revision.
- The client component's call takes an offset, which only the client's program supplies. The entries it fills itself from what it received.

**In the SDK.** The surface below is decided for every object, with or without a lookback. An author declares the lookback, the offset limit and the advance with the object, the advance as a method with its trigger or as every call, and reads the past through one call. A lookback of 0 is the default, and an object without one writes nothing new.

```rust
#[noxerve::object(lookback = 12, offset_limit = 16)]
impl Arena {
    #[advance(rate_hz = 60)]
    fn step(&mut self, elapsed: u32) {
        self.move_everything(elapsed); // by elapsed periods of 1/60 s
    }

    pub fn fire(&mut self, shot: Shot) -> Outcome {
        let seen = noxerve::seen(self); // the arena as the shooter saw it
        match seen.state().hit(&shot, seen.offset()) {
            Some(target) => self.damage(target, shot.power), // applied to the present
            None => Outcome::Missed,
        }
    }
}

#[noxerve::object]
impl Account {
    pub fn pay(&mut self, to: Joint<Account>, amount: u64) -> Result<(), Short> {
        if self.balance < amount {
            return Err(Short); // this object's leg refuses, so the action aborts
        }
        to.credit(amount); // the payee's leg, judged and pledged at its holder
        self.balance -= amount;
        Ok(())
    }
}

#[noxerve::object(lookback = 256, advance = every_call)]
impl Document {
    pub fn edit(&mut self, change: Change) -> Result<(), Stale> {
        let seen = noxerve::seen(self); // the text its writer saw
        self.text.place(change, seen.state()) // placed into the text as it is now
    }
}
```

- `noxerve::seen(self)` is the object as the call's caller saw it, or the present, with `seen.beyond()` saying which. With a lookback of 0 it is always the present.
- `#[advance(rate_hz = ...)]`, `#[advance(every = ...)]` or `#[advance(all_of)]` names the type's advance method and its trigger, and the method takes `elapsed`. `advance = every_call` on the object makes every call an advance. The advance method is not callable by any caller. A type with a lookback above 0 that declares no advance, or two, does not compile (`lookback_without_a_declared_advance`), nor does an advance method without a trigger (`advance_without_a_trigger`). A counting trigger needs `ceiling_hz`, and the method of an `all_of` advance also takes the set of participants that sent. `rest_when_idle` on the object lets its pace rest while it is idle.
- A parameter of type `Joint<T>` makes the object a participant of the call's joint action, and each of its methods called there records a leg and returns nothing. The method's own changes to `self` are its own leg. The method's caller gets `Ok` when every leg pledged and the action committed, and otherwise the refusal, with the participant and reason that refused. A joint method that makes any other changing call does not compile (`joint_with_effect`), nor does a leg that takes `Joint` participants itself (`nested_joint`), nor a method with more than 7 `Joint` participants (`joint_too_wide`). A method that reads state of any kind, an object, a register, a map or another service, by a key it computes does not compile either (`read_of_a_computed_key`).
- The manifest form is `lookback`, `offset-limit`, `advance`, one of `{ method = "close", rate-hz = 10 }`, `{ method = "close", every = 100, ceiling-hz = 1 }`, `{ method = "step", all-of = true, ceiling-hz = 2 }` or `every-call`, and `rest-when-idle`, on the object's entry in `[state]`, for languages that write the manifest by hand.

The holder's bookkeeping, the ring, shown revisions, refusals, counts, intakes, fetched reads, the outbox, pledges, tickets and answers, is NoXerve's, inside the deterministic core, and the author sees none of it.

## 9. What it costs

**Bytes on a call.** Measured from the encoding of section 5 of the protocol, for a call between two workers of one group with the fields that section 9.3 has (a 10-byte key, a 16-byte request id, a root, a mark and a credential number), and a small argument, which is 196 bytes. These are design figures, and `bench-costs` holds the real ones in `counts.json` once the field is built.

| Call | As-of | Bytes added | Share |
|---|---|---|---|
| a call to a type with a lookback of 0, or whose caller saw nothing of its target | none, absent on the wire | 0 | 0% |
| a call from a service, one entry | offset 0, epoch 7, revision 1,204,331 | 15 | 7.7% |
| a call from a client, one entry | offset 16, the same entry | 15 | 7.7% |
| two objects | two entries | 22 | 11.2% |
| the most a frame may carry | 8 entries with 64-bit epochs and revisions, the offset at 64 bits | 169 | 86% |

A reply from an object whose type has a lookback gains `at`, 10 bytes on a 38-byte reply of a small value. A refused call's failure gains about 30 bytes.

**What a type with a lookback of 0 pays.** Nothing. Its calls carry no entries, its replies no revision, and its holder keeps no ring beyond its present, no shown revisions and no counts, and applies its calls in their order of admission. A pace it declares, as a batch auction does, costs what a pace costs, below. Only a joint action it takes part in costs it anything, and that is the cost of the joint action below.

**A pace.** An object with a pace of R advances a second costs, while it does not rest, R runs of its advance a second, charged as fuel, and R saves of one revision's delta to each of its replicas. With deltas of D bytes and three replicas, that is R · D bytes a second to each replica and 3 · R · D in all, 120 KB a second to each and 360 KB a second in all at 60 a second and 2 KB. An advance whose intake changed nothing saves only a header. Each worker runs one timer for every paced object it holds, so the cost grows with the number of paced objects, never with the nodes, and a resting object costs nothing.

**History.** For an object of encoded size S with a lookback W and a full copy every K revisions, the ring costs

- (W + 1) · S as copies;
- (⌈W / K⌉ + 1) · S + W · D as undo deltas, where D is the bytes an intake overwrites;
- (⌈W / K⌉ + 1) · S + W · C as the call log, where C is the bytes of an intake's calls.

Whatever its form, a type's ring is held to (W + 1) · S at most a platform limit in bytes, and to `W_max` revisions. An object of 50 KB with W = 15 keeps 800 KB as copies, or 180 KB as deltas of 2 KB with K = 8. The ring is charged as the object's own state is, to its installation's allotment, or to the caller for state kept for a caller ([users.md](users.md#the-caller-pays-for-what-it-makes-a-service-keep)). Each shown revision costs about 32 bytes while it is in the ring, each refusal record about 48 bytes, both charged to the calling account, and the counts a few bytes per account, reason and distance that occur.

**Reads and consequences.** A call that reads another object costs one fetch before its intake, and the revision and value read saved with it, both charged to its calling account. A consequence costs its place in the outbox until its target acknowledges it, charged to the account of the call that left it.

**Judging.** A call inside the lookback costs one run of its method and one read of a kept revision (section 5). A method that tests many things against the past, such as one shot against every target in a crowded world, does it in two passes. A cheap test runs against a small summary of each revision, such as the space each thing swept over the lookback, and a full judgement only for the things that test found. The SDK is to offer that summary as a helper over the ring.

**Joint actions.** With n participants, n − 1 legs and n · (n − 1) answers, at most 8 · 7 = 56, plus the answers sent back to a participant that lacks them, and per participant one save to pledge and one to commit or release. The action waits one leg's delay, one save and one answer's delay before each participant knows the outcome. Each participant's other changes wait that long too, so one pledge per object makes a busy object, such as an account that many pay into, a serial point for joint actions. Credits to one account commute, and pledges of commuting legs that share an object are the first refinement, built next once measured (decided). One pledge per object is what release has. On an object with a lookback, a pledge holds back the next advance until its outcome, so a type that advances at a steady pace, such as a game's world, reaches other objects by consequences, and keeps joint actions for value that must move together.

**Determinism.** A ring rebuilt by undoing deltas or by running intakes again must give the bits it gave the first time, on every replica and every successor. Inside WebAssembly NaNs are canonical, relaxed SIMD is off and threads are off (D1), and state is saved in its canonical encoding, so no padding or uninitialised byte enters it. Each saved revision also carries a hash of its encoded state, and a successor or the simulator that rebuilds a revision compares the hash, so a divergence is found, not trusted away.

## 10. How it is checked

**Law tests** of the object's state machine, each named after its law and each with a planted bug that must fail it.

- `lookback_zero_applies_calls_in_the_order_of_admission`, `lookback_zero_judges_every_call_at_the_present`, and `lookback_zero_sends_and_keeps_nothing`;
- `an_as_of_never_changes_the_order`, which permutes the as-ofs of an intake and checks that the order stays;
- `only_the_advance_closes_an_intake`, for an advance that is a method and for every call;
- `a_result_depends_only_on_its_as_of_arguments_reads_and_intake`, and `an_offset_never_chooses_an_intake`;
- `every_k_admits_an_advance_after_k_calls`, and `all_of_admits_an_advance_once_every_participant_has_sent`;
- `a_pace_survives_a_handover`, `a_pace_stops_when_its_holder_loses_the_hold`, `a_late_holder_runs_one_advance_with_its_elapsed_periods`, `elapsed_is_saved_with_its_intake`, `a_pace_rests_while_its_object_is_idle`, `elapsed_counts_from_the_current_holders_raise`, and `a_schedule_runs_a_missed_job_once`;
- `a_silent_participant_only_slows_the_object_to_its_ceiling`, `a_second_input_of_one_account_waits_for_the_next_intake`, `a_timer_advance_precedes_the_calls_that_arrive_after_it`, and `a_counting_trigger_without_a_ceiling_is_refused_when_packed`;
- `an_apply_never_waits_on_another_object`, and `a_leg_that_meets_an_apply_or_a_save_waits_for_the_next_lull`;
- `a_replay_reads_what_the_first_run_read`, for every form of the ring;
- `a_consequence_is_sent_until_acknowledged_across_handovers`, and `a_consequence_runs_once`;
- `a_revision_is_issued_once_across_handovers`;
- `published_revisions_are_never_rewritten`;
- `every_impossible_as_of_is_refused_before_the_method_runs`, one case per reason, `a_refusal_names_its_reason_and_the_present`, and `a_former_holder_answers_unavailable`;
- `beyond_the_ring_a_call_is_judged_against_the_present`, and `inside_the_ring_a_call_is_judged_against_the_revision_it_names`;
- `a_shown_revision_never_falls`, `frames_out_of_order_are_not_refused`, and `lookback_zero_ignores_entries`;
- `an_offset_is_clamped_to_its_limit`;
- `the_ring_keeps_the_revisions_within_lookback_periods`, and `a_rebuild_undoes_at_most_k_deltas`;
- `a_late_call_takes_no_effect_twice`;
- `a_rebuilt_revision_has_its_saved_hash`.

**Model checks, required before joint actions are built.** In `noxerve-check`, with three or four objects whose holders are real hold state machines, two or three joint actions over them, answers lost, duplicated and reordered, holders that fail or hand over in the middle of an action, and callers whose as-ofs lie. Tickets enter the model by their values, which stay small with a bounded number of actions, so the state space is finite, and a lasso search under fair links finds any schedule that repeats for ever without a commit. *(Decided, 2026-12-30.)*

- `a_joint_action_commits_everywhere_or_nowhere`, and `a_committed_leg_is_applied` *(Decided, 2026-12-30.)*;
- `no_leg_takes_effect_twice`;
- `joint_actions_take_one_order_at_every_object`;
- `value_is_conserved_across_transfers`;
- `every_wait_points_to_a_younger_action_a_save_or_a_lull`;
- `the_oldest_action_never_loses_a_pledge`;
- `a_retry_keeps_its_ticket`;
- `a_retry_starts_only_after_every_pledge_that_refused_it_ended`, and `an_older_attempt_refuses_an_action_once_at_each_object` *(Decided, 2026-12-30.)*;
- `every_joint_action_ends_once_its_objects_have_holders`, under fair links;
- `a_handover_moves_the_present_shown_revisions_and_pledges_in_one_step`, and `two_handovers_of_one_object_are_serial`.

**Plants that must break them.** Each is a bug the checks must find.

- an answer sent before it is saved, so that a successor answers otherwise;
- a commit on a majority of answers instead of all;
- a holder that waits for every open pledge, whatever its rank;
- a holder that refuses every leg that meets a pledge, whatever its rank, against a triangle of payments (A pays B, B pays C, C pays A) that then never commits;
- a leg refused for meeting an apply or a save (`refuses-a-leg-during-a-save`, `no_leg_is_refused_for_an_apply_or_a_save`), so that an attempt pledged at one object and refused at another's save, and then the reverse, never commits *(Decided, 2026-12-30.)*;
- a rank raised by the refusals an action has met, against the triangle of X over P and R, Y over P and Q and Z over Q and R, where each round X pledges P, Y is refused at P and releases Q, Z pledges R, X is refused at R and releases P, Y pledges Q and Z is refused at Q, and all return one refusal higher;
- a ticket a caller supplies, or a counter that does not spread on joint frames, or a successor's counter that starts again from 0 (`resets-the-successor-counter`), or a retry with a fresh ticket (`retries-with-a-fresh-ticket`) *(Decided, 2026-12-30.)*;
- a read from whatever the worker last received, so that a replay reads otherwise;
- an outbox kept only in memory, so that a consequence is lost with its holder;
- an apply that waits on another object;
- a retry that starts before the pledge that refused it ended, or on the first notice while another pledge that refused it is open (`retries-on-the-first-notice`, rule 10) *(Decided, 2026-12-30.)*;
- a successor that forgets a saved retry, or runs a saved attempt again (`forgets-a-saved-retry`, `restarts-a-saved-retry`, rule 10) *(Decided, 2026-12-30.)*;
- a leg of a retry that leaves the earlier attempts as they are, so that a participant refuses it by its own action's pledge (`keeps-a-stale-attempt`, rule 6) *(Decided, 2026-12-30.)*;
- a commit saved and its leg applied only where the method ran (`applies-only-at-the-origin`) *(Decided, 2026-12-30.)*;
- legs served in the order they came, not the oldest first (`serves-the-room-in-order`, rule 2) *(Decided, 2026-12-30.)*;
- a holder that admits another change while its pledge is open;
- a holder that releases its pledge once its answer is saved and applies the leg when it commits anyway, so two objects apply two actions in opposite orders (`releases-the-pledge-on-saving`, `joint_actions_take_one_order_at_every_object`) *(Decided, 2026-12-30.)*;
- a handover that drops a pledge, or moves the object before its pledges;
- leg ids or argument hashes not kept, so that a retried transfer applies twice;
- answers not sent back to a participant that lacks them, so that an action waits on a participant that has a holder;
- a leg not sent again when its link opens or its participant has a new holder (`sends-no-leg-again`, rule 4) *(Decided, 2026-12-30.)*;
- a `joint-ended` notice not sent again when its link opens or the refused action's object has a new holder (`sends-no-notice-again`, rule 6) *(Decided, 2026-12-30.)*;
- a holder that judges beyond the ring at the oldest kept revision;
- an order taken from the offset, or from the entries;
- a pace that keeps running after its holder lost the hold, or that a successor does not take over;
- an advance that a caller may call;
- a pace that makes up missed periods in a burst, or an `elapsed` not saved with its intake, so that a replay steps otherwise;
- an offset that chooses the intake a call joins;
- a counting trigger with no ceiling, so that one silent participant stops the object for every caller;
- `elapsed` carried across a handover from a former holder's clock.

For refusal for room (rule 6), also these, each with the property it breaks.

- a leg admitted without its answer's room reserved (`admits-without-reserving`, `an_object_keeps_room_for_every_answer_it_admitted`);
- a `no-room` that aborts nothing, so its attempt waits for ever (`a-refusal-for-room-does-not-abort`, `every_joint_action_ends_once_its_objects_have_holders`);
- a retry that does not wait for `joint-room`, refused for room attempt after attempt (`retries-before-room-frees`, `no_action_reaches_its_deadline`);
- a refusal for room whatever the age of what holds the room, so a younger action aborts an older one (`refuses-for-room-regardless-of-age`, `only_an_older_action_refuses_a_leg`);
- a `no-room` sent without being saved, so a copy of its leg is pledged after its origin aborted it (`answers-no-room-without-saving`, `a_joint_action_commits_everywhere_or_nowhere`);
- a `joint-room` not sent again when its link opens (`sends-no-room-again`, `every_joint_action_ends_once_its_objects_have_holders`);
- an origin whose answer frees its room at the attempt's outcome, while it still lacks answers (`frees-the-origins-room-at-its-outcome`, `an_object_keeps_room_for_every_answer_it_admitted`);
- a leg, a call or a retry that takes room while an older leg of its account waits there for it (`admits-ahead-of-an-older-waiting-leg`, `freed_room_goes_to_the_oldest_waiting_leg`);
- legs that wait for room placed only when they arrive, so room that frees is left empty while a leg waits for it (`serves-freed-room-late`, `a_leg_waits_for_room_only_while_it_is_full`).

**Checked by the joint-action model.** `joint_model` in `noxerve-check` drives each holder's own steps, over objects whose holder changes in one step, which every other holder learns of in that step. Its configurations are bounded, and each has a purpose. The triangle, in which each action meets the next. Two payments each way between two objects, begun at once, which meet at both. One transfer over three objects, refused by one leg's method or committed. Two transfers over three objects each that share two, where a retry meets a pledge of its earlier attempt. Two payments into an object while it pays a third, where both legs wait behind its own pledge. A transfer beside ordinary calls, a consequence through the outbox, and tickets that spread between workers. Every property above holds in every state of each, but the two on handovers, together with `only_an_older_action_refuses_a_leg`, `the_oldest_waiting_leg_is_served_first`, `a_pledge_is_kept_until_its_outcome`, `no_leg_is_refused_for_an_apply_or_a_save`, `a_saved_answer_never_changes`, `an_action_begun_after_hearing_of_another_is_younger`, `a_consequence_runs_once` and `no_action_reaches_its_deadline`. Two transfers that share two of three objects, where a retry meets a pledge of its earlier attempt in fewer states. `the_oldest_action_never_loses_a_pledge` is checked by two properties, since a pledge is lost to a refusal, which `no_other_action_refuses_the_oldest` covers, or to a release or a handover, which `a_pledge_is_kept_until_its_outcome` covers. In the plans with limited room, `an_object_keeps_room_for_every_answer_it_admitted`, `freed_room_goes_to_the_oldest_waiting_leg` and `a_leg_waits_for_room_only_while_it_is_full` hold too, the second checked across each step, and `only_an_older_action_refuses_a_leg` and `no_other_action_refuses_the_oldest` cover refusals for room. `an_older_attempt_refuses_an_action_once_at_each_object` counts refusals by rank only, so how often an action is refused for room is bounded only by `no_action_reaches_its_deadline`. Each run below searches every order of every frame, unless it says otherwise, and states its budget of faults.

**On every change**, each with a lasso search under weak fairness of starts, deliveries, calls and saves unless it says otherwise.

- The triangle and the payments each way, without faults, and with one closed link, one frame twice or one handover, each alone. The largest is the triangle with a handover, at 34 million states (4.9 million unique) in 43 seconds and 5.5 GB.
- The transfer over three objects, refused without faults, and committed with one handover and one answer dropped for room.
- The two transfers that share two of four objects, without faults and without a lasso search, at 41 million states (5.3 million unique) in 30 seconds.
- The two transfers that share two of three objects, without faults, and with one closed link or one frame twice, each alone, and with one handover alone without a lasso search, at 86 million states (12 million unique) in 58 seconds and 5.8 GB.
- The payments into one object and the transfer beside calls, without faults.
- The consequence, with one closed link, one frame twice and one handover together.
- The tickets, without faults and with one handover.
- For refusal for room, the payments each way and the triangle with one limited account and room for one answer at each object, without faults and with one closed link. With one pledge per object, their room is full only with an object's own pledge, so rank decides every leg, and they search the same states as the plain payments each way and triangle.
- For refusal for room, the payments into one object with one limited account and room for one, without faults, and with one closed link, one frame twice or one handover, each alone, the largest at 1.3 million states (224 thousand unique). The same with two limited accounts, without faults only. The two plans over four objects, without faults, the one by a participant of three with one answer dropped for room. Refusals for room come only from the payments into one object with one limited account and from these two plans. Two plans over three and four objects, without faults, each reach one clause of room by age. In the first, Q's payment over Q, O and H begins before O's over O, H and Q, so O's is refused by rank at Q and aborted at O while H's answer is out, and Q's leg then waits at O for the room O's attempt keeps. Q's payment has three participants so that, once admitted at O, its answer stays open there until H answers: a payment of two would commit in the step it is admitted, and room taken too early would never be seen. In the second, C's older leg waits at O for the room O's own payment holds, P's pledge refuses that payment, and P's notice that it ended may reach O before its refusal, so O's retry is ready in the step the room frees and must leave it to C's leg. A step ends with a leg waiting for room only when its account's room there is full, so a joint call that begins never meets an older leg waiting for that room. The rule that the oldest waiting leg is served first matters only within the step that frees the room, for a retry ready in that step and for a leg that arrives in it.

**Each night**, without a lasso search.

- The triangle with one closed link and one frame twice together, and with one frame twice and one handover together, the larger at 277 million states (32 million unique) in 3.5 minutes and 12 GB.
- The payments each way with one closed link, one frame twice and two handovers, of one object or of both.
- The transfer over three objects with one closed link, one frame twice, one handover and one answer dropped, and the tickets with one closed link, one frame twice and one handover.
- The payments into one object with one handover.
- For refusal for room, the one by a participant of three, with one answer dropped and one closed link, at 93 million states (13 million unique) in 66 seconds and 9.5 GB.
- By random walks of 50 million states each, since their every order passed 15 GB. The triangle with one closed link, one frame twice and two handovers. The two transfers that share two of four objects with one closed link, one frame twice and one handover. For refusal for room, the two plans over four objects with one handover, the first also with one answer dropped.

A call's attempts are bounded by its deadline. Since an attempt of an older action refuses another action at most once at each object they share, an action needs at most one attempt more than the attempts of older actions, each counted once for each object it shares with them. That is 4 for the triangle and the payments into one object, and 3 for the payments each way and the two transfers that share two objects. With refusal for room the plans keep these bounds, and the model checks them, but no argument bounds the refusals for room by age alone. The model checks that no action reaches that bound, and that in every state either every action has ended or a step other than a fault can be taken. Each plant above that concerns joint actions is a switch the planted-bugs job turns on. Each names the property it must break, and its check fails only if that property's counterexample is found.

**Still required before joint actions are built.** The joint-action model leaves these to the model checks this section requires.

- real hold state machines under each object, in place of a holder that changes in one step;
- three or four objects with two or three joint actions under every fault, beyond the sizes above;
- callers whose as-ofs lie;
- `a_handover_moves_the_present_shown_revisions_and_pledges_in_one_step`, with shown revisions;
- `two_handovers_of_one_object_are_serial`, and frames sent to a former holder before a peer learns of the new holder;
- liveness under fair links whose faults are not bounded, since every run above has a bounded budget of faults;
- the copies of a call under R8, and argument hashes;
- a handover that moves an object before its pledges;
- records collected by their floors;
- replayed reads, and the as-of and pace.

**In the simulator.** `noxerve-sim` runs groups of objects at 1,000 workers on every change and 5,000 nightly, with honest callers late by a spread of revisions and lying callers that claim the oldest kept revision, revisions never issued, offsets out of their limit and floods of calls. Its limits are that what a liar gains is bounded by W and by nothing else, that the bytes of the as-of stay within the table above, that the ring stays within its bound, that an account that floods late calls pays their fuel while another account's share holds, and that transfers under failing holders conserve value.

**Costs.** `bench-costs` counts the as-of's bytes on calls and replies and the reads of the ring in `counts.json`, and `hot_paths_are_shallow` holds the path of a call to an object to its depth, since the as-of adds a comparison in the object's own step, no module and no wait.

## The decision checklist

1. **Tier.** Judging by the as-of is part of the keyed object, a service primitive, built on the `hold` and effect keys. The joint action is a new runtime primitive, an object of the ontology ([foundations.md, section 19](foundations.md#19-objects-revisions-and-joint-actions-planned)) with the laws of section 10.
2. **Rung.** One object's order and judgement are rung 3, by its hold, with no coordination added. A joint action is rung 3 at each participant, and its outcome is computed from saved answers, rung 1, with no agreed sequence. It cannot be rung 2, since a transfer that keeps a balance above zero is not invariant-confluent ([foundations.md](foundations.md#when-coordination-is-needed)).
3. **Logical time.** No clock is read inside NoXerve. Revisions and epochs are counters, an advance is an event of the object's admission sequence, which a rate trigger's timer inserts as any arrival lands in it, the offset is caller data that NoXerve only clamps, and every wait ends on an event, which is an advance, a saved revision, an answer, a hold's change of holder, a link that opens, a lull, a fetch or the end of another action's pledge.
4. **One owner per mechanism.** The holder's order, ring and judgement are the object's state machine's, in the deterministic core. Joint actions are one runtime primitive. The fair order and the rule of room stay [users.md](users.md)'s.
5. **Laws and tests.** Section 10.
6. **Declare what, never who or where.** A service declares a lookback, an offset limit and an advance per object type. Nothing names a worker, a node or a moment.
7. **Depth and span.** No module and no wait on a call to one object without a lookback. A call to one whose trigger is not every call waits for its intake's advance, which its judging needs, and a joint action waits for one round of legs and answers, which its atomicity needs.

## What NoXerve does not build

- **An order taken from what callers claim.** No as-of, offset or caller timing buys a place. Order is the worker's admission.
- **A clock inside NoXerve, or clocks kept in step between nodes.** No two clocks can be kept closer than their delays allow ([L5](facts.md#beneath-the-stack-the-environment)), and a decision by clock breaks when one drifts. The offset is the caller's, and orders nothing. A rate trigger reads the host's clock only in the holder's driver, to insert advance events into the admission order, and decides no result.
- **Rewriting the past.** No published revision is run again, and no message between objects is retracted, so nothing cascades. Late calls are judged against the past and applied to the present.
- **A judgement at the ring's edge.** Beyond the ring a call is judged against the present.
- **A list of everything a caller has seen, or one counter for a service.** The first grows with the writers, the second can be pushed to its limit by one forged value. Entries name only the objects a call touches.
- **Signatures on entries.** Each holder checks only its own object's entries against its own counter.
- **A coordinator or a sequencer for actions across objects.** Each participant judges its leg and computes the outcome.
- **A pledge that yields.** A pledge may already have committed elsewhere, so it is never taken back for an older action. The older action waits.
- **A longer lookback for some callers.** The lookback belongs to the object type and is the same for all.
- **Detection of cheating by timing statistics.** NoXerve refuses what cannot be true and counts what it refused and judged late. What a service concludes from those counts is the service's.
- **Physics, interpolation or hit tests.** They are the service's methods. NoXerve keeps the ring and runs the method against it.
- **A driver program for advances, or a second pace mechanism.** The holder keeps the pace, so no program outside NoXerve, and no single point, drives an object, and a schedule is an object with a pace.
- **An opt-in.** Every call carries its as-of, and a lookback of 0 is the default.
- **A new compare-and-set for registers.** A register's compare-and-set already judges a write against the exact value read, and a register has no holder to keep a ring.
