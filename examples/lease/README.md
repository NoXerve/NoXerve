# A lease between three processes

A worker written in Rust that contends for the lease `leader` and prints each change: when it holds the lease, when another worker holds it, and the voter set. `--data` is the worker's directory, which keeps its peer key and its lease voter's state. Run these from the repository root:

```sh
cargo run -p noxerve-example-lease -- --data lease-ada --listen quic://127.0.0.1:43300
cargo run -p noxerve-example-lease -- --data lease-bob --join quic://127.0.0.1:43300
cargo run -p noxerve-example-lease -- --data lease-cy --join quic://127.0.0.1:43300
```

Once the three are in one view, they pin the voter set and one of them holds the lease. Kill the holder and another one holds it under a larger token, and every worker prints the new holder.

The end-to-end test, [`tests/lease.rs`](tests/lease.rs), kills the holder with `SIGKILL` (`TerminateProcess` on Windows) and checks that a new holder appears under a larger token and that no two holders overlap.
