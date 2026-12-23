"""End to end: three `local` worker processes (examples/local) in one group,
and Python programs on the same node that call them and have their hold
through them over Unix sockets.

The worker binary is found in $NOXERVE_LOCAL_BIN, or in the Cargo target
directory; build it with `cargo build -p noxerve-example-local`.
"""

from __future__ import annotations

import os
import queue
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import pytest

from noxerve import Client, Refused

if sys.platform == "win32":
    pytest.skip("Unix sockets only", allow_module_level=True)

SERVICE = "org.noxerve.example.local"
HOLD = "leader"
# The workers' rounds: every 20 ms. Through w0, a client that asks nothing
# for 10 rounds loses the hold; through w1 and w2, a client keeps it for as
# long as its connection is open.
PACE_MS = 20
STOP_AFTER = 10
HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def binary() -> str:
    given = os.environ.get("NOXERVE_LOCAL_BIN")
    if given:
        assert os.path.exists(given), f"NOXERVE_LOCAL_BIN={given} does not exist"
        return given
    targets = [os.environ.get("CARGO_TARGET_DIR"), str(REPO / "target")]
    for t in filter(None, targets):
        path = os.path.join(t, "debug", "local")
        if os.path.exists(path):
            return path
    pytest.skip("build the worker first: cargo build -p noxerve-example-local")


class Lines:
    """Every line of every process, in the order they arrive. A wait for a
    line ends on lines, never on a clock: when the line comes, when a line
    comes that rules it out, or when every process has ended."""

    def __init__(self):
        self.q: queue.Queue = queue.Queue()
        self.seen: list[tuple[str, str]] = []
        self.open = 0

    def follow(self, name: str, stream) -> None:
        self.open += 1

        def pump():
            for line in stream:
                self.q.put((name, line.rstrip("\n")))
            self.q.put((name, None))

        threading.Thread(target=pump, daemon=True).start()

    def _take(self, item: tuple[str, str | None]) -> bool:
        """Takes in `item`; False if it was the end of a process's lines."""
        if item[1] is None:
            self.open -= 1
            print(f"{item[0]} ended")
            return False
        print(f"{item[0]}: {item[1]}")
        return True

    def expect(self, match, fails=lambda name, line: False) -> tuple[str, str]:
        """The first line, seen or to come, that `match(name, line)` accepts.
        Fails as soon as a line that `fails(name, line)` accepts is seen, and
        once every process has ended without the line."""
        for item in self.seen:
            if match(*item):
                self.seen.remove(item)
                return item
            if fails(*item):
                raise AssertionError(f"{item}; lines so far: {self.seen[-30:]}")
        while True:
            if self.open == 0:
                raise AssertionError(f"every process ended; lines so far: {self.seen[-30:]}")
            item = self.q.get()
            if not self._take(item):
                continue
            if match(*item):
                return item
            self.seen.append(item)
            if fails(*item):
                raise AssertionError(f"{item}; lines so far: {self.seen[-30:]}")

    def drain(self) -> None:
        while True:
            try:
                item = self.q.get_nowait()
            except queue.Empty:
                return
            if self._take(item):
                self.seen.append(item)


class Process:
    def __init__(self, name: str, args: list[str], lines: Lines, env: dict | None = None):
        self.name = name
        self.proc = subprocess.Popen(
            args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            bufsize=1,
            env=env,
        )
        lines.follow(name, self.proc.stdout)

    def kill(self) -> None:
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGKILL)
        self.proc.wait()

    def stop(self) -> None:
        if self.proc.poll() is None:
            try:
                self.proc.stdin.write("quit\n")
                self.proc.stdin.flush()
                self.proc.wait(timeout=5)
            except (OSError, subprocess.TimeoutExpired):
                self.kill()


def token(line: str) -> tuple[int, int]:
    """The `<epoch>.<sequence>` after the first word."""
    e, s = line.split()[1].split(".")
    return int(e), int(s)


