"""A contender for the end-to-end tests: connects to a worker's socket, holds
the lease through it, and prints a line each time it checks that it still
holds it, with the system clock in milliseconds:

    held <epoch>.<sequence> at <ms>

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
    with c.lease(name, wait=60) as lease:
        while lease.held():
            print(f"held {lease.token} at {int(time.time() * 1000)}", flush=True)
            time.sleep(0.05)
    print(f"lost at {int(time.time() * 1000)}", flush=True)


if __name__ == "__main__":
    main()
