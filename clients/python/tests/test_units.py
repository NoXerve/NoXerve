"""Unit tests that need no worker: BLAKE3, tokens, the sink fence and the
client's hold, which the worker's answers decide (protocol.md, section
9.5.1)."""

import pytest

from noxerve import Certificate, Duplicate, GivesWay, SinkFence, Stale, Token
from noxerve._blake3 import blake3
from noxerve.client import Client, Hold


def test_blake3_known_digests():
    assert blake3(b"").hex() == "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    assert blake3(b"abc").hex() == "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"


def test_tokens_order_by_epoch_then_sequence():
    assert Token(1, 9) < Token(2, 0) < Token(2, 1)
    assert str(Token(3, 4)) == "3.4"


def test_sink_fence_refuses_stale_and_duplicate_effects():
    fence = SinkFence()
    fence.accept(Token(1, 1), "a")
    fence.accept(Token(1, 2), "b")
    with pytest.raises(Duplicate):
        fence.accept(Token(1, 2), "b")
    with pytest.raises(Stale) as stale:
        fence.accept(Token(1, 1), "c")
    assert stale.value.newest == Token(1, 2)
    # A refused effect changes nothing.
    assert fence.newest == Token(1, 2) and len(fence) == 2
    fence.accept(Token(2, 1), "c")
    assert fence.newest == Token(2, 1)


def test_a_new_holder_raises_the_fence_before_it_reads():
    fence = SinkFence()
    fence.accept(Token(1, 0), "a")
    fence.raise_to(Token(2, 0))
    with pytest.raises(Stale):
        fence.accept(Token(1, 0), "b")
    with pytest.raises(Stale):
        fence.raise_to(Token(1, 0))
    # Raising again to the newest changes nothing; no effect was taken.
    fence.raise_to(Token(2, 0))
    assert len(fence) == 1


class _Answers:
    """Stands in for the client: answers hold questions in turn, and keeps
    what was asked."""

    def __init__(self, *answers):
        self.answers = list(answers)
        self.asked = []

    def _hold_op(self, name, op, deadline=None):
        self.asked.append(op)
        return 0, self.answers.pop(0)


def _held(epoch: int) -> dict:
    return {"held": {"token": {"epoch": epoch, "sequence": 0}}}


def _granted(epoch: int) -> Certificate:
    return Certificate(Token(epoch, 0), 7, 1, ())


def test_the_workers_answer_decides():
    client = _Answers(_held(2), _held(2), "not-held")
    hold = Hold(client, "leader", Token(2, 0), _granted(2))
    assert hold.held()
    assert hold.confirm()
    # Without a question, the last answer.
    assert hold.held(refresh=False)
    assert not hold.held()
    assert not hold.held(refresh=False)
    # Once lost, no more questions, and nothing to release.
    assert not hold.confirm()
    assert not hold.release()
    assert client.asked == ["held", "confirm", "held"]


def test_a_try_that_gives_way_says_so():
    client = _Answers("gives-way")
    with pytest.raises(GivesWay):
        Client.hold(client, "leader", wait=0)
    assert client.asked == ["try"]


def test_another_grant_ends_this_hold():
    hold = Hold(_Answers(_held(3)), "leader", Token(2, 0), _granted(2))
    assert not hold.held()
    assert not hold.held(refresh=False)


class _EchoLink:
    """A link whose worker says hello to the client's hello, answers every
    call with `denied`, and keeps the frames it was sent."""

    peer_id = bytes(32)

    def __init__(self):
        import queue

        self.sent: list[dict] = []
        self.inbox: queue.Queue = queue.Queue()

    def send(self, payload: bytes) -> None:
        from noxerve import datatype

        frame = datatype.loads(payload)
        self.sent.append(frame)
        if "hello" in frame:
            from noxerve.client import VERSION

            self.inbox.put(datatype.dumps({"hello": {"version": VERSION, "service": "org.example.jobs"}}))
        if "call" in frame:
            failure = {"kind": "denied", "message": "no"}
            self.inbox.put(datatype.dumps({"reply": {"id": frame["call"]["id"], "result": {"Err": failure}}}))

    def recv(self):
        return self.inbox.get()

    def close(self) -> None:
        self.inbox.put(None)


