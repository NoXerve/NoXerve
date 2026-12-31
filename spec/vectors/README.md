# Test vectors

Test vectors for [the NoXerve protocol, version 0 (draft)](../../docs/protocol.md). Each file is JSON; byte strings are lowercase hex. Each file has an `about` entry that explains its fields.

| File | Specification | Covers |
|---|---|---|
| [`net.json`](net.json) | sections 2 to 4 | peer IDs from fixed Ed25519 keys (RFC 8032 test keys), invalid peer ID texts, frame encodings and the frame limit, QUIC parameters (ALPN, stream header, close codes, stream limits), the parameters of a relayed link's end-to-end session (ALPN, stream header, chunk size), the Unix-socket handshake byte by byte with fixed keys and challenges and what it exports, a message 2 under a key of small order that a verifier must refuse, link addresses |
| [`datatype.json`](datatype.json) | section 5 | NoxDataType payloads: every kind, nested and repeated callables, map key order, float widths; decoding of non-canonical and invalid inputs; dangling callable indices |
| [`placement.json`](placement.json) | section 6 | salt derivation, scores, the fixed-point `-log2` and weighted scores, `place` and `place_on` results for fixed views, weights and needs, needs checks, `prefer_site` |
| [`relays.json`](relays.json) | section 9.8 | the order of candidate relays: for the first relay and for the last, with and without `via-dialled`, with a relay that answered it has no path, and with a list that names members outside the view |
| [`draw.json`](draw.json) | sections 6.9 and 6.10 | draw keys from placement seeds; draws at a call's request id, a worker's loop and a broadcast message, with every label, as values and as indices for `n` from 2 to 16; the two-choices candidates of several attempts of one call |
| [`select.json`](select.json) | sections 6.11 and 6.12 | the hierarchy of a declared and of a measured cost table (a pair given twice, a missing pair, an unlisted node): distances, balls with their heights, and `cover(k)`; selections by `N(n)`, exact shares and sampled shares, at the root, around a node at a radius or at `cover(k)`, and at a key's home, in the global and the local order; sampled decisions with `h`, `h_p` and `L(h_p)`; the sizes of exact shares |
| [`fencing.json`](fencing.json) | section 7 | tag order, stamped writes on a replica, freshest reads, quorum validity and majority sizes |
| [`register.json`](register.json) | section 9.5 | a register replica's answers to queries, prepares and stores: promises, rejections, fencing; a notice that a round is over, which gets no answer; tags carry the writer's incarnation; a growth's freeze, seal and install, seal records, and a replica that awaits an install |
| [`epoch.json`](epoch.json) | section 7.8 | epoch order; an epoch counter replica's answers to queries, prepares and stores, the claims they name, the recoveries it records and names in its replies, and a replica without its state answering `recovering` |
| [`state.json`](state.json) | sections 2.5, 7.5, 9.1, 9.2, 9.3, 9.4, 9.5, 9.5.1, 9.7, 9.8 and 9.11 | a `hello` with its incarnation, a client's with the proof of a shared secret, and the hellos of links opened to ask to join and to watch; the proof for a fixed exporter; `map` entries with Lamport tags and the digest of a map that holds them; `register` frames (with a growth's requests and answers), the `pins` frames of a catch-up, `epoch` and hold frames byte for byte: grant, confirm and release requests, signed replies, the holder's epoch with its certificate, `back`, `take-over` and `proof`, a move's freeze, seal and install, a recovery read and its answer, and a local client's `confirm`, its certified answer, and the `voters` a sink pins; `effect-wait` and `effect-done`; `invoke` between two workers of a group, and from a client; a client's `call` by key with a credential, a request id and a callable given back, and to any worker; a `reply` that fails with `refused`, and one that fails with a settled `unavailable`; the news of a lent hold in `local-hold-event`; `refused` for a hello the worker does not admit; `watch-start` and `start-gone`; `echo`, `echoed` and `drain`; `relay-held`; and a `hello` whose `asks` this version does not know, which a worker reads and refuses |
| [`map.json`](map.json) | section 9.5 | `map` entries that name a premise (the register tag of the value a write was made from): their buckets and hashes, and the digest of a map that holds them; which of two entries of one key a merge keeps; writes that name a premise or none on a replica, with each outcome, written or superseded, and the entries at the end |
| [`hold.json`](hold.json) | sections 2.1 and 7.5 | a hold's signed statements: voters' Ed25519 keys from fixed seeds and their worker ids, the bytes that name instances, votes, each signing its voter's incarnation, and answers with the bytes signed; certificates checked against a voter set, one for every result; proofs that a voter lied, two votes of two incarnations of one voter, which prove nothing, and the same two with a certificate that counts the earlier, which do, or the later, which do not; a sink's fence over raises and effects, with an equivocation it refuses |
| [`blob.json`](blob.json) | sections 7.7 and 9.5 | chunk hashes, manifests and blob ids of fixed blobs; manifests a reader must refuse; `blob` frames byte for byte; how an item is cut into pieces |
| [`effects.json`](effects.json) | sections 9.3 and 9.11 | effect key hashes with their slots and register keys; argument hashes; a root's request id and the request id of a call it sends; slot values and their bytes, each of which decodes to itself |
| [`membership.json`](membership.json) | section 9.2 | sequences of membership messages and rounds, with the events, progress and statuses each one leads to: fresh and stale heartbeats, suspicions confirmed by several accusers and judged by the fresh heartbeats of other workers, a lone accuser that checks first, refutations, incarnation order, a group of two, a degraded worker, a full list whose dead record counts as a suspicion, tombstones |
| [`signing.json`](signing.json) | sections 8.7 to 8.9 | publisher and revocation keys (RFC 8032 test keys); the signature file of the tiny package of `pkg.json`, byte for byte; revocation lists byte for byte; the install check with every result; lists a host accepts or refuses, one for every refusal reason |
| [`threshold.json`](threshold.json) | section 8.10 | threshold keys, 2 of 3: one from a dealer, the RFC 8032 test 1 key split into shares, and one from distributed key generation with every package of both rounds and each holder's seed; key records with the reason each refused one is refused; signings of a package, a revocation list (by two and by three holders) and a credential, with each holder's nonces, the commitments, the request, the signature shares and the signature; the refusals of the signing steps; and the checks of a host that trusts the three keys |
| [`credentials.json`](credentials.json) | section 14 | issuer keys and key ids; issued, attenuated and crafted credentials byte for byte, one with a subject epoch among them, and, for each credential that a trust set of both issuers at epoch 0 accepts, the scope the checker reads from its issued block; checks with their results, one for every refusal reason, with the id a `revoked` result names, checks that the actions `admit` and `connect` do not stand in for each other and that a grant holds its action to its own targets, checks of subjects' floors and malformed subject epochs, and checks of the scopes of revoked ids; lifts, whether a revoked id may leave a trust set; whether credentials are narrowed to some restrictions; target patterns |
| [`pkg.json`](pkg.json) | sections 8 and 9.9 | a tiny package: its input files, the tar stream's size and first header, the digest (the tar stream's hash), its service description as a value and in CBOR; accepted and refused manifests, including the mode and the API levels; packages that must be refused, such as one that imports a kernel interface without kernel mode |

