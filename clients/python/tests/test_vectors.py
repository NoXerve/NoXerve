"""The protocol's test vectors: spec/vectors/net.json (peer keys, frames, the
Unix handshake and what it exports), spec/vectors/datatype.json (NoxDataType
payloads), and from spec/vectors/state.json the frames between a worker and
a client (the client's hello, calls, invocations, the requests about a lent
hold, their answers and news, and a refusal) and the proof of a shared
secret. The Rust tests check the same files, so the two cannot drift."""

import json
import queue
import struct
from pathlib import Path

import pytest

from noxerve import CallFailed, ProtocolError, Refused, datatype, link
from noxerve import client as client_module
from noxerve.client import (
    ACCEPT,
    DIAL,
    PROOF_LABEL,
    VERSION,
    Callable,
    Client,
    Hold,
    HoldEvent,
    hello,
    proof,
)
from noxerve.datatype import DanglingCallable, DecodeError, Index
from noxerve.fence import Certificate, Token, VoterSet
from noxerve.keys import PeerKey, parse_peer_id, peer_id, peer_id_text, worker_id

VECTORS = Path(__file__).resolve().parents[3] / "spec" / "vectors"
NET = json.loads((VECTORS / "net.json").read_text())
STATE = json.loads((VECTORS / "state.json").read_text())
FRAMES = {c["name"]: bytes.fromhex(c["cbor"]) for c in STATE["frames"]}
INVOKE = {name: cbor for name, cbor in FRAMES.items() if name.startswith("invoke ")}
DATATYPE = json.loads((VECTORS / "datatype.json").read_text())


def h(s):
    return bytes.fromhex(s)


@pytest.mark.parametrize("case", NET["peer_keys"], ids=lambda c: c["name"])
def test_peer_keys(case):
    key = PeerKey.from_seed(h(case["seed"]))
    assert key.public_key.hex() == case["public_key"]
    assert peer_id(key.public_key).hex() == case["peer_id"]
    assert peer_id_text(key.peer_id) == case["peer_id"]
    assert parse_peer_id(case["peer_id"]) == key.peer_id
    # PKCS#8 v1, as section 2.1 describes it.
    assert key.pkcs8_der() == h(NET["pkcs8_v1_prefix"]) + h(case["seed"])


def test_worker_id_of_rfc8032_test_1():
    assert worker_id(h("6c31041268f471609c79f5f2dbcc38e4a4ab2f4d416109a4e09fcf50fd0f0062")) == 0x6C31041268F47160


@pytest.mark.parametrize("case", NET["peer_id_text_invalid"], ids=lambda c: c["why"])
def test_peer_id_text_invalid(case):
    with pytest.raises(ValueError):
        parse_peer_id(case["text"])