@pytest.fixture(scope="module")
def group():
    """Three workers of the example in one group, each with its own socket.

    Only w0 counts a client's silence. A pause of the whole machine keeps a
    client from asking for as long as it lasts, and on CI runners the
    workers have woken up to 300 ms late, more than 10 of their rounds: a
    client that kept asking would lose a hold it has through a worker that
    counts. The tests in which a client keeps the hold while it asks go
    through w1 and w2."""
    exe = binary()
    # Socket paths must fit `sun_path` (104 bytes on macOS).
    root = tempfile.mkdtemp(prefix="nx", dir="/tmp")
    lines = Lines()
    workers: dict[str, dict] = {}
    procs: list[Process] = []
    try:
        for i, name in enumerate(["w0", "w1", "w2"]):
            sock = os.path.join(root, f"{name}.sock")
            args = [exe, "--data", os.path.join(root, name), "--socket", sock]
            stop_after = STOP_AFTER if name == "w0" else 0
            args += ["--pace-ms", str(PACE_MS), "--stop-after", str(stop_after)]
            if i > 0:
                args += ["--join", workers["w0"]["listen"]]
            procs.append(Process(name, args, lines))
            worker = lines.expect(lambda p, l, n=name: p == n and l.startswith("worker: "))[1]
            listen = lines.expect(lambda p, l, n=name: p == n and l.startswith("listen: "))[1]
            workers[name] = {
                "id": int(worker.split()[1]),
                "listen": listen.split()[1],
                "socket": sock,
            }
        for name in workers:
            lines.expect(lambda p, l, n=name: p == n and l == "view 3")
        yield {"workers": workers, "lines": lines, "procs": procs, "exe": exe, "root": root}
    finally:
        for p in procs:
            p.stop()
        shutil.rmtree(root, ignore_errors=True)


def contender(socket: str, name: str, lines: Lines) -> Process:
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join(filter(None, [str(HERE.parent), env.get("PYTHONPATH")]))
    return Process(name, [sys.executable, "-u", str(HERE / "contender.py"), socket, HOLD], lines, env)


def test_a_call_sees_this_process_from_the_kernel(group):
    w0 = group["workers"]["w0"]
    with Client.connect_unix(w0["socket"]) as c:
        assert c.worker == w0["id"]
        assert c.service == SERVICE
        assert "jobs.whoami" in c.functions()
        me = c.call(SERVICE, "jobs.whoami")
        assert me == {"worker": w0["id"], "uid": os.getuid(), "gid": os.getegid(), "pid": os.getpid()}
    group["lines"].expect(lambda p, l: p == "w0" and l == f"admit uid {os.getuid()} pid {os.getpid()}")


def test_another_uid_is_refused(group):
    """A worker that admits another user refuses this process."""
    root = group["root"]
    lines = Lines()
    sock = os.path.join(root, "other.sock")
    other = Process(
        "other",
        [group["exe"], "--data", os.path.join(root, "other"), "--socket", sock, "--uid", str(os.getuid() + 1)],
        lines,
    )
    try:
        lines.expect(lambda p, l: l.startswith("socket: "))
        with pytest.raises(Refused) as refused:
            Client.connect_unix(sock)
        assert refused.value.reason == "denied"
        lines.expect(lambda p, l: l == f"refuse uid {os.getuid()} pid {os.getpid()}")
    finally:
        other.stop()


def contend(group, sockets: list[str]) -> None:
    """Two Python processes contend for the hold through `sockets`: one holds
    it while it keeps asking, and the other waits; when the holder is killed,
    the other holds it under a newer epoch."""
    lines = Lines()
    a = contender(sockets[0], "a", lines)
    b = contender(sockets[1], "b", lines)
    procs = {"a": a, "b": b}
    try:
        first = lines.expect(lambda p, l: l.startswith("held "), fails=lambda p, l: l == "lost")
        holder, other = first[0], "b" if first[0] == "a" else "a"

        # The holder keeps it while it polls; the other waits. Either one
        # saying otherwise fails the test at once.
        def keeps_failing(p: str, l: str) -> bool:
            return (p == holder and l == "lost") or (p == other and l.startswith("held "))

        last = first
        for _ in range(10):
            last = lines.expect(lambda p, l: p == holder and l.startswith("held "), fails=keeps_failing)
        assert token(last[1]) == token(first[1])
        lines.drain()
        assert not any(keeps_failing(p, l) for p, l in lines.seen), lines.seen
        # SIGKILL: no release, no goodbye. The worker sees the socket close.
        procs[holder].kill()
        lines.drain()
        assert not any(p == other and l.startswith("held ") for p, l in lines.seen), lines.seen
        taken = lines.expect(
            lambda p, l: p == other and l.startswith("held "),
            fails=lambda p, l: p == other and l == "lost",
        )
        print(f"killed {holder} holding {token(first[1])}; {other} held {token(taken[1])}")
        assert token(taken[1]) > token(first[1])
    finally:
        for p in procs.values():
            p.kill()
        # What the workers said, for a failure's report: why a hold was lost.
        group["lines"].drain()


