"""An asyncio face of :class:`noxerve.Client`.

Each method runs the blocking client in a thread (``asyncio.to_thread``), so
it never blocks the event loop. The protocol and its rules are the same.

>>> async def main():                                            # doctest: +SKIP
...     c = await AsyncClient.connect_unix("/run/app/worker.sock")
...     async with await c.hold("scheduler") as hold:
...         while await hold.held():
...             await do_work(hold.token)
"""

from __future__ import annotations

import asyncio
import os

from .client import CALL_DEADLINE, Client, Holder, Hold, HoldEvent, Watch
from .fence import Certificate, Token, VoterSet


class AsyncHold:
    """A :class:`noxerve.Hold`, with methods to await."""

    def __init__(self, hold: Hold):
        self.hold = hold

    @property
    def token(self) -> Token | None:
        return self.hold.token

    @property
    def certificate(self) -> Certificate:
        return self.hold.certificate

    async def held(self, refresh: bool = True) -> bool:
        return await asyncio.to_thread(self.hold.held, refresh)

    async def confirm(self) -> bool:
        return await asyncio.to_thread(self.hold.confirm)

    async def release(self) -> bool:
        return await asyncio.to_thread(self.hold.release)

    async def handover(self) -> None:
        await asyncio.to_thread(self.hold.handover)

    async def watch(self) -> AsyncWatch:
        return AsyncWatch(await asyncio.to_thread(self.hold.watch))

    async def __aenter__(self) -> AsyncHold:
        return self

    async def __aexit__(self, *exc) -> None:
        await asyncio.to_thread(self.hold.__exit__, *exc)


class AsyncWatch:
    """A :class:`noxerve.Watch`, to iterate with ``async for``."""

    def __init__(self, watch: Watch):
        self.watch = watch

    async def next(self, timeout: float | None = None) -> HoldEvent:
        return await asyncio.to_thread(self.watch.next, timeout)

    def __aiter__(self) -> AsyncWatch:
        return self

    async def __anext__(self) -> HoldEvent:
        from .errors import ConnectionClosed

        try:
            return await self.next()
        except ConnectionClosed:
            raise StopAsyncIteration from None


class AsyncClient:
    """A :class:`noxerve.Client`, with methods to await."""

    def __init__(self, client: Client):
        self.client = client

    @classmethod
    async def connect_unix(cls, path: str | os.PathLike, **options) -> AsyncClient:
        """As :meth:`noxerve.Client.connect_unix`."""
        return cls(await asyncio.to_thread(Client.connect_unix, path, **options))

    @property
    def worker(self) -> int:
        return self.client.worker

    async def call(self, service: str, function: str, args=(), **options):
        return await asyncio.to_thread(self.client.call, service, function, args, **options)

    def present(self, credential: bytes | None) -> None:
        """As :meth:`noxerve.Client.present`."""
        self.client.present(credential)

    async def functions(self, *, deadline: float = CALL_DEADLINE) -> list[str]:
        """As :meth:`noxerve.Client.functions`."""
        return await asyncio.to_thread(self.client.functions, deadline=deadline)

    async def members(self, *, deadline: float = CALL_DEADLINE) -> list[dict]:
        """As :meth:`noxerve.Client.members`."""
        return await asyncio.to_thread(self.client.members, deadline=deadline)

    async def describe(self, *, deadline: float = CALL_DEADLINE):
        """As :meth:`noxerve.Client.describe`."""
        return await asyncio.to_thread(self.client.describe, deadline=deadline)

    async def close_session(self, session: str, *, deadline: float = CALL_DEADLINE) -> None:
        """As :meth:`noxerve.Client.close_session`."""
        await asyncio.to_thread(self.client.close_session, session, deadline=deadline)

    async def hold(self, name: str, wait: float | None = None) -> AsyncHold:
        return AsyncHold(await asyncio.to_thread(self.client.hold, name, wait))

    async def holder(self, name: str) -> Holder | None:
        return await asyncio.to_thread(self.client.holder, name)

    async def voters(self, name: str) -> VoterSet:
        return await asyncio.to_thread(self.client.voters, name)

    async def watch(self, name: str) -> AsyncWatch:
        return AsyncWatch(await asyncio.to_thread(self.client.watch, name))

    async def close(self) -> None:
        await asyncio.to_thread(self.client.close)

    async def __aenter__(self) -> AsyncClient:
        return self

    async def __aexit__(self, *exc) -> None:
        await self.close()