def test_a_call_credential_crosses_the_connection_once():
    from noxerve import CallFailed
    from noxerve.client import Client

    link = _EchoLink()
    client = Client(link, call_credential=b"token")
    calls = []
    for credential in (None, None, b"other", b"other", None):
        if credential is not None:
            client.present(credential)
        with pytest.raises(CallFailed) as failed:
            client.call("org.example.jobs", "jobs.whoami")
        assert failed.value.kind == "denied"
        calls.append(link.sent[-1]["call"])
    client.present(None)
    with pytest.raises(CallFailed):
        client.call("org.example.jobs", "jobs.whoami")
    calls.append(link.sent[-1]["call"])
    client.close()
    assert [(c.get("credential"), c.get("credential-ref")) for c in calls] == [
        (b"token", 1),
        (None, 1),
        (b"other", 1),
        (None, 1),
        (None, 1),
        (None, None),
    ]


class _RefusingLink:
    """A link whose worker refuses the hello and closes the connection."""

    peer_id = bytes(32)

    def __init__(self):
        import threading

        self.sent: list[dict] = []
        self.hello = threading.Event()
        self.read = False

    def send(self, payload: bytes) -> None:
        from noxerve import ConnectionClosed, datatype

        if self.read:
            raise ConnectionClosed("[Errno 32] Broken pipe")
        self.sent.append(datatype.loads(payload))
        self.hello.set()

    def recv(self):
        from noxerve import datatype

        # The worker refuses once it has read the hello.
        self.hello.wait()
        if not self.read:
            self.read = True
            return datatype.dumps({"refused": {"id": 0, "reason": "denied", "message": "no"}})
        return None

    def close(self) -> None:
        self.hello.set()


def test_a_client_sends_nothing_but_its_hello_until_the_worker_said_hello():
    # The refusal ends the wait for the worker's hello, and the call never
    # goes out (protocol.md, section 9.1).
    from noxerve import Refused
    from noxerve.client import Client

    link = _RefusingLink()
    client = Client(link)
    with pytest.raises(Refused) as refused:
        client.call("org.example.jobs", "jobs.whoami")
    assert refused.value.reason == "denied"
    assert [list(f) for f in link.sent] == [["hello"]]
    client.close()


class _SilentLink(_RefusingLink):
    """A link whose worker never says hello, until the client closes it."""

    def __init__(self):
        import threading

        super().__init__()
        self.closed = threading.Event()

    def recv(self):
        self.closed.wait()
        return None

    def close(self) -> None:
        self.closed.set()


def test_a_call_whose_request_never_went_out_did_not_run():
    # The deadline passes while the client waits for the worker's hello, so
    # the call went nowhere, and its outcome is known.
    from noxerve import CallFailed
    from noxerve.client import Client

    link = _SilentLink()
    client = Client(link)
    with pytest.raises(CallFailed) as failed:
        client.call("org.example.jobs", "jobs.whoami", deadline=0.05)
    assert failed.value.kind == "timeout" and not failed.value.unknown
    assert [list(f) for f in link.sent] == [["hello"]]
    client.close()


class _ProvingLink(_EchoLink):
    """An echo link that exports fixed bytes, as a handshake would."""

    def export(self, label: bytes) -> bytes:
        return bytes([len(label)]) * 32


def test_a_hello_carries_the_proof_of_the_secret_never_the_secret():
    from noxerve import PeerKey
    from noxerve.client import DIAL, PROOF_LABEL, Client, proof

    secret = b"the secret this group shares"
    key = PeerKey.generate()
    link = _ProvingLink()
    client = Client(link, secret=secret, key=key)
    (hello,) = [f["hello"] for f in link.sent if "hello" in f]
    assert hello["proof"] == proof(secret, link.export(PROOF_LABEL), DIAL, key.peer_id)
    assert secret not in datatype_dumps({"hello": hello})
    client.close()