@pytest.mark.parametrize("case", NET["frames"]["cases"], ids=lambda c: str(len(c["payload"]) // 2))
def test_frames(case):
    assert link.encode_frame(h(case["payload"])) == h(case["encoding"])


def test_frame_limit():
    frames = NET["frames"]
    assert link.MAX_FRAME == frames["default_max_frame_size"]
    assert int.from_bytes(h(frames["too_large_header"]), "big") > link.MAX_FRAME
    with pytest.raises(ValueError):
        link.encode_frame(bytes(link.MAX_FRAME + 1))
    link.encode_frame(bytes(link.MAX_FRAME))


def test_unix_handshake_byte_for_byte():
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    acc = PeerKey.from_seed(h(u["accepting"]["seed"]))
    c, a = h(u["connecting"]["challenge"]), h(u["accepting"]["challenge"])
    assert link.HEADER == h(u["header"])
    assert link.LABEL_ACCEPTING == h(u["label_accepting"])
    assert link.LABEL_CONNECTING == h(u["label_connecting"])
    m = u["messages"]
    assert link.connecting_hello(conn, c) == h(m["1_connecting_hello"])
    assert link.accepting_hello(acc, a, conn.public_key, c) == h(m["2_accepting_hello"])
    assert (
        link.transcript(link.LABEL_ACCEPTING, a, c, acc.public_key, conn.public_key)
        == h(u["transcript_accepting"])
    )
    assert (
        link.transcript(link.LABEL_CONNECTING, c, a, conn.public_key, acc.public_key)
        == h(u["transcript_connecting"])
    )
    # The connecting side checks message 2, with and without an expected peer.
    their_key, their_challenge = link.check_accepting_hello(h(m["2_accepting_hello"]), conn, c, acc.peer_id)
    assert (their_key, their_challenge) == (acc.public_key, a)
    assert link.connecting_signature(conn, c, a, acc.public_key) == h(m["3_connecting_signature"])
    assert h(m["4_status"])[0] == link.ADMITTED == h(u["status_admitted"])[0]
    assert link.NOT_ADMITTED == h(u["status_not_admitted"])[0]


def test_what_a_unix_link_exports():
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    acc = PeerKey.from_seed(h(u["accepting"]["seed"]))
    c, a = h(u["connecting"]["challenge"]), h(u["accepting"]["challenge"])
    assert link.LABEL_EXPORTER == h(u["label_exporter"])
    exported = u["exported"]
    got = link.export(c, a, conn.public_key, acc.public_key, h(exported["label"]))
    assert got == h(exported["value"])


def test_the_proof_of_a_shared_secret():
    p = STATE["proof"]
    assert PROOF_LABEL == h(p["label"])
    assert (DIAL, ACCEPT) == (h(p["side"]), h(p["side_accepted"]))
    assert proof(h(p["secret"]), h(p["exporter"]), DIAL, h(p["prover"])) == h(p["proof"])
    # The vectors' client hello is the one this client sends with it.
    frame = FRAMES["a client's hello with the proof of a shared secret"]
    assert datatype.dumps(hello(proof=h(p["proof"]))) == frame
    assert datatype.loads(frame)["hello"]["version"] == VERSION


def test_unix_handshake_refuses_a_bad_message_2():
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    c = h(u["connecting"]["challenge"])
    good = h(u["messages"]["2_accepting_hello"])
    bad_sig = good[:-1] + bytes([good[-1] ^ 1])
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(bad_sig, conn, c)
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(b"NXL1" + good[4:], conn, c)
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(good, conn, c, expected=bytes(32))
    # Another challenge: the signature no longer covers it.
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(good, conn, bytes(32))


def test_unix_handshake_refuses_a_key_of_small_order():
    # The plain check of RFC 8032 accepts this message 2's signature; the
    # strict rules of section 2.1 refuse its key of small order.
    u = NET["unix"]
    conn = PeerKey.from_seed(h(u["connecting"]["seed"]))
    c = h(u["connecting"]["challenge"])
    forged = h(u["small_order_key"]["2_accepting_hello"])
    with pytest.raises(link.HandshakeError):
        link.check_accepting_hello(forged, conn, c)


def value_from_json(j):
    """The vectors' form: a one-entry object naming the kind."""
    ((kind, v),) = j.items()
    if kind == "null":
        return None
    if kind in ("bool", "int", "text"):
        return v
    if kind == "float":
        return struct.unpack(">d", h(v))[0]
    if kind == "bytes":
        return h(v)
    if kind == "list":
        return [value_from_json(x) for x in v]
    if kind == "map":
        return {k: value_from_json(x) for k, x in v.items()}
    if kind == "callable":
        return Index(v)
    raise ValueError(kind)


@pytest.mark.parametrize("case", DATATYPE["encode"], ids=lambda c: c["name"])
def test_datatype_encode(case):
    value = value_from_json(case["value"])
    assert datatype.encode(value, case["callables"]).hex() == case["data"]
    assert datatype.same(datatype.decode(h(case["data"]), case["callables"]), value)


@pytest.mark.parametrize("case", DATATYPE["encode_errors"], ids=lambda c: c["name"])
def test_datatype_encode_errors(case):
    with pytest.raises(DanglingCallable):
        datatype.encode(value_from_json(case["value"]), case["callables"])


# Where this decoder differs from the reference decoder's leniency (section
# 5.4 lets a second implementation choose): it refuses a map with a
# duplicate key.
DIFFERENT = {"map, duplicate key": "decode"}


@pytest.mark.parametrize("case", DATATYPE["decode"], ids=lambda c: c["name"])
def test_datatype_decode(case):
    data, n = h(case["data"]), case["callables"]
    error = DIFFERENT.get(case["name"], case.get("error"))
    if error == "decode":
        with pytest.raises(DecodeError):
            datatype.decode(data, n)
    elif error == "dangling-callable":
        with pytest.raises(DanglingCallable):
            datatype.decode(data, n)
    elif case["value"] == {"nested-list": DATATYPE["max_list_depth"]}:
        value = datatype.decode(data, n)
        depth = 0
        while isinstance(value, list):
            depth += 1
            value = value[0] if value else None
        assert depth == DATATYPE["max_list_depth"]
    else:
        assert datatype.same(datatype.decode(data, n), value_from_json(case["value"]))


@pytest.fixture
def still(monkeypatch):
    """A clock that stands still, so that a request tells the worker its
    whole deadline as the time left of it, as the vectors have it."""
    monkeypatch.setattr(client_module, "_clock", lambda: 100.0)


def test_invoke_as_the_client_sends_it(still):
    """No root and no mark. The invocation opens a root of the worker."""
    done = datatype.dumps({"reply": {"id": 7, "result": {"Ok": {"value": {"Text": "done"}}}}})
    worker = _Worker({7: [done]})
    client = _Numbered(worker, 7)
    assert client.invoke(Callable(3, 1, 2), "hello", deadline=5.0) == "done"
    client.close()
    assert worker.sent[1:] == [INVOKE["invoke from a client, by the export id"]]


def test_invoke_between_workers_reads_with_its_root():
    frame = INVOKE["invoke between two workers of a group, by the callable's local id"]
    body = datatype.loads(frame)["invoke"]
    assert datatype.from_item(body.pop("args")) == "hello"
    assert body == {
        "id": 7,
        "target": {"named": 3},
        "deadline-ms": 5000,
        "request": bytes(range(16)),
        "root": {
            "worker": 0xFEDCBA9876543210,
            "incarnation": 0x8000000000000001,
            "number": 12,
        },
        "mark": 9,
    }


# ----- a client and a worker, frame by frame -----------------------------------

SERVICE = "org.noxerve.example.hello"


class _Worker:
    """A link to a worker that says hello to the client's hello, answers
    each request with the frames given for its id, and keeps the bytes the
    client sent."""

    peer_id = bytes(32)

    def __init__(self, answers: dict[int, list[bytes]] | None = None, first: bytes | None = None):
        self.answers = answers or {}
        self.first = first or datatype.dumps({"hello": {"version": VERSION, "service": SERVICE}})
        self.sent: list[bytes] = []
        self.inbox: queue.Queue = queue.Queue()

    def send(self, payload: bytes) -> None:
        self.sent.append(payload)
        ((kind, body),) = datatype.loads(payload).items()
        if kind == "hello":
            self.inbox.put(self.first)
            return
        for answer in self.answers.get(body["id"], []):
            self.inbox.put(answer)

    def recv(self):
        return self.inbox.get()

    def close(self) -> None:
        self.inbox.put(None)


class _Numbered(Client):
    """A client that numbers its requests from `first` on."""

    def __init__(self, link, first: int, **options):
        self._number = first
        super().__init__(link, **options)

    def _new_id(self) -> int:
        self._number += 1
        return self._number - 1


def _ok(id: int) -> bytes:
    return datatype.dumps({"reply": {"id": id, "result": {"Ok": {"value": "Null"}}}})


def test_calls_as_the_client_sends_them(still):
    worker = _Worker({8: [_ok(8)], 9: [_ok(9)]})
    client = _Numbered(worker, 8, call_credential=bytes([0xC5]) * 8)
    lent = Callable(3, 1, 2)
    client.call(
        SERVICE,
        "greet.greeter",
        ["ada", lent],
        key=b"ada",
        idempotent=True,
        request=bytes(range(16, 32)),
        deadline=5.0,
    )
    client.call(SERVICE, "greet.hello", any=True, deadline=5.0)
    client.close()
    assert worker.sent[1:] == [
        FRAMES[
            "call from a client by key, presenting a credential under its number, "
            "with a request id and a callable given back"
        ],
        FRAMES["call from a client to any worker, naming the credential presented before"],
    ]


def test_a_refusal_and_an_unknown_outcome_as_the_client_reads_them(still):
    """A refusal is definite, since nothing of the call ran. `unavailable`
    says that the call may or may not have run."""
    worker = _Worker(
        {
            8: [FRAMES["reply unavailable and settled, an outcome that is not known"]],
            9: [FRAMES["reply refused by a worker at its limit, which did not start the call"]],
        }
    )
    client = _Numbered(worker, 8)
    with pytest.raises(CallFailed) as unknown:
        client.call(SERVICE, "pay.charge", deadline=5.0)
    assert unknown.value.kind == "unavailable" and unknown.value.unknown
    with pytest.raises(CallFailed) as refused:
        client.call(SERVICE, "pay.charge", deadline=5.0)
    assert (refused.value.kind, refused.value.message) == ("refused", "worker at its limit")
    assert not refused.value.unknown
    client.close()


def test_a_request_id_has_16_bytes():
    client = _Numbered(_Worker(), 1)
    with pytest.raises(ValueError):
        client.call(SERVICE, "greet.hello", request=bytes(15))
    client.close()


def test_a_lent_hold_as_the_client_asks_and_reads():
    worker = _Worker(
        {
            4: [FRAMES["local-hold-reply held"]],
            5: [FRAMES["local-hold-reply voters"]],
            6: [
                datatype.dumps({"local-hold-reply": {"id": 6, "result": {"Ok": "done"}}}),
                FRAMES["local-hold-event held, for the client that watches"],
                FRAMES["local-hold-event lost"],
                FRAMES["local-hold-event holder, another worker under a later epoch"],
            ],
        }
    )
    client = _Numbered(worker, 4)
    held = datatype.loads(FRAMES["local-hold-reply held"])["local-hold-reply"]["result"]["Ok"]["held"]
    certificate = Certificate.from_wire(held["certificate"])
    hold = Hold(client, "leader", Token(5, 0), certificate)
    assert hold.confirm()
    voters = client.voters("leader")
    answer = datatype.loads(FRAMES["local-hold-reply voters"])["local-hold-reply"]["result"]["Ok"]["voters"]
    assert voters == VoterSet.of(answer["instance"], answer["keys"])
    certificate.verify(voters)
    watch = client.watch("leader")
    assert [watch.next(5.0) for _ in range(3)] == [
        HoldEvent("held", Token(5, 0), certificate=certificate),
        HoldEvent("lost", Token(5, 0)),
        HoldEvent("holder", Token(6, 0), 20),
    ]
    client.close()
    assert worker.sent[1:3] == [FRAMES["local-hold confirm"], FRAMES["local-hold voters"]]


def test_a_refused_hello_as_the_client_reads_it():
    client = Client(_Worker(first=FRAMES["refused, the answer to a hello that the worker does not admit"]))
    with pytest.raises(Refused) as refused:
        client.functions(deadline=5.0)
    assert (refused.value.reason, refused.value.message) == ("denied", "not admitted")
    client.close()


def test_a_hello_of_another_version_ends_the_connection():
    client = Client(_Worker(first=datatype.dumps({"hello": {"version": VERSION + 1}})))
    with pytest.raises(ProtocolError):
        client.functions(deadline=5.0)
    client.close()