def test_two_processes_contend_through_two_workers(group):
    w = group["workers"]
    contend(group, [w["w1"]["socket"], w["w2"]["socket"]])


def test_two_processes_contend_through_one_worker(group):
    w = group["workers"]
    contend(group, [w["w2"]["socket"], w["w2"]["socket"]])


def test_a_client_that_stops_asking_loses_the_hold(group):
    """A client that asks nothing for the worker's rounds loses the hold:
    the worker releases it, and says so to the client's next question."""
    w0 = group["workers"]["w0"]
    lines = group["lines"]
    lines.drain()
    with Client.connect_unix(w0["socket"]) as c:
        hold = c.hold(HOLD)
        tok = hold.token
        assert tok.sequence == 0
        # A majority of the voters confirms the token.
        assert hold.confirm()
        assert hold.held()
        # No more questions: the worker counts its rounds, and releases.
        lines.expect(lambda p, l: p == "w0" and l == f"lost {tok} Released")
        assert not hold.held()
        assert not hold.confirm()
        # It is granted again, under a newer epoch.
        again = c.hold(HOLD)
        assert again.token > tok
        assert again.release()


def test_a_sink_checks_the_certificate(group):
    """A hold comes with the certificate of its grant: the signed votes of a
    majority of the voters, which a sink checks against the voters' keys.
    `leader` is a machine hold: the workers on this node vote on it."""
    from noxerve import CallFailed, Certificate, Fence, Token, Uncertified, instance_bytes

    w0 = group["workers"]["w0"]
    with Client.connect_unix(w0["socket"]) as c:
        for _ in range(200):
            try:
                voters = c.voters(HOLD)
                break
            except CallFailed as e:
                if e.kind != "unavailable":
                    raise
                time.sleep(0.05)
        else:
            raise AssertionError("the worker never knew every voter's key")
        assert voters.instance == instance_bytes(SERVICE, HOLD, "machine/local")
        assert len(voters.keys) == 3
        fence = Fence(voters)
        with c.hold(HOLD) as hold:
            assert hold.certificate.token == hold.token
            assert hold.certificate.worker == w0["id"]
            fence.accept(hold.token, hold.certificate, "effect 1")
            # An epoch nobody granted does not raise the fence.
            invented = Token(hold.token.epoch + 1, 0)
            forged = Certificate(invented, 1, 1, hold.certificate.votes)
            with pytest.raises(Uncertified):
                fence.raise_to(invented, forged)
            assert fence.newest == hold.token


def test_a_client_that_gives_up_waiting_stops_the_attempt(group):
    """A client that waits no longer than it chose leaves the worker's
    queue; the holder, which keeps asking, keeps the hold."""
    from noxerve import HoldTimeout

    w1 = group["workers"]["w1"]["socket"]
    with Client.connect_unix(w1) as a, Client.connect_unix(w1) as b:
        with a.hold(HOLD) as hold:
            outcome: list = []

            def wait_briefly():
                try:
                    b.hold(HOLD, wait=0.5)
                    outcome.append("held")
                except HoldTimeout:
                    outcome.append("gave up")

            waiting = threading.Thread(target=wait_briefly)
            waiting.start()
            # The holder keeps asking while the other waits.
            while waiting.is_alive():
                assert hold.held()
                time.sleep(0.02)
            assert outcome == ["gave up"]
            assert hold.held()
        # Released: b is granted it, under a newer epoch.
        with b.hold(HOLD) as taken:
            assert taken.token > hold.token


