"""A contender for the end-to-end tests: connects to a worker's socket, holds
the lease through it, and prints a line each time the worker says it still
holds it:

    held <epoch>.<sequence>

It stops when it loses the lease, or when it is killed.

    python contender.py <socket> <lease>
"""

import sys
import time

from noxerve import Client

SERVICE = "org.noxerve.example.local"


def main() -> None:
    socket, name = sys.argv[1], sys.argv[2]
    c = Client.connect_unix(socket)
    print(f"connected worker {c.worker}", flush=True)
    with c.lease(name) as lease:
        while lease.held():
            print(f"held {lease.token}", flush=True)
            time.sleep(0.05)
    print("lost", flush=True)


if __name__ == "__main__":
    main()
