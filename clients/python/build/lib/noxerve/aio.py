"""An asyncio face of :class:`noxerve.Client`.

Each method runs the blocking client in a thread (``asyncio.to_thread``), so
it never blocks the event loop. The protocol and its rules are the same.

>>> async def main():                                            # doctest: +SKIP
...     c = await AsyncClient.connect_unix("/run/app/worker.sock")
...     async with await c.lease("scheduler", wait=30) as lease:
...         while await lease.held():
...             await do_work(lease.token)
"""

from __future__ import annotations

import asyncio
import os

from .client import Client, Holder, Lease, LeaseEvent, Watch
from .fence import Token


class AsyncLease:
    """A :class:`noxerve.Lease`, with methods to await."""

    def __init__(self, lease: Lease):
        self.lease = lease

    @property
    def token(self) -> Token | None:
        return self.lease.token

    def remaining(self) -> float:
        return self.lease.remaining()

    async def held(self, refresh: bool = True) -> bool:
        return await asyncio.to_thread(self.lease.held, refresh)

    async def release(self) -> bool:
        return await asyncio.to_thread(self.lease.release)

    async def handover(self, worker: int) -> None:
        await asyncio.to_thread(self.lease.handover, worker)

    async def watch(self) -> AsyncWatch:
        return AsyncWatch(await asyncio.to_thread(self.lease.watch))

    async def __aenter__(self) -> AsyncLease:
        return self

    async def __aexit__(self, *exc) -> None:
        await asyncio.to_thread(self.lease.__exit__, *exc)


class AsyncWatch:
    """A :class:`noxerve.Watch`, to iterate with ``async for``."""

    def __init__(self, watch: Watch):
        self.watch = watch

    async def next(self, timeout: float | None = None) -> LeaseEvent:
        return await asyncio.to_thread(self.watch.next, timeout)

    def __aiter__(self) -> AsyncWatch:
        return self

    async def __anext__(self) -> LeaseEvent:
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

    async def functions(self) -> list[str]:
        return await asyncio.to_thread(self.client.functions)

    async def lease(self, name: str, wait: float = 30.0, **options) -> AsyncLease:
        return AsyncLease(await asyncio.to_thread(self.client.lease, name, wait, **options))

    async def holder(self, name: str) -> Holder | None:
        return await asyncio.to_thread(self.client.holder, name)

    async def watch(self, name: str) -> AsyncWatch:
        return AsyncWatch(await asyncio.to_thread(self.client.watch, name))

    async def close(self) -> None:
        await asyncio.to_thread(self.client.close)

    async def __aenter__(self) -> AsyncClient:
        return self

    async def __aexit__(self, *exc) -> None:
        await self.close()
