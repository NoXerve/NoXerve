# Three hosts of a WebAssembly service

Run these from the repository root.

Build the example service, a WebAssembly component, and pack it with `cargo noxerve pack` (`make example` does both):

```sh
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2 --manifest-path examples/hello/Cargo.toml
cp examples/hello/target/wasm32-wasip2/release/noxerve_example_hello.wasm examples/hello/service.wasm
cargo noxerve pack examples/hello -o dist      # writes dist/org.noxerve.example.hello-0.1.0.nox
cargo noxerve inspect dist/org.noxerve.example.hello-0.1.0.nox
```

`examples/host-wasm` is a minimal host: it installs the package, runs one worker of it and prints the group's events. Start three, the second and third joining through the first (any worker will do):

```sh
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h1 --listen quic://127.0.0.1:43200
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h2 --listen quic://127.0.0.1:43201 --join quic://127.0.0.1:43200
cargo run -p noxerve-example-host-wasm -- dist/org.noxerve.example.hello-0.1.0.nox --data h3 --listen quic://127.0.0.1:43202 --join quic://127.0.0.1:43200
```

The first host's output, as the group forms and the third host is then killed:

```console
[Level::Info] org.noxerve.example.hello#4919038813703210518: hello: worker 4919038813703210518 started
service: org.noxerve.example.hello 0.1.0 (blake3:07b37a0d8efa8c072b8d788ad2b2b147aa4c8ddf90ed9765f0b4d3eb4a90d47c)
worker: 4919038813703210518
listen: quic://127.0.0.1:43200
event: joined 8130669781134969928
event: 2 worker(s) in view
event: joined 9076053794273897316
event: 3 worker(s) in view
event: failed 9076053794273897316
event: 2 worker(s) in view
```

A killed worker leaves every view within a number of membership rounds that grows with the logarithm of the group's size, at most 12 rounds (12 seconds at the default pace) for three workers, and the others keep serving. The end-to-end test in [`examples/host-wasm/tests`](tests/three_hosts.rs) drives the same three processes through the client library: every worker sees three peers, a session opened on one worker records a visitor that another reads from the replicated map, a call with a key runs on the worker placement picks, and a callable lent by one worker is invoked through another.

`cargo noxerve place` shows which workers placement picks for a key, here the two that hold the key `bob` among the three workers above:

```console
$ cargo noxerve place bob --service org.noxerve.example.hello -w 4919038813703210518,8130669781134969928,9076053794273897316 -k 2
[9076053794273897316, 8130669781134969928]
```
