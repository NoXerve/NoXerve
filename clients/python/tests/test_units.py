"""Unit tests that need no worker: BLAKE3, tokens, the sink fence and the
client's deadline rule (protocol.md, section 9.5.1)."""

import time

import pytest

from noxerve import Duplicate, SinkFence, Stale, Token
from noxerve._blake3 import blake3
from noxerve.client import Lease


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


def test_the_deadline_counts_from_the_request_and_subtracts_the_margin():
    lease = Lease(client=None, name="leader", margin=0.1, poll=0.2)
    sent = time.monotonic() - 0.3  # the answer took 0.3 s to come back
    lease._update(sent, {"token": {"epoch": 2, "sequence": 1}, "remaining-us": 1_000_000})
    assert lease.token == Token(2, 1)
    assert lease.deadline == pytest.approx(sent + 1.0 - 0.1)
    assert lease.held(refresh=False)
    assert lease.remaining() < 0.61
    # A later answer moves the deadline; another grant ends this lease.
    lease._update(sent + 0.5, {"token": {"epoch": 2, "sequence": 1}, "remaining-us": 1_000_000})
    assert lease.deadline == pytest.approx(sent + 1.4)
    lease._update(time.monotonic(), {"token": {"epoch": 2, "sequence": 2}, "remaining-us": 1_000_000})
    assert not lease.held(refresh=False)


def test_a_passed_deadline_is_not_held():
    lease = Lease(client=None, name="leader", margin=0.1, poll=0.2)
    lease._update(time.monotonic() - 1.0, {"token": {"epoch": 1, "sequence": 1}, "remaining-us": 1_050_000})
    assert not lease.held(refresh=False)
