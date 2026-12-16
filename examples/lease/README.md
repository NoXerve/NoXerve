# A lease between three processes

A worker written in Rust that contends for the lease `leader` and prints each change: when it holds the lease, when it loses it and why, when another worker holds it, and the voter set. `--data` is the worker's directory, which keeps its peer key and its lease voter's state. Run these from the repository root:

```sh
cargo run -p noxerve-example-lease -- --data lease-ada --listen quic://127.0.0.1:43300
cargo run -p noxerve-example-lease -- --data lease-bob --join quic://127.0.0.1:43300
cargo run -p noxerve-example-lease -- --data lease-cy --join quic://127.0.0.1:43300
```

Once the three are in one view, they pin the voter set and one of them holds the lease, under epoch 1. Kill the holder, and once membership declares it dead, another one holds the lease under a newer epoch; every worker prints the new holder. Type `quit` in a worker, or close its standard input, and it releases the lease if it holds it and leaves the group. The lines are `held <epoch>.<sequence>`, `lost <epoch>.<sequence> <why>`, `holder <worker> <epoch>.<sequence>` and `voters: [...]`; no line carries a time.

Here ada held the lease and was killed, bob took it under epoch 2, and then bob and cy quit:

```text
ada: worker: 939174806237450742
ada: listen: quic://127.0.0.1:43300
ada: held 1.0
ada: voters: [939174806237450742, 965614737135021726, 6782575188806656528]

bob: worker: 6782575188806656528
bob: listen: quic://127.0.0.1:60493
bob: holder 939174806237450742 1.0
bob: held 2.0
bob: voters: [939174806237450742, 965614737135021726, 6782575188806656528]
bob: lost 2.0 Released
bob: left the group

cy: worker: 965614737135021726
cy: listen: quic://127.0.0.1:51281
cy: holder 939174806237450742 1.0
cy: holder 6782575188806656528 2.0
cy: left the group
```

The end-to-end test, [`tests/lease.rs`](tests/lease.rs), kills the holder with `SIGKILL` (`TerminateProcess` on Windows) and checks, from what the processes print and never from when, that a new holder appears under a newer epoch, that each epoch has one holder, and that each process holds ever newer epochs.