def test_a_short_secret_is_refused():
    from noxerve.client import Client

    with pytest.raises(ValueError):
        Client(_ProvingLink(), secret=b"too short")


def datatype_dumps(frame) -> bytes:
    from noxerve import datatype

    return datatype.dumps(frame)


def test_a_credential_that_is_no_admission_credential_is_refused():
    import json
    import pathlib

    from noxerve.client import Client, _is_credential

    vectors = pathlib.Path(__file__).parents[3] / "spec" / "vectors" / "credentials.json"
    for made in json.loads(vectors.read_text())["credentials"]:
        well_formed = made["name"] != "garbage"
        assert _is_credential(bytes.fromhex(made["bytes"])) == well_formed, made["name"]
    for raw in (b"the secret this group shares", bytes(range(32)), b"\x12\x05abc"):
        assert not _is_credential(raw)
        with pytest.raises(ValueError):
            Client(_ProvingLink(), credential=raw)
        with pytest.raises(ValueError):
            Client.connect_unix("/nonexistent/socket", credential=raw)


# ----- one deadline, from the moment a request starts ----------------------


class _SilentLink:
    """A link whose worker answers nothing, and says hello only when told
    to; it keeps the frames it was sent."""

    peer_id = bytes(32)

    def __init__(self):
        import queue

        self.sent: list[dict] = []
        self.inbox: queue.Queue = queue.Queue()

    def send(self, payload: bytes) -> None:
        from noxerve import datatype

        self.sent.append(datatype.loads(payload))

    def say_hello(self) -> None:
        from noxerve import datatype
        from noxerve.client import VERSION

        self.inbox.put(datatype.dumps({"hello": {"version": VERSION, "service": "org.example.jobs"}}))

    def recv(self):
        return self.inbox.get()

    def close(self) -> None:
        self.inbox.put(None)


class _LateHello:
    """The clock a client reads its deadlines on. Its first reading starts
    a request. The worker's hello comes `late` seconds after it, on this
    clock, which then stands still. So the hello took that much of the
    request's deadline, and no test waits for the time to pass."""

    def __init__(self, link: _SilentLink, late: float):
        self.link = link
        self.late = late
        self.now = 100.0
        self.started = False

    def __call__(self) -> float:
        if self.started:
            return self.now
        self.started = True
        start = self.now
        self.now += self.late
        self.link.say_hello()
        return start


class _Waits:
    """Stands in for the client's one wait. It keeps the seconds each wait
    was given, as the client's clock reads them, and then waits."""

    def __init__(self, monkeypatch):
        from noxerve import client as client_module

        self.module = client_module
        self.real = client_module._wait
        self.given: list[float | None] = []
        monkeypatch.setattr(client_module, "_wait", self)

    def __call__(self, event, end) -> bool:
        self.given.append(None if end is None else end - self.module._clock())
        return self.real(event, end)


def test_a_late_hello_takes_its_time_out_of_the_calls_deadline(monkeypatch):
    # The hello came 3 s into a deadline of 4. The call tells the worker the
    # second that is left, and waits for the answer that second and no
    # longer.
    from noxerve import CallFailed
    from noxerve import client as client_module

    link = _SilentLink()
    monkeypatch.setattr(client_module, "_clock", _LateHello(link, 3.0))
    waits = _Waits(monkeypatch)
    client = Client(link)
    with pytest.raises(CallFailed) as failed:
        client.call("org.example.jobs", "jobs.whoami", deadline=4.0)
    assert failed.value.kind == "timeout"
    assert [list(f) for f in link.sent] == [["hello"], ["call"]]
    assert link.sent[1]["call"]["deadline-ms"] == 1000
    # The last wait is the answer's; none is longer than what is left.
    assert waits.given[-1] == 1.0
    assert max(waits.given) == 1.0
    client.close()