def test_a_client_hands_the_hold_on(group):
    """A client that hands the hold on names no worker: the runtime library
    hands it to the next worker of its succession order. The client has it
    no more, and whoever has it next has a newer epoch."""
    w1 = group["workers"]["w1"]["socket"]
    w2 = group["workers"]["w2"]["socket"]
    with Client.connect_unix(w1) as a, Client.connect_unix(w2) as b:
        hold = a.hold(HOLD)
        hold.handover()
        assert not hold.held(refresh=False)
        assert not hold.held()
        with b.hold(HOLD) as taken:
            assert taken.token > hold.token


def test_asyncio(group):
    """The asyncio variant: a call, then the hold held, watched and released."""
    import asyncio

    from noxerve.aio import AsyncClient

    w1 = group["workers"]["w1"]

    async def main():
        async with await AsyncClient.connect_unix(w1["socket"]) as c:
            me = await c.call(SERVICE, "jobs.whoami")
            assert me["pid"] == os.getpid() and me["worker"] == w1["id"]
            async with await c.hold(HOLD) as hold:
                assert await hold.held()
                assert await hold.confirm()
                holder = await c.holder(HOLD)
                assert holder.worker == w1["id"] and holder.yours and holder.token == hold.token
                watch = await hold.watch()
                assert await hold.release()
                event = await watch.next(timeout=5)
                assert event.kind == "lost" and event.token == hold.token
            assert not await hold.held()

    asyncio.run(main())


def test_a_call_presents_a_caller_credential(group):
    """A worker that trusts the issuer of the credentials in
    spec/vectors/credentials.json checks the one each call presents."""
    import json

    from noxerve import CallFailed

    vectors = json.loads((REPO / "spec" / "vectors" / "credentials.json").read_text())
    issuer = next(i for i in vectors["issuers"] if i["name"] == "issuer-a")
    creds = {c["name"]: bytes.fromhex(c["bytes"]) for c in vectors["credentials"]}
    root = group["root"]
    lines = Lines()
    sock = os.path.join(root, "trusting.sock")
    args = [group["exe"], "--data", os.path.join(root, "trusting"), "--socket", sock]
    args += ["--trust", issuer["public_key"], "--trust-epoch", "7"]
    trusting = Process("trusting", args, lines)
    try:
        lines.expect(lambda p, l: l.startswith("socket: "))
        with Client.connect_unix(sock, call_credential=creds["alice"]) as c:
            assert c.call(SERVICE, "jobs.caller") == {"subject": "alice", "groups": ["ops", "staff"]}
            # Without a credential, only what is open to anyone.
            c.present(None)
            assert "worker" in c.call(SERVICE, "jobs.whoami")
            with pytest.raises(CallFailed) as failed:
                c.call(SERVICE, "jobs.caller")
            assert failed.value.kind == "denied"
            # An admission credential for another peer, another service and
            # another action; bytes that are no credential.
            for name in ["worker", "garbage", "alice-none"]:
                c.present(creds[name])
                with pytest.raises(CallFailed) as failed:
                    c.call(SERVICE, "jobs.caller")
                assert failed.value.kind == "denied", name
            # Narrowed to reads by its holder: `jobs.caller` is read-only.
            c.present(creds["alice-read"])
            assert c.call(SERVICE, "jobs.caller")["subject"] == "alice"
            # Raising the trust set's epoch past alice's own (8) revokes it,
            # at once, without a clock.
            c.present(creds["alice"])
            trusting.proc.stdin.write("epoch 9\n")
            trusting.proc.stdin.flush()
            lines.expect(lambda p, l: l == "epoch 9")
            with pytest.raises(CallFailed) as failed:
                c.call(SERVICE, "jobs.caller")
            assert failed.value.kind == "denied" and "epoch" in failed.value.message
            # It never goes back.
            trusting.proc.stdin.write("epoch 8\n")
            trusting.proc.stdin.flush()
            lines.expect(lambda p, l: l.startswith("refused: "))
    finally:
        trusting.stop()
