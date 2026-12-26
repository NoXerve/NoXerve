"""The hold's test vectors, spec/vectors/hold.json: the bytes that name an
instance, the bytes voters sign, certificates checked against a voter set,
and a sink's fence (protocol.md, section 7.5)."""

import json
from pathlib import Path

import pytest

from noxerve import (
    Certificate,
    Duplicate,
    Equivocation,
    Fence,
    MoveCertificate,
    MoveSeal,
    Seal,
    Stale,
    Tenure,
    Token,
    Uncertified,
    VoterSet,
    instance_bytes,
    move_message,
    vote_message,
)
from noxerve.keys import PeerKey, verify, worker_id, peer_id

VECTORS = Path(__file__).resolve().parents[3] / "spec" / "vectors"
HOLD = json.loads((VECTORS / "hold.json").read_text())


def token(j) -> Token:
    return Token(j["epoch"], j["sequence"])


def certificate(j) -> Certificate:
    return Certificate(
        token(j["token"]),
        j["holder"]["worker"],
        j["holder"]["incarnation"],
        tuple(
            Seal(bytes.fromhex(v["key"]), v["trust"], v["incarnation"], bytes.fromhex(v["signature"]))
            for v in j["votes"]
        ),
        tuple(move(m) for m in j.get("moves", [])),
    )


def move(j) -> MoveCertificate:
    def seal(s) -> MoveSeal:
        h = s["holder"]
        return MoveSeal(
            bytes.fromhex(s["key"]),
            s["trust"],
            token(s["highest"]),
            (h["worker"], h["incarnation"]) if h is not None else None,
            s["released"],
            tuple(
                Tenure(token(t["token"]), t["holder"]["worker"], t["holder"]["incarnation"])
                for t in s["open"]
            ),
            bytes.fromhex(s["signature"]),
        )

    ballot = (j["ballot"]["round"], j["ballot"]["mover"])
    return MoveCertificate(ballot, tuple(j["from"]), tuple(j["to"]), tuple(map(seal, j["seals"])))


def voters() -> VoterSet:
    v = HOLD["voters"]
    return VoterSet.of(bytes.fromhex(v["instance"]), [bytes.fromhex(k) for k in v["keys"]])


def key(i: int) -> bytes:
    k = next(k for k in HOLD["keys"] if bytes.fromhex(k["seed"]) == bytes([i]) * 32)
    return bytes.fromhex(k["key"])


@pytest.mark.parametrize("k", HOLD["keys"], ids=lambda k: k["seed"][:2])
def test_keys_and_worker_ids(k):
    pk = PeerKey.from_seed(bytes.fromhex(k["seed"]))
    assert pk.public_key == bytes.fromhex(k["key"])
    assert worker_id(peer_id(pk.public_key)) == k["worker"]


@pytest.mark.parametrize("i", HOLD["instances"], ids=lambda i: i["scope"] + str(i["key"]))
def test_instance_bytes(i):
    key = bytes.fromhex(i["key"]) if i["key"] is not None else None
    assert instance_bytes(i["service"], i["name"], i["scope"], key).hex() == i["bytes"]


def test_voter_set():
    assert voters().quorum == HOLD["voters"]["quorum"] == 2
    assert voters().instance == instance_bytes("org.example.jobs", "scheduler", "group")


@pytest.mark.parametrize("v", HOLD["statements"]["votes"], ids=lambda v: str(v["voter"]))
def test_votes(v):
    message = vote_message(
        voters().instance,
        v["trust"],
        token(v["token"]),
        v["holder"]["worker"],
        v["holder"]["incarnation"],
        v["incarnation"],
    )
    assert message.hex() == v["message"]
    signature = bytes.fromhex(v["signature"])
    assert PeerKey.from_seed(bytes([v["voter"]]) * 32).sign(message) == signature
    assert verify(key(v["voter"]), message, signature)
    assert not verify(key(v["voter"]), message + b"\0", signature)


@pytest.mark.parametrize("a", HOLD["statements"]["answers"], ids=lambda a: a["name"])
def test_answers_verify(a):
    assert verify(key(a["voter"]), bytes.fromhex(a["message"]), bytes.fromhex(a["signature"]))


@pytest.mark.parametrize("c", HOLD["certificates"], ids=lambda c: c["name"])
def test_certificates(c):
    cert = certificate(c["certificate"])
    if c["result"] == "ok":
        cert.verify(voters())
    else:
        with pytest.raises(Uncertified) as e:
            cert.verify(voters())
        assert e.value.reason == c["result"]


def test_a_certificate_from_the_wire():
    c = HOLD["certificates"][0]["certificate"]
    wire = {
        "token": c["token"],
        "holder": c["holder"],
        "votes": [
            {
                "key": bytes.fromhex(v["key"]),
                "trust": v["trust"],
                "incarnation": v["incarnation"],
                "signature": bytes.fromhex(v["signature"]),
            }
            for v in c["votes"]
        ],
    }
    assert Certificate.from_wire(wire) == certificate(c)


def test_moves_from_the_wire():
    for m in HOLD["moves"]:
        # A worker leaves out what is empty, false or absent.
        seals = [
            {k: bytes.fromhex(v) if k in ("key", "signature") else v for k, v in s.items() if v}
            for s in m["move"]["seals"]
        ]
        assert MoveCertificate.from_wire({**m["move"], "seals": seals}) == move(m["move"])


@pytest.mark.parametrize("m", HOLD["moves"], ids=lambda m: m["name"])
def test_moves(m):
    made, instance = move(m["move"]), voters().instance
    assert [move_message(instance, made, s).hex() for s in made.seals] == m["messages"]
    assert made.floor == token(m["floor"])
    if m["result"] == "ok":
        made.verify(instance)
    else:
        with pytest.raises(Uncertified) as e:
            made.verify(instance)
        assert e.value.reason == m["result"]


def test_fence():
    fence = walk(HOLD["fence"])
    assert fence.liars == {bytes.fromhex(k) for k in HOLD["fence"][5]["result"]["equivocation"]}


def test_a_fence_follows_the_moves():
    fence = walk(HOLD["moved-fence"])
    assert list(fence.workers) == HOLD["moves"][0]["move"]["to"]
    assert not fence.liars


def walk(steps) -> Fence:
    """Takes `steps` on a new fence, and checks each answer."""
    fence = Fence(voters())
    for step in steps:
        t = token(step["epoch"])
        cert = certificate(step["certificate"])
        expected = step["result"]
        try:
            if step["op"] == "raise":
                fence.raise_to(t, cert)
            else:
                fence.accept(t, cert, step["id"])
            got = "ok"
        except Stale as e:
            got = {"stale": {"epoch": e.newest.epoch, "sequence": e.newest.sequence}}
        except Duplicate:
            got = "duplicate"
        except Uncertified as e:
            got = {"uncertified": e.reason}
        except Equivocation as e:
            got = {"equivocation": [k.hex() for k in e.liars]}
        assert got == expected, step
    return fence