def test_a_call_without_a_deadline_is_refused():
    link = _SilentLink()
    link.say_hello()
    client = Client(link)
    with pytest.raises(ValueError):
        client.call("org.example.jobs", "jobs.whoami", deadline=None)
    assert [list(f) for f in link.sent] == [["hello"]]
    client.close()


def test_a_request_id_of_another_length_fails_before_the_hello():
    link = _SilentLink()
    client = Client(link)
    with pytest.raises(ValueError):
        client.call("org.example.jobs", "jobs.whoami", request=bytes(15), deadline=1.0)
    assert [list(f) for f in link.sent] == [["hello"]]
    client.close()


def test_a_hold_without_a_hello_times_out_at_its_wait():
    # The wait covers the hello. The client gives up with HoldTimeout, and
    # sends nothing but its hello, a release included.
    from noxerve import HoldTimeout

    link = _SilentLink()
    client = Client(link)
    with pytest.raises(HoldTimeout):
        client.hold("leader", wait=0.2)
    assert [list(f) for f in link.sent] == [["hello"]]
    client.close()


def test_a_hold_that_gives_up_after_a_late_hello_releases_and_waits_no_more(monkeypatch):
    # The hello came 3 s into a wait of 4. The acquire waits the second that
    # is left, then the client sends release and raises at once, without
    # waiting for the release's answer, which never comes.
    from noxerve import HoldTimeout
    from noxerve import client as client_module

    link = _SilentLink()
    monkeypatch.setattr(client_module, "_clock", _LateHello(link, 3.0))
    waits = _Waits(monkeypatch)
    client = Client(link)
    with pytest.raises(HoldTimeout):
        client.hold("leader", wait=4.0)
    ops = [(list(f), f.get("local-hold", {}).get("op")) for f in link.sent]
    assert ops == [(["hello"], None), (["local-hold"], "acquire"), (["local-hold"], "release")]
    assert waits.given[-1] == 1.0
    assert max(waits.given) == 1.0
    client.close()


class _HoldWorker(_SilentLink):
    """A worker that says hello at once and answers each request about a
    hold only when the test tells it to, except the questions `holder` and
    `watch`, which it answers at once, and an acquire once the release is
    answered, which it answers ``not-held``. It keeps each request about a hold
    with whether the release had been answered when it came, and sets
    `came` when a request comes after the first two."""

    def __init__(self):
        import threading

        super().__init__()
        self.requests: list[tuple[str, bool]] = []
        self.unanswered: dict[str, list[int]] = {}
        self.released = threading.Event()
        self.came = threading.Event()
        self.acquired = threading.Event()

    def send(self, payload: bytes) -> None:
        super().send(payload)
        frame = self.sent[-1]
        if "hello" in frame:
            self.say_hello()
            return
        body = frame["local-hold"]
        self.requests.append((body["op"], self.released.is_set()))
        if len(self.requests) > 2:
            self.came.set()
        if body["op"] == "holder":
            self.answer(body["id"], {"holder": None})
        elif body["op"] == "watch":
            self.answer(body["id"], "done")
        elif body["op"] == "acquire" and self.released.is_set():
            self.answer(body["id"], "not-held")
        else:
            self.unanswered.setdefault(body["op"], []).append(body["id"])
        if body["op"] == "acquire":
            self.acquired.set()

    def answer(self, id: int, answer) -> None:
        from noxerve import datatype

        self.inbox.put(datatype.dumps({"local-hold-reply": {"id": id, "result": {"Ok": answer}}}))

    def answer_all(self, op: str, answer) -> None:
        for id in self.unanswered.pop(op, []):
            self.answer(id, answer)

    def answer_release(self) -> None:
        """Answers the release, and every acquire, as a worker does once
        the release ended the wait."""
        self.released.set()
        self.answer_all("acquire", "not-held")
        self.answer_all("release", "done")


