# Two workers that pair

Two workers on NoXerve's Rust code as it is built today: their functions are closures registered with `noxerve-runtime` directly. This tests the protocol's mechanisms; it is not a way to write a service, which is a WebAssembly component that links NoXerve, and the example is to become one ([roadmap](../../docs/roadmap.md#the-move-to-the-webassembly-library)). Start one, then a second that joins through it. Both must prove they hold the same secret, which never crosses the link; the admission callback refuses any other. When they meet, each calls the other, borrows a counter callable from it and invokes it twice, writes a shared map, and sets a shared register. Typing `quit` (or closing stdin) makes a worker leave the group.

```sh
cargo run -p noxerve-example-pair -- --name ada --secret 'open sesame, the shared secret' --listen quic://127.0.0.1:43100
cargo run -p noxerve-example-pair -- --name bob --secret 'open sesame, the shared secret' --listen quic://127.0.0.1:43101 --join quic://127.0.0.1:43100
cargo run -p noxerve-example-pair -- --name eve --secret 'a wrong guess of the secret' --join quic://127.0.0.1:43100
```

```console
ada:
worker: 4819607042101427473
listen: quic://127.0.0.1:43100
refuse worker 7256419816575539949: wrong secret
admit worker 4091227829607175728
admit worker 4091227829607175728
event: joined 4091227829607175728 name=bob
event: view [4091227829607175728, 4819607042101427473]
call 4091227829607175728 pair.hello: hello ada, from bob
invoke callable:4091227829607175728/1: 1, 2
map notes[ada] = "ada was here"
map notes[bob] = "bob was here"
register topic = "set by ada"
event: updated 4091227829607175728 name=bob status=ready
event: left 4091227829607175728
event: view [4819607042101427473]

bob:
worker: 4091227829607175728
listen: quic://127.0.0.1:43101
joined through quic://127.0.0.1:43100: 1 worker(s) there
admit worker 4819607042101427473
event: joined 4819607042101427473 name=ada
event: view [4091227829607175728, 4819607042101427473]
call 4819607042101427473 pair.hello: hello bob, from ada
invoke callable:4819607042101427473/1: 1, 2
map notes[bob] = "bob was here"
map notes[ada] = "ada was here"
register topic = "set by ada"
event: updated 4819607042101427473 name=ada status=ready

eve:
error: quic://127.0.0.1:43100 refused the join (denied): wrong secret
```

Each side decides admission on every link the other opens, so ada prints `admit` once for bob's join and once for his link to the group. After `quit`, a worker prints `left the group`, and the other reports `event: left`.

The end-to-end test is [`tests/`](tests/).