## How they are made and checked

The vectors are generated from the reference implementation by ignored tests, and checked by the same test files:

| File | Test |
|---|---|
| `net.json` | `crates/noxerve-net/tests/vectors.rs` |
| `datatype.json` | `crates/noxerve-datatype/tests/vectors.rs` |
| `placement.json` | `crates/noxerve-placement/tests/vectors.rs` |
| `relays.json` | `crates/noxerve-placement/tests/relay_vectors.rs` |
| `draw.json` | `crates/noxerve-placement/tests/draw_vectors.rs` |
| `select.json` | `crates/noxerve-placement/tests/select_vectors.rs` |
| `fencing.json` | `crates/noxerve-replication/tests/fencing_vectors.rs` |
| `effects.json` | `crates/noxerve-replication/tests/effect_vectors.rs` |
| `register.json` | `crates/noxerve-replication/tests/register_vectors.rs` |
| `epoch.json` | `crates/noxerve-replication/tests/epoch_vectors.rs` |
| `state.json` | `crates/noxerve-runtime/tests/state_vectors.rs`; its frames between a worker and a client and its proof also `clients/python/tests/test_vectors.py` |
| `map.json` | `crates/noxerve-replication/tests/map_vectors.rs` |
| `hold.json` | `crates/noxerve-replication/tests/hold_vectors.rs`; also `clients/python/tests/test_hold_vectors.py` |
| `blob.json` | `crates/noxerve-runtime/tests/blob_vectors.rs` |
| `membership.json` | `crates/noxerve-membership/tests/vectors.rs` |
| `pkg.json` | `crates/noxerve-pkg/tests/vectors.rs` |
| `signing.json` | `crates/noxerve-pkg/tests/signing_vectors.rs` |
| `threshold.json` | `crates/noxerve-pkg/tests/threshold_vectors.rs` |
| `credentials.json` | `crates/noxerve-credential/tests/vectors.rs` |

`cargo test` checks them. To regenerate one file, run its generator, for example:

```sh
cargo test -p noxerve-placement --test vectors -- --ignored generate_vectors
```

Regenerating changes a file only when the code's behaviour changed; review the diff as a change to the protocol.

The checks go further than comparing outputs:

- `net.json`: the tests play one side of a Unix-socket link, of a QUIC link and of a relayed link's session by hand, with the bytes from the file, against the crate's driver on the other side.
- `threshold.json`: signing is randomized, so the file fixes each holder's nonces, from which every later value of a signing follows; the test reads the nonces back, recomputes each commitment, request, signature share and signature, and verifies the signature as an ordinary Ed25519 signature. Distributed key generation is rerun from the seeds and must give the file's packages and record byte for byte.
- `placement.json`: the test file contains a second implementation of section 6, written from the specification. It computes the scores in the file, and both it and the crate must produce every ranking.
- `select.json`: the test file contains a second implementation of sections 6.11 and 6.12, written from the specification. It computes the ultrametric by its definition, as a minimax closure over every path rather than a spanning tree, and both it and the crate must give every distance, ball, cover and selection.

## Notes

- The package digest in `pkg.json` is the hash of the tar stream, not of the compressed file, so an implementation with another Zstandard encoder matches it too.
- The two components of the tiny package in `pkg.json` are pinned, and its generator takes them from the file instead of building them again. Built again from the platform WIT, they come out with other bytes whenever the WIT grows or wit-component's version changes, and that would move the package's digest and the signature in `signing.json` while packing stayed the same. CI generates `pkg.json` twice and checks that both runs give the committed file byte for byte.
- `datatype.json` decode cases record what the reference decoder does with non-canonical input. Senders must produce the canonical `encode` bytes; matching the lenient decode cases is optional (specification, section 5.4). Refusing bytes in another form than an untagged byte string is not optional, as section 5.1 requires it.
- Large values in JSON: worker and node identifiers in `placement.json` and `select.json` stay below 2^53, an infinite cost in `select.json` is the text `"infinite"`, and 128-bit weighted scores and 64-bit `h` values are hex strings, so that every JSON parser reads them exactly. `fencing.json` uses the full 64-bit range for stamps (up to 18446744073709551615); read it with a parser that keeps 64-bit integers.