def _signal_waits(monkeypatch, signal, client=None) -> None:
    """Sets `signal` each time a request starts to wait for an event that
    has not happened yet; with `client`, only for the answer to an earlier
    request of that client that changes a hold."""
    from noxerve import client as client_module

    real = client_module._wait

    def claimed(event) -> bool:
        with client._lock:
            return any(event in open.values() for open in client._open.values())

    def wait(event, end):
        if not event.is_set() and (client is None or claimed(event)):
            signal.set()
        return real(event, end)

    monkeypatch.setattr(client_module, "_wait", wait)


def _in_thread(f) -> tuple:
    """Runs `f` in a thread of its own; returns the thread and the list its
    outcome goes in, the value or the error's type."""
    import threading

    outcome: list = []

    def run():
        try:
            outcome.append(f())
        except Exception as e:  # noqa: BLE001 - the test reads the outcome
            outcome.append(type(e))

    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    return thread, outcome


def _hold_after_a_late_release(monkeypatch) -> list:
    """A hold given up, then another while the worker has not answered the
    release yet. Returns the requests the worker had when the second hold
    went out or started to wait, whichever came first."""
    from noxerve import HoldTimeout, NotHeld

    link = _HoldWorker()
    client = Client(link)
    try:
        with pytest.raises(HoldTimeout):
            client.hold("leader", wait=0.2)
        assert link.requests == [("acquire", False), ("release", False)]
        _signal_waits(monkeypatch, link.came)
        again, outcome = _in_thread(lambda: client.hold("leader"))
        link.came.wait()
        seen = list(link.requests)
        if len(seen) == 2:
            # The acquire's answer alone lets nothing out, as the release
            # is still unanswered, and the next hold waits again.
            link.came.clear()
            link.answer_all("acquire", "not-held")
            link.came.wait()
            assert link.requests == seen
        link.answer_release()
        again.join()
        assert outcome == [NotHeld]
        return seen
    finally:
        client.close()


def test_a_hold_given_up_sends_nothing_more_that_changes_it_until_the_release_is_answered(monkeypatch):
    # A worker need not apply two requests of a connection in the order it
    # read them. So the client's next hold goes out only once the release
    # that ended its last one is answered, however late that answer comes.
    assert _hold_after_a_late_release(monkeypatch) == [("acquire", False), ("release", False)]


def test_the_late_release_test_finds_a_client_that_does_not_wait(monkeypatch):
    # The test above, with the client's wait for earlier requests taken
    # out. The next acquire goes out before the release is answered.
    def claim_at_once(self, name, id, end):
        with self._lock:
            self._opened(name, id)

    monkeypatch.setattr(Client, "_claim", claim_at_once)
    seen = _hold_after_a_late_release(monkeypatch)
    assert seen == [("acquire", False), ("release", False), ("acquire", False)]


def test_questions_go_out_while_an_acquire_waits():
    # Only requests that change a hold wait for one another. A question
    # about the hold goes out while this client's acquire waits.
    from noxerve import ConnectionClosed

    link = _HoldWorker()
    client = Client(link)
    try:
        waiting, outcome = _in_thread(lambda: client.hold("leader"))
        link.acquired.wait()
        assert client.holder("leader") is None
        watch = client.watch("leader")
        watch.close()
        assert [op for op, _ in link.requests] == ["acquire", "holder", "watch"]
        assert link.unanswered["acquire"]
    finally:
        client.close()
    waiting.join()
    assert outcome == [ConnectionClosed]


def test_an_answer_that_comes_as_the_deadline_passes_is_the_answer(monkeypatch):
    # The worker's answer is read in the moment the client's wait ends at
    # the deadline. The client takes the answer, and sends no release.
    from noxerve import NotHeld
    from noxerve import client as client_module

    link = _HoldWorker()
    client = Client(link)
    real = client_module._wait

    def wait(event, end):
        if event.is_set() or "acquire" not in link.unanswered:
            return real(event, end)
        # The answer comes, and the reader takes it in, as the wait ends.
        link.answer_all("acquire", "not-held")
        event.wait()
        return False

    monkeypatch.setattr(client_module, "_wait", wait)
    try:
        with pytest.raises(NotHeld):
            client.hold("leader", wait=5.0)
        assert link.requests == [("acquire", False)]
    finally:
        client.close()


def test_a_hold_won_for_a_request_given_up_is_released_at_once(monkeypatch):
    # The release overtook the acquire at the worker, which answered it
    # first and then won the hold for the acquire. The client releases the
    # hold as soon as the answer says it holds it, and its next hold goes
    # out only once that release is answered.
    import threading

    from noxerve import HoldTimeout, NotHeld

    link = _HoldWorker()
    client = Client(link)
    try:
        with pytest.raises(HoldTimeout):
            client.hold("leader", wait=0.2)
        held = {"held": {"token": {"epoch": 5, "sequence": 0}, "certificate": b""}}
        link.answer_all("release", "not-held")
        link.answer_all("acquire", held)
        # Frames keep their order, so once the answer to this question is
        # read, the answer before it was handled.
        assert client.holder("leader") is None
        ops = [op for op, _ in link.requests if op != "holder"]
        assert ops == ["acquire", "release", "release"]
        waits = threading.Event()
        _signal_waits(monkeypatch, waits, client)
        again, outcome = _in_thread(lambda: client.hold("leader"))
        waits.wait()
        assert [op for op, _ in link.requests if op != "holder"] == ops
        link.answer_release()
        again.join()
        assert outcome == [NotHeld]
        assert [op for op, _ in link.requests if op != "holder"] == ops + ["acquire"]
    finally:
        client.close()


def test_a_request_that_waits_for_an_earlier_one_gives_up_at_its_deadline():
    # The earlier acquire is never answered. The second hold gives up at
    # its own deadline, and sends nothing.
    from noxerve import ConnectionClosed, HoldTimeout

    link = _HoldWorker()
    client = Client(link)
    try:
        first, outcome = _in_thread(lambda: client.hold("leader"))
        link.acquired.wait()
        with pytest.raises(HoldTimeout):
            client.hold("leader", wait=0.2)
        assert [op for op, _ in link.requests] == ["acquire"]
    finally:
        client.close()
    first.join()
    assert outcome == [ConnectionClosed]


def test_closing_wakes_a_request_that_waits_for_an_earlier_one(monkeypatch):
    import threading

    from noxerve import ConnectionClosed

    link = _HoldWorker()
    client = Client(link)
    first, first_outcome = _in_thread(lambda: client.hold("leader"))
    link.acquired.wait()
    waits = threading.Event()
    _signal_waits(monkeypatch, waits, client)
    second, second_outcome = _in_thread(lambda: client.hold("leader"))
    waits.wait()
    client.close()
    first.join()
    second.join()
    assert first_outcome == [ConnectionClosed] and second_outcome == [ConnectionClosed]
    assert [op for op, _ in link.requests] == ["acquire"]


def test_the_asyncio_client_takes_deadlines_as_the_client_does():
    import asyncio

    from noxerve.aio import AsyncClient

    class Asked:
        def __init__(self):
            self.asked = []

        def functions(self, *, deadline):
            self.asked.append(("functions", deadline))
            return []

        def members(self, *, deadline):
            self.asked.append(("members", deadline))
            return []

        def describe(self, *, deadline):
            self.asked.append(("describe", deadline))

        def close_session(self, session, *, deadline):
            self.asked.append(("close_session", session, deadline))

    async def ask(c: AsyncClient):
        await c.functions(deadline=1.0)
        await c.members(deadline=2.0)
        await c.describe(deadline=3.0)
        await c.close_session("session:1", deadline=4.0)

    client = Asked()
    asyncio.run(ask(AsyncClient(client)))
    assert client.asked == [
        ("functions", 1.0),
        ("members", 2.0),
        ("describe", 3.0),
        ("close_session", "session:1", 4.0),
    ]
