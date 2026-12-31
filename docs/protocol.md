# NoXerve protocol, version 0 (draft)

Terms, boundaries, versions and owners are defined in [model.md](model.md).

Status: draft. This document specifies what the code defines today. Section 9, the frames that workers and clients exchange on a link, and section 14, caller credentials, are version 0 and provisional: they describe the reference implementation and will change. Version 0 is the version of this document, the protocol as specified; the **envelope version** in a hello (section 9.1) is a separate number, which rises once for each release whose section 9 differs from the release before, also while the document stays at version 0. Builds between two releases can share a number and still differ: only released builds are meant to meet. Sections marked "to be specified" are reserved.

## 1. Introduction

This document specifies the bytes that NoXerve workers and clients exchange and the results workers compute in agreement, precisely enough that a second, independent implementation interoperates with the first and computes identical placements. It covers:

- identities: peer keys, peer IDs and worker ids (section 2);
- frames and links: QUIC, Unix sockets, and relayed links through other workers (sections 3 and 4);
- values: the NoxDataType payload (section 5);
- placement: salts, scores and rankings (section 6);
- fencing: stamps and quorums, and provisionally the hold and log messages (section 7);
- packages: the `.nox` file, its manifest, signatures, the package trust set, revocation lists, threshold keys and the evolution from one version to the next (section 8);
- frames between workers and clients: the envelope, membership, calls and their routing, callables across workers, replicated state, admission and joining, and relayed streams (section 9, version 0, provisional).
- caller credentials: their format, attenuation and the offline check (section 14, version 0, provisional).

The shared-memory link is reserved (section 9.6). The reference implementation is NoXerve's Rust code today, `noxerve-runtime` and the crates it builds on, in this repository, from which NoXerve's WebAssembly library is being made ([roadmap.md](roadmap.md#the-move-to-the-webassembly-library)); test vectors generated from it are in [`spec/vectors/`](../spec/vectors/README.md) (section 12).

### 1.1 Conventions

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD", "SHOULD NOT", "RECOMMENDED", "NOT RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be interpreted as described in BCP 14 (RFC 2119, RFC 8174) when, and only when, they appear in all capitals, as shown here.

Notation:

- `a || b` is the concatenation of byte strings `a` and `b`.
- `u32be(x)` and `u64be(x)` are the 4- and 8-byte unsigned big-endian encodings of `x`.
- `len(b)` is the length of byte string `b` in bytes.
- Byte values are written in hexadecimal (`0x4e`), byte strings as hex digits (`4e584c31`) or as ASCII in quotes (`"NXL1"`), which then means the ASCII bytes without a terminator.
- `BLAKE3(x)` is the 32-byte BLAKE3 hash of `x`; `BLAKE3-keyed(k, x)` is BLAKE3 in keyed-hash mode with the 32-byte key `k`; `BLAKE3-derive-key(context, material)` is BLAKE3 in key-derivation mode, with a 32-byte output.
- Integers in pseudo-code are unsigned and of the stated width; `>>` and `<<` are logical shifts, `/` is division rounding down.

### 1.2 Terms

A **node** is a machine. A **worker** is one running copy of a service, sandboxed and sharing nothing with other workers; NoXerve implements this protocol for it. In today's Rust code each worker is its own operating-system process. A **client** is a program that calls workers without being one. The workers of one service that have joined each other form a **group**; each is a **worker** of it. Each worker and each client has its own **peer key** and **peer ID**. Two of them talk over a **link**; a link carries **frames** between them. This section specifies a link between two workers. Each worker has links of its own, today and in NoXerve's design; in the design (not built) the worker's own NoXerve decides its links and their frames, and the host, machine code with many threads, carries them over QUIC and TLS ([architecture.md](architecture.md#parallelism-on-a-node), [roadmap.md](roadmap.md#the-move-to-the-webassembly-library)). [concepts.md](concepts.md) defines the other terms. The **connecting side** of a link opens it, the **accepting side** listens for it.

## 2. Identities

### 2.1 Peer key

A worker's peer key is an Ed25519 key pair (RFC 8032). Each worker MUST have its own peer key. The public key is the 32-byte encoding of RFC 8032, section 5.1.5.

A verifier MUST verify the Ed25519 signatures that this specification has it check itself, by peer keys (the handshakes, and a hold's votes, answers, certificates and proofs, section 7.5) and by the keys of section 8, by these **strict rules**: it refuses a signature whose `S` is not below the group order, refuses a public key or an `R` that is a point of small order, and accepts only if the encoding of `[S]B - [k]A` equals the 32 bytes of `R`, where `k` is computed as RFC 8032 specifies. One signature then verifies for one key and one message only, on every implementation. A key of small order belongs to no one: with `R` of small order and `S = 0`, the check of RFC 8032 accepts a signature by it for about one message in four, so without these rules anyone could complete a handshake under such a key (vector `net.json`, `unix.small_order_key`). A key that a worker generates is never of small order.

Storing the key is local to a node and not part of the protocol. The reference implementation stores it as a PKCS#8 document (RFC 5958, RFC 8410) in PEM form with the label `PRIVATE KEY`, with file permissions `0600` on Unix; it reads PKCS#8 v1 and v2, PEM or DER.

### 2.2 Peer ID

The peer ID of a worker is

```text
peer_id = BLAKE3(public_key)        32 bytes
```

where `public_key` is the 32-byte Ed25519 public key. Peer IDs identify workers, never users.

### 2.3 Text form

The text form of a peer ID is its 32 bytes as 64 lowercase hexadecimal digits (`0`-`9`, `a`-`f`), most significant digit of each byte first, with no prefix or separator. A parser MUST refuse any other string, including uppercase digits, a `0x` prefix and any length other than 64.

Example (vector `net.json`, `peer_keys`): the RFC 8032 test 1 public key `d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a` has the peer ID `6c31041268f471609c79f5f2dbcc38e4a4ab2f4d416109a4e09fcf50fd0f0062`.

### 2.4 Worker id

Membership (section 9.2), placement (section 6.1) and the platform interface's `worker-id` name a worker by its **worker id**, an unsigned 64-bit integer derived from its peer ID:

```text
worker_id = u64be-decode(peer_id[0..8]) & 0x7fffffffffffffff
```

That is, the first 8 bytes of the peer ID read as a big-endian unsigned integer, with the most significant bit cleared, so that every worker id also fits a signed 64-bit integer (the NoxDataType `Int` of section 5.1, and the integers of most languages). The peer ID above has the worker id `0x6c31041268f47160`, in decimal `7796016907071811936`.

A worker MUST derive a peer's worker id from the peer ID its link authenticated (section 4), never from a claim inside a frame. Two workers whose peer IDs agree in their first 63 bits have the same worker id; with peer keys from a secure random source this is negligible for any size of root cluster ([L9](facts.md#layer-1-links)).

### 2.5 Incarnation

An **incarnation** names one start of a worker's process: an unsigned 64-bit integer that differs from every incarnation an earlier start of the same worker id used. A worker takes its incarnation when it starts, before it sends anything:

- It is `c · 2³² + x`. `c`, the **count**, numbers the starts of the worker from 1, and `x`, the **draw**, is a number below 2³² from a cryptographically secure random source. Two starts with the same count therefore share an incarnation with probability 2⁻³², and then nothing tells them apart ([L9](facts.md#layer-1-links)).
- A start takes the count of the last start it knows of plus one: the one in its data directory, or a later one that a worker it joins through names. Without either, it takes the count 1.
- It stores its incarnation on stable storage, synced, before it uses it, if it has a data directory. The reference implementation keeps it as decimal text in the file `incarnation`, and refuses to start if the file is damaged or no count is left.

Of two starts of one worker, the one with the larger count **passes** the other. Two different starts with the same count pass each other: they began without knowing of each other, from the same state or from none, so neither has the worker's last state for sure. Where a worker orders two starts of another, for its verdicts (section 7.5, lifetimes) and its membership records (section 9.2), the start with the larger incarnation **comes after** the other, also of two with the same count, so that every worker orders them alike.

**The group remembers.** Every worker keeps, for each other worker, the last incarnation it has taken in and the one before that, from a hello (section 9.1), also one that a worker it asks while it joins sends, in membership metadata (`start`, section 9.2) or in a recovery that a replica of its recorded (sections 7.8 and 9.5). With a data directory it stores them (the file `starts`). A worker that gets a hello of its group with an incarnation that the one it keeps passes refuses it with the reason `superseded` and the one it keeps, `k`; it keeps `k`:

- A newcomer that joins takes the next incarnation after `k`, and goes on with its join as that start (section 9.7). Its **line of starts was passed**. Another worker it asked may know a later start still: the newcomer takes no admission until every worker it asked before has answered or its link closed, and raises again past any later start one of them names. A `watch-start` is a source too (section 9.7): one that a worker of its group, admitted, sends it about another start of its own worker with the same count, a start it began without knowing of, has it take the next incarnation after that one, stored before it answers; one about its own start, or about one with a smaller count, teaches it nothing. Any worker that passes the admission a newcomer passes can so have it go on past a start it ties with, and set its state aside: the same trust in its group that a refusal takes, by design.
- A worker that runs ends, takes no more writes, and answers nothing more; its line of starts was passed. It sends no goodbye, since its worker has not left, and hands no map over; a leave that is under way ends (section 9.5). Before it says so to its program, it marks its data directory so: the file `incarnation` then holds `k` and the word `passed`. It takes this only from a worker of its group.

**A line of starts that was passed.** The state in such a directory is of a start that was not the last: a copy of the directory made earlier, or the directory of a process that went on while the same worker was started elsewhere. It lacks what the worker promised since, so no start may answer with it. The newcomer that finds this out as it joins, and the next start that finds the mark, do the same: they move the state (`registers`, `holds`, `leases`, `blobs`) to `passed/k` in the data directory, take the next incarnation after `k`, and go on as a worker that lost its state (section 9.5). The mark stays until the directory says by itself that the worker lost its state, so a start that stops in between is followed by one that does it again. What was set aside is for people to look at, or to delete; no start reads it.

**What this guarantees.** A start is answered by no worker that has heard of another start of that worker id with the same count or a larger one. What only workers it has not met have heard of, because they are down or cut off, stays unknown to it until it meets one of them, and then one of the two ends.

Two starts take the same incarnation only if they have the same count and the same draw. For a start that takes the count `c`, the chance is at most `s / 2³²`, where `s` is the number of earlier starts with the count `c` that it has not heard of: one for each time that the worker's data directory was lost or copied and nobody it met remembered. Two starts are then told apart, but not always which came first. Where the order counts, in a recovery after a loss of state, a quorum closes the gap: the replicas that a recovering replica reads include one that recorded its recovery before this one, if there was one, and that replica knows the incarnation it recovered in (sections 7.8 and 9.5) and refuses a start that it passes.

Incarnations keep the tags, request ids and hold rounds of one start apart from those of every other start (sections 7.5, 7.6, 7.8, 9.5), with no clock. They are not membership incarnations (section 9.2), which a worker raises to refute a suspicion.

At most one start of a worker acts at a time. Every wait of a worker that leaves ends on an event, or, where it still counts its ticks or rounds, on a timeout that is known debt ([decisions.md](decisions.md#round-counts-being-removed)), and none waits for something that may never come. A worker that leaves its group sends its goodbye (section 9.2). Each goodbye is queued on a link to its member, or given up once that member cannot be reached, as when the dial fails within its counted ticks or is refused, or a relayed open ends because membership doubts the member (section 9.8), so that a worker cut off from every other still leaves. Then it waits until each link has taken every frame queued on it, or has closed, or membership has declared the link's peer dead or gone. A link with no member, as a client's or one whose hello has not come, has no verdict to wait for, so the wait for it ends once this worker has admitted or refused its peer's hello, or once it closes, and it is closed or cut with the others after. Meanwhile its membership, which has left, keeps detecting the failures of the members whose links still hold frames for them, and only theirs: it probes them in turn, asks helpers about one that does not answer and gives its verdict as before, but probes no other member and exchanges no member list. A peer that stopped without dying, and so takes no frame, thus ends the wait with its verdict, and its link is cut then: ended at once, without waiting for its frames. A peer that answers gets every frame, however slowly it reads: no count of rounds ends this wait. Then the start is over: from then on it MUST NOT open or accept a link, act on a frame or answer one. It closes each link once the peer has its frames (section 4.2.5). As no verdict can come any more, it cuts a link to a member that has a verdict at once, and a link that writes no frame during a whole round of its membership then, also while it waits for the peer to acknowledge the last of them. A start that a later one passed ends the same way, without the wait before, since it answers no probe. It still reads each link until the link closes, and drops what it reads, so that a peer that leaves at the same time can write its own frames and close. It MUST NOT write to its data directory once it reports that it has stopped, and it reports so only when the writes under way are done. Only then may the next start with the same peer key begin, in the same process or another. The reason is the rule that the newest link to a worker wins (section 9): a link from a start that has left would take the place of the next start's, and the state of replicas and voters that it kept would count in quorums that the next start's newer state belongs in. The reference implementation refuses a start, at once and before it stores or sends anything, while another start on the machine uses the same peer key file or data directory. It holds the operating system's exclusive lock on the key file (on Windows, on a file beside it with `.lock` added to its name) and on the file `lock` in the data directory for as long as the start runs. The system ends a lock when the process dies, so a worker whose process was killed starts again without a wait. A worker whose files cannot be locked, as on some network file systems, does not start. A key that the program gives as a value has no file to lock: the reference implementation refuses a second start with it in the same process only. It does not see a copy of the key file, or the same key on another machine, so whoever starts the workers MUST NOT run those. If two run all the same, each with a directory of its own, the group ends the earlier one as soon as a worker that has heard of both meets it, as above.

## 3. Frames

A link carries **frames**: byte strings delivered whole, in order, or not at all. Their content is defined in section 9; this section defines only how frames travel on links that carry a byte stream (both links in section 4).

### 3.1 Encoding

Each frame is written as

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | `length`: `u32be(len(payload))` |
| 4 | `length` | `payload` |

A frame of length 0 is valid. Frames follow each other with no padding or separator.

### 3.2 Limits

Each endpoint has a **maximum frame size** `M`, set locally. The default is 1 MiB (`M = 1048576`). This version has no negotiation of `M`, so endpoints SHOULD use the default.

- A sender MUST NOT send a frame whose payload is longer than its own `M`. The reference implementation refuses such a frame before writing anything, and the connection stays usable.
- A receiver MUST read the 4-byte length before the payload and MUST check it against its own `M` before reading or buffering the payload. A length greater than `M` is a fatal error for the connection (sections 4.2.6 and 4.3.5). A length equal to `M` is valid.

`M` cannot exceed `2^32 - 1`, the largest length the encoding can express.

## 4. Links

### 4.1 Link addresses

A link address names a link driver and where to reach a worker through it:

| Form | Meaning |
|---|---|
| `quic://HOST:PORT` | QUIC over UDP (section 4.2). `HOST` is an IPv4 address, a DNS name, or an IPv6 address in brackets (`quic://[::1]:43100`). `PORT` is a decimal number from 0 to 65535 and is REQUIRED. `HOST` MUST NOT be empty or contain `/`, `?`, `#` or `@`; an IPv6 address MUST be in brackets. |
| `unix:///PATH` | A Unix domain socket at the absolute path `/PATH` (section 4.3). The path is taken literally, without percent-decoding. |

Any other scheme is invalid. The canonical form writes an IPv6 host in brackets and everything else as given. Link addresses are what programs give NoXerve (listen and join addresses) and what workers announce (`listen` in the hello, worker addresses in membership).

### 4.2 The QUIC link

The QUIC link connects workers on different nodes. It provides reliable, ordered, encrypted and mutually authenticated frames.

#### 4.2.1 Transport

The link uses QUIC version 1 (RFC 9000) secured with TLS 1.3 (RFC 9001, RFC 8446). Endpoints MUST NOT negotiate any other TLS version.

| Parameter | Value |
|---|---|
| ALPN protocol ID (RFC 7301) | `"noxerve-link/1"` (`6e6f78657276652d6c696e6b2f31`). Both sides MUST offer exactly this ID; the accepting side MUST refuse a connection that does not offer it. |
| TLS server name (SNI) | `"noxerve.invalid"`. Verifiers MUST ignore it. |
| Signature scheme for `CertificateVerify` | `ed25519` (`0x0807`) only. |
| Key exchange and cipher suites | Any TLS 1.3 group and suite both sides support. Implementations SHOULD support `x25519` and `TLS_AES_128_GCM_SHA256`. |
| `initial_max_streams_bidi` | 1 from the accepting side, 0 from the connecting side: the connecting side may open the one bidirectional stream of section 4.2.4, and the accepting side none. |
| `initial_max_streams_uni` | 0: neither side may open unidirectional streams. |
| Keep-alive | The reference implementation sends a QUIC PING after 10 seconds without traffic and uses an idle timeout of 30 seconds. These are local choices, not requirements. |

#### 4.2.2 Certificates

Each side MUST present exactly one X.509 certificate (RFC 5280) and no intermediates: the accepting side as the TLS server certificate, the connecting side as the TLS client certificate. Client authentication is REQUIRED.

The certificate MUST be self-signed with the worker's peer key:

1. `subjectPublicKeyInfo.algorithm` is id-Ed25519 (OID 1.3.101.112, RFC 8410), and the subject public key is the worker's 32-byte Ed25519 public key;
2. `signatureAlgorithm` is id-Ed25519;
3. `signatureValue` is a valid Ed25519 signature over the DER bytes of `tbsCertificate`, made with that same key, under the strict rules of section 2.1, which refuse a key of small order.

A verifier MUST check these three conditions, MUST refuse a certificate whose DER encoding has trailing bytes, and MUST NOT check anything else in the certificate: names, validity dates, extensions and key usage are ignored, and there is no certificate authority. The peer's ID is then `BLAKE3(subject public key)` (section 2.2). TLS 1.3's `CertificateVerify` proves that the peer holds the private key.

The reference implementation issues a certificate with the subject alternative name `noxerve.invalid` and rcgen's default validity; any certificate that meets the conditions above interoperates.

#### 4.2.3 Peer checks and admission

A side MUST NOT act on the peer ID of the peer's certificate before the TLS handshake has completed, and so before TLS has verified the peer's `CertificateVerify`: until then, the certificate only claims a key. During the handshake a side checks the certificate's form (section 4.2.2) and nothing else.

Once the handshake has completed:

1. The connecting side MAY name an **expected peer ID**. If it does, and the peer ID the handshake proved is another, the connecting side MUST close the connection before opening the frame stream.
2. Each side asks its **admission hook** whether the proven peer may hold a connection. If the hook refuses, the side MUST close the connection before any frame.

A side that refuses its peer this way closes the QUIC connection with application error code 2 (section 4.2.5). A connecting side that sees its connection closed with code 2 before the stream header arrives was not admitted.

The admission hook is a filter on peer IDs, and the reference implementation's admits every proven peer. Admission by credential is decided on the peer's hello (section 9.7), and so is which peers take part in membership (section 9.1).

**Exporter.** What a connection **exports** under a label `L` is the TLS 1.3 exporter of RFC 8446, section 7.5, with the label `L`, an empty context and a length of 32 bytes. Both sides derive the same bytes, and nobody else can: they come from the handshake's secrets. A value bound to them, such as the proof of a shared secret (section 9.7), is good on this connection only.

#### 4.2.4 The frame stream

After the QUIC handshake:

1. The connecting side opens one bidirectional stream (the first client-initiated bidirectional stream, stream ID 0) and writes the 4-byte **stream header** `"NXL1"` (`4e584c31`).
2. The accepting side accepts that stream, reads 4 bytes and MUST close the connection unless they equal `"NXL1"`. It then writes `"NXL1"` on the stream.
3. The connecting side reads 4 bytes and MUST close the connection unless they equal `"NXL1"`. The connection is established when it has read them.

From then on, both directions of the stream carry frames as in section 3.1, immediately after the header. The transport parameters of section 4.2.1 allow no other stream: everything a link carries, relayed streams included (section 9.8), travels as frames on this one.

The QUIC and TLS handshakes plus the stream headers MUST complete within a timeout; the reference implementation uses 10 seconds on both sides and drops a connection that exceeds it.

```mermaid
sequenceDiagram
    participant C as connecting worker
    participant A as accepting worker
    C->>A: QUIC Initial: TLS 1.3 ClientHello, ALPN "noxerve-link/1"
    A->>C: ServerHello, CertificateRequest, self-signed Ed25519 certificate, CertificateVerify, Finished
    Note over C: checks A's certificate and CertificateVerify, then compares<br/>A's peer ID with the expected peer and asks admission
    C->>A: self-signed Ed25519 certificate, CertificateVerify, Finished
    Note over A: checks C's certificate and CertificateVerify, then asks admission
    C->>A: stream 0: "NXL1"
    A->>C: stream 0: "NXL1"
    Note over C,A: frames on stream 0, both ways
```

#### 4.2.5 Closing

To close normally, a side finishes its sending direction of the stream (FIN) after the last frame, waits for the peer to acknowledge it, and then closes the QUIC connection with application error code 0 and an empty reason. A live peer's QUIC stack acknowledges what arrives within the credit it gave, whether its program reads or not, so this wait ends on that event; the side sets no time on it. Where the peer may have stopped, the side ends the wait on an event of its own: the reference implementation cuts the link on membership's verdict, or once a whole round of its membership passes in which the link made no progress (section 2.5), or, for a refusal a newcomer sends, when its own join ends (section 9.7). A worker that refuses a start of its own group as `superseded` does not close the link itself: the peer closes it once it has read the refusal (section 9.7). A side with nothing left to deliver, such as a client whose requests were answered or given up, closes the connection at once, with the same code. Either way, frames the peer has not acknowledged may be lost. A receiver that sees the connection closed with application error code 0 MUST treat it as the end of frames.

| Application error code | Meaning |
|---|---|
| 0 | normal close |
| 1 | protocol error: a received frame was larger than the receiver's maximum. Reason phrase `"frame too large"`. |
| 2 | refused: the peer is not the expected one, or the admission hook refused it (section 4.2.3). Reason phrase `"not admitted"`. |

Any other code, a transport error or an idle timeout ends the connection with an error.

#### 4.2.6 Oversized frames

A receiver that reads a length greater than its maximum (section 3.2) MUST close the connection with application error code 1 and report an error.

### 4.3 The Unix-socket link

The Unix-socket link connects two workers on the same node through a Unix domain stream socket (`SOCK_STREAM`). It provides reliable, ordered and authenticated frames. It does not encrypt: it relies on the operating system's process isolation, and the socket's directory SHOULD be accessible to the workers' account only.

#### 4.3.1 Handshake messages

A socket proves nothing about the process at the other end, so both sides prove their peer keys with a signed challenge before any frame. The handshake has four messages, in this order:

**Message 1, connecting to accepting side (68 bytes):**

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | header `"NXU1"` (`4e585531`) |
| 4 | 32 | `C_pub`: the connecting side's Ed25519 public key |
| 36 | 32 | `c`: the connecting side's challenge |

**Message 2, accepting to connecting side (132 bytes):**

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | header `"NXU1"` |
| 4 | 32 | `A_pub`: the accepting side's Ed25519 public key |
| 36 | 32 | `a`: the accepting side's challenge |
| 68 | 64 | `sig_A`: Ed25519 signature by `A_pub` over `T_A` |

**Message 3, connecting to accepting side (64 bytes):**

| Offset | Size | Field |
|---|---|---|
| 0 | 64 | `sig_C`: Ed25519 signature by `C_pub` over `T_C` |

**Message 4, accepting to connecting side (1 byte):**

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | status: `0x00` admitted, `0x01` not admitted |

The accepting side MAY send message 2 as soon as it has read message 1.

#### 4.3.2 Transcripts

```text
L_A = "noxerve unix link v1: accepting side"     (36 bytes)
L_C = "noxerve unix link v1: connecting side"    (37 bytes)

T_A = L_A || a || c || A_pub || C_pub            (164 bytes)
T_C = L_C || c || a || C_pub || A_pub            (165 bytes)
```

Each signer's own challenge and key come first. Signatures are pure Ed25519 (RFC 8032, section 5.1.6) over the whole transcript. The role labels keep one side's signature from being accepted as the other's, and fresh challenges keep an old handshake from being replayed.

Each challenge MUST be 32 bytes from a cryptographically secure random source, fresh for every handshake.

#### 4.3.3 Checks

The connecting side, after reading message 2:

1. MUST check that the header is `"NXU1"`;
2. MUST verify `sig_A` over `T_A` with `A_pub`, by the strict rules of section 2.1;
3. derives the accepting side's peer ID `BLAKE3(A_pub)`; if it named an expected peer ID, the two MUST be equal;
4. asks its admission hook about that peer ID.

If any step fails, it MUST close the socket without sending message 3. Otherwise it sends message 3 and reads message 4. A status of `0x00` establishes the connection; `0x01` means it was not admitted; any other value is a protocol error. In both error cases it MUST close the socket. Message 4 is not signed: it arrives on the socket whose other end proved `A_pub` in message 2, so only the accepting side could change it, and whatever status it sends is its answer.

The accepting side, after reading message 1, MUST check the header and close the socket if it is not `"NXU1"`. After reading message 3, it MUST verify `sig_C` over `T_C` with `C_pub`, by the strict rules of section 2.1, and close the socket without sending message 4 if the signature is invalid. It then derives `BLAKE3(C_pub)`, asks its admission hook, and sends `0x00` (the connection is established) or `0x01` (followed by closing the socket).

The whole handshake MUST complete within a timeout; the reference implementation uses 10 seconds on both sides.

```mermaid
sequenceDiagram
    participant C as connecting worker
    participant A as accepting worker
    C->>A: 1. "NXU1", C_pub, c
    A->>C: 2. "NXU1", A_pub, a, sig_A over T_A
    Note over C: verifies sig_A, derives A's peer ID,<br/>compares it with the expected peer, asks admission
    C->>A: 3. sig_C over T_C
    Note over A: verifies sig_C, derives C's peer ID, asks admission
    A->>C: 4. status 0x00 (or 0x01)
    Note over C,A: frames both ways
```

#### 4.3.4 Frames and closing

After message 4 with status `0x00`, the socket carries frames in both directions as in section 3.1, starting with the next byte. A side closes by shutting down its sending direction after the last frame. A receiver that reaches end of stream at a frame boundary MUST treat it as the end of frames; end of stream inside a frame is an error.

#### 4.3.5 Oversized frames

A receiver that reads a length greater than its maximum (section 3.2) MUST NOT read further frames from the connection and reports an error. The link has no way to tell the peer why.

#### 4.3.6 Exporter

What a Unix-socket connection exports under a label `L` (section 4.2.3) is

```text
L_X = "noxerve unix link v1: exporter"           (30 bytes)

export(L) = SHA-256(L_X || c || a || C_pub || A_pub || L)
```

with the challenges and keys of the connection's handshake, the connecting side's first on both sides. The challenges are fresh, so every connection exports other bytes. The link does not encrypt, so a process that reads the socket's traffic also sees them; the threat model trusts such a process (section 11).

### 4.4 The relayed link

A relayed link connects two workers of a group that cannot open a link of their own: one behind a NAT, one reachable only over a serial or radio link to another worker, a small device that talks only to its hub, or a partition that separates some pairs and not others. It runs through one or two **relays**, workers that hold links to the workers on either side, over a **relayed stream** (section 9.8). It provides reliable, ordered, encrypted and mutually authenticated frames, end to end, as the QUIC link does. The relays carry ciphertext only: they can delay or drop the stream, which ends the link, but they cannot read a frame or change one unnoticed.

The worker that opens the stream is the **opening end**, the worker it reaches the **accepting end**.

#### 4.4.1 The session

The two ends run TLS 1.3 (RFC 8446) over the bytes of the relayed stream:

| Parameter | Value |
|---|---|
| Roles | the opening end is the TLS client, the accepting end the TLS server |
| ALPN protocol ID | `"noxerve-relay/1"` (`6e6f78657276652d72656c61792f31`). Both sides MUST offer exactly this ID; the accepting end MUST refuse a session that does not offer it. |
| TLS server name | `"noxerve.invalid"`. Verifiers MUST ignore it. |
| Certificates | as on the QUIC link (section 4.2.2): one self-signed Ed25519 certificate per side, client authentication REQUIRED |
| Signature scheme for `CertificateVerify` | `ed25519` (`0x0807`) only |
| Key exchange and cipher suites | as on the QUIC link (section 4.2.1) |
| Resumption and early data | none: the accepting end sends no `NewSessionTicket`, and the opening end offers no pre-shared key and no early data. Every session runs a full handshake with fresh ephemeral keys. |

The bytes of the session, TLS records, travel as the `data` of `relay-data` frames (section 9.8), in order, in chunks of at most 65536 bytes, and smaller where the credit of section 9.8 asks for it. A chunk boundary has no meaning: a record may span chunks.

#### 4.4.2 Peer checks and admission

As on the QUIC link (section 4.2.3), an end acts on the peer ID of the other end's certificate only once the TLS handshake has completed, `CertificateVerify` included. Then the opening end MUST close the session unless the proven peer ID is the accepting end's, which it names as its expected peer; the accepting end MUST close the session unless it is the peer ID named as `from` in the stream's `relay-open` frame (section 9.8). Each end then asks its admission hook. An end that refuses the other closes the session without writing the stream header of section 4.4.3. The program's admission decision follows on the hello, inside the session, as on every link (section 9.7): the relays play no part in it. The session exports as the QUIC link does (section 4.2.3), from its own TLS handshake; the opening end is the one that opened the link (section 9.1).

#### 4.4.3 The frame stream

After the handshake, each end writes the 4-byte stream header `"NXR1"` (`4e585231`) as its first application data, and reads the other end's; an end MUST close the session unless they are equal. The opening end's link is established when it has read the header, so it learns whether the accepting end admitted it. From then on, the application data carries frames as in section 3.1, both ways, and the frame limit of section 3.2 applies to them, not to the records or chunks that carry them. The handshake and the headers MUST complete within a timeout; the reference implementation uses 10 seconds.

```mermaid
sequenceDiagram
    participant A as opening worker
    participant B as relay
    participant C as accepting worker
    A->>B: relay-open, to C, from A, hops 2
    B->>C: relay-open, to C, from A, hops 1
    C-->>B: relay-opened, credit
    B-->>A: relay-opened, credit
    A->>B: relay-credit
    B->>C: relay-credit
    A->>C: (through B) TLS 1.3 ClientHello, ALPN "noxerve-relay/1"
    C->>A: (through B) ServerHello, CertificateRequest, certificate, CertificateVerify, Finished
    Note over A: checks C's proof, then C's peer ID against the expected peer C
    A->>C: (through B) certificate, CertificateVerify, Finished
    Note over C: checks A's proof, then A's peer ID against "from"
    A->>C: (through B) "NXR1"
    C->>A: (through B) "NXR1"
    Note over A,C: frames inside the session, hello first; B passes on ciphertext
```

#### 4.4.4 Closing

To close normally, an end sends TLS `close_notify` after its last frame, then `relay-close`. A receiver that reads `close_notify` at a frame boundary MUST treat it as the end of frames. A stream that ends without `close_notify` (`relay-close`, or the end of a link it runs over), and `close_notify` inside a frame, are errors. A record that fails its check is a fatal error: the session ends, as TLS requires.

## 5. Values: NoxDataType

A NoxDataType value is ordinary data that may contain **callables**: functions owned by some worker that anyone holding the value can invoke. A value travels as a **payload**:

| Field | Content |
|---|---|
| `data` | exactly one CBOR data item (RFC 8949) encoding the value, as below |
| `callables` | an ordered table of `n` callable handles |

Inside `data`, a callable is its zero-based index in `callables`. This section defines `data` and the meaning of the indices. How a handle in the table is represented between workers is defined in section 9.4.

### 5.1 Value kinds

Every value is one of nine kinds. Each kind except null is a CBOR map with exactly one entry, whose key is the kind's name as a text string:

| Kind | Encoding | Range |
|---|---|---|
| null | the text string `"Null"` | |
| bool | `{"Bool": b}`, `b` the simple value `true` (`0xf5`) or `false` (`0xf4`) | |
| int | `{"Int": i}`, `i` an unsigned (major type 0) or negative (major type 1) integer | signed 64-bit |
| float | `{"Float": f}`, `f` a CBOR float (major type 7) | IEEE 754 binary64 |
| text | `{"Text": t}`, `t` a text string | UTF-8 |
| bytes | `{"Bytes": b}`, `b` a byte string (major type 2) | |
| list | `{"List": [v0, v1, ...]}`: an array of values | |
| map | `{"Map": {k0: v0, k1: v1, ...}}`: a map from text strings to values | keys distinct |
| callable | `{"Callable": i}`, `i` an unsigned integer | 0 to `2^32 - 1` |

The kind names are case-sensitive: `Null`, `Bool`, `Int`, `Float`, `Text`, `Bytes`, `List`, `Map`, `Callable`.

Bytes are an untagged byte string and nothing else. A receiver MUST refuse bytes given in another form, such as an array of integers or a byte string under a tag.

Examples (vector `datatype.json`):

| Value | `data` |
|---|---|
| null | `644e756c6c` |
| int 256 | `a163496e74190100` |
| float 1.5 | `a165466c6f6174f93e00` |
| bytes `01 02 ff` | `a1654279746573430102ff` |
| callable 0 | `a16843616c6c61626c6500` |

### 5.2 Canonical encoding

Senders MUST produce exactly this encoding, so that two implementations produce identical bytes for the same value:

1. Every length and integer uses the shortest head that holds it (RFC 8949, section 4.2.1, "preferred serialization" of arguments). Lengths are definite. No tags are used.
2. A float uses the shortest of binary16, binary32 and binary64 from which the original binary64 value is recovered **bit for bit**. Thus `1.5` is `f93e00`, `100000.0` is `fa47c35000`, `0.1` is `fb3fb999999999999a`, `-0.0` is `f98000`, infinity is `f97c00`, and the quiet NaN `0x7ff8000000000000` is `f97e00`. Widening a NaN keeps its sign and payload and sets its quiet bit, as IEEE 754 conversion does, so a quiet NaN is shortened when its low payload bits are zero, and a signaling NaN stays binary64.
3. Map entries (kind map) are ordered by their keys as byte strings of UTF-8, compared bytewise (shorter first when one is a prefix of the other). This is **not** the RFC 8949 deterministic order, which compares the encoded keys: `{"b", "aa"}` is written `"aa"` first here.
4. `data` contains the one data item and nothing after it.

### 5.3 Callable indices

Every callable index in a value MUST be less than `n`, the length of the table. An encoder MUST refuse to encode a value that breaks this rule, and a decoder MUST refuse such a payload after decoding the value. The same index MAY appear more than once, and a table entry MAY be unreferenced.

### 5.4 Decoding

A receiver MUST accept the canonical encoding. The reference decoder is more lenient. Senders MUST NOT rely on any of the following. They are listed so that a second implementation can choose to match, except the refusal of bytes in another form than an untagged byte string, which section 5.1 requires of every receiver.

| Input | Reference decoder |
|---|---|
| null given as `{"Null": null}` | accepted |
| non-shortest heads, indefinite-length strings, arrays and maps | accepted |
| an indefinite-length string with a chunk that is itself indefinite-length | accepted, the chunks joined in order |
| map entries out of order | accepted |
| a map with a duplicate key | accepted; the last entry wins |
| tags | skipped, but for bytes; tags 2 and 3 (bignums) are accepted for int if the value fits |
| float as binary16, binary32 or binary64 | accepted |
| bytes after the data item | ignored |
| an unknown kind name, or a kind map with other than one entry | refused |
| int outside the signed 64-bit range, int given as a float, float given as an integer | refused |
| text that is not valid UTF-8, a map key that is not text | refused |
| bytes given as an array of integers | refused (section 5.1) |
| bytes given as a byte string under a tag, also tag 2 or 3 | refused (section 5.1) |
| callable index of `2^32` or more | refused |
| empty `data` | refused |
| 128 or more nested lists | refused (127 decode) |

Senders SHOULD NOT nest containers more than 127 deep.

### 5.5 Semantics

A callable always belongs to the worker that created it. Each worker keeps, per peer, a table of the callables it lends and a table of the callables it borrows; calling a borrowed callable sends the call to the owner's runtime. Section 9.4 defines the messages that do this.

## 6. Placement

Placement answers "which workers are responsible for this key?" by computation. Every worker with the same inputs MUST compute the same result. Two implementations that follow this section compute identical results bit for bit.

### 6.1 Inputs

| Input | Type |
|---|---|
| `salt` | 32 bytes, the same for every worker of a group |
| worker and node identifiers | unsigned 64-bit integers; a worker is named by its worker id (section 2.4) |
| `domain` | a byte string that separates independent uses, such as `"task"` or `"service"` |
| `key` | a byte string |
| `k` | how many workers to return |

A **view** is an epoch (an unsigned 64-bit integer) and a set of distinct workers. The epoch versions the view; it does not enter the computation.

### 6.2 Salt

```text
salt = BLAKE3-derive-key("noxerve 2026 cluster salt", seed)
```

where `seed` is the group's placement seed. The worker that starts a group takes the seed its program gives it; the reference implementation uses the service id's UTF-8 bytes when the program gives none. A newcomer takes the seed from the worker that admits it (section 9.7), so every worker derives the same salt. Example: the seed `"lab"` gives `fa78645c835b6720742d5b83d77e79fba05e0b0bbd4ee6a638794fead016fc67`.

### 6.3 Score

The score of worker `m` for `domain` and `key` is

```text
S(m) = BLAKE3-keyed(salt, u64be(len(domain)) || domain || u64be(len(key)) || key || u64be(m))
```

Scores are compared as 32-byte unsigned big-endian integers, which is the same as comparing the byte strings bytewise.

### 6.4 `place`

`place(salt, view, domain, key, k)` returns the workers of the view ordered by `(S(m), m)` descending, that is, by score, and by the larger worker id when two scores are equal, truncated to the first `min(k, number of workers)`. The result has no duplicates. An implementation MUST treat the view's workers as a set: duplicates in its input are removed and their order is irrelevant.

### 6.5 Weighted score

For weighted placement, each node has a weight `w`, an unsigned 32-bit integer.

```text
h = u64be-decode(S(m)[0..8]) | 1               the first 8 bytes, lowest bit set

L(h): -log2(h / 2^64) in 32.32 fixed point, computed exactly as:
    e = 63 - leading_zeros(h)                  floor(log2 h), 0..63
    x = (h << 62) >> e                         128-bit; h / 2^e in Q2.62, in [1, 2)
    f = 0                                      64-bit
    for i = 31 down to 0:
        x = (x * x) >> 62                      128-bit arithmetic
        if x >= 2^63:                          x >= 2 in Q2.62
            x = x >> 1
            f = f | (1 << i)
    L = ((64 - e) << 32) - f                   always >= 1

W(m) = (w << 64) / L(h)                        128-bit, rounded down
```

As `h` grows, `L` never increases and `W` never decreases. Nothing uses floating point. For example (vector `placement.json`, `neg_log2`), `L(0x8000000000000000) = 2^32` (one half is 1.0), `L(0xc000000000000000) = 1782572487`, `L(1) = 64 * 2^32` and `L(0xffffffffffffffff) = 1`.

### 6.6 Needs

A node's **profile** is its weight, an optional cluster (text, the name of a cluster of the hierarchy that contains the node; the key `site` in the test vectors), a set of features (text) and a map of amounts (text to unsigned 64-bit integer). **Needs** are a set of features and a map of minimum amounts. A profile meets needs if and only if:

1. its weight is greater than 0;
2. every needed feature is among its features; and
3. for every needed amount `(name, min)`, the profile has an amount for `name` and it is at least `min`.

Features, amount names and clusters are compared as exact byte strings (case-sensitive).

### 6.7 `place_on`

`place_on(salt, nodes, needs, domain, key, k)` takes nodes with their profiles. It keeps the nodes whose profile meets `needs`, orders them by `(W(m), S(m), m)` descending, and returns the first `min(k, number kept)`. Node identifiers in the input SHOULD be distinct. A node given more than once counts once, by its first entry in that order (its largest weight among the entries kept), and the result has no duplicates.

With equal weights, `W` orders nodes as `S` does, and ties in `W` fall back to `S`, so `place_on` returns the same order as `place` over the same identifiers. A node with weight 2 wins about twice as many keys as one with weight 1.

### 6.8 `prefer_cluster`

`prefer_cluster(ranked, cluster, cluster_of)` reorders a ranking: the workers whose cluster equals `cluster` come first, then the others, each part in its original order. A worker without a cluster is in the second part.

Clusters are a preference only. No result in sections 6.4 and 6.7 depends on a cluster.

### 6.9 Choosing by load

Sections 6.4 to 6.8 are pure functions of shared inputs, and every worker computes them alike. Choosing one worker for one call also weighs load, which each caller observes for itself, so this choice is local (section 10, rule 7): two callers may choose differently for the same key, and nothing in the protocol depends on their agreeing. A caller keeps, for each worker it sends calls to (itself included), the number of its own calls in flight there, `f(m)`.

**With a key: bounded loads.** Given `ranked`, the full ranking of the key over the view (section 6.4), and `L`, the sum of `f(m)` over `ranked`, the capacity is

```text
cap = ceil(c × (L + 1) / len(ranked))
```

and the choice is the first `m` of `ranked` with `f(m) < cap`, where `c ≥ 1` is the load bound (the reference implementation uses 1.25, as an integer number of thousandths). Some worker always qualifies, because the loads cannot all reach `cap`. When every `f(m)` is equal, `ranked[0]` qualifies, so a caller that sees no overload MUST choose `ranked[0]`: the key keeps its worker. The order for retries is the choice first, then the rest of `ranked` in rank order.

**Without a key: two choices.** For attempt `a` of a call, the caller takes the workers of the view other than its own, sorted by worker id; with `n` of them, it picks the one at `index(x₀, n)` and the one at `(first + 1 + index(x₁, n − 1)) mod n`, where `x₀` and `x₁` are the draws at the call's request id with the label `two-choices` and the counters `2a` and `2a + 1` (section 6.10); both, if `n` is 2, and the only one if `n` is 1. When the call may run on the caller's own worker, it adds that worker. It chooses the candidate with the lowest cost `(f(m) + 1) × (1 + r(m) + h(m))`, where both terms are counts of the caller's own membership rounds, so no clock is read (planned). `r(m)` is a peak estimate of the whole rounds its calls to `m` took, from sending to the reply. A sample above the estimate replaces it, each round with no such sample lowers it by one toward zero, so a worker that was slow is tried again, and a call that fails with `unavailable`, `timeout` or `refused` counts as a sample of one round more than the estimate. A worker never measured has `r(m) = 0`. `h(m)` is the number of rounds since the caller last had news of `m`'s heartbeat, and 0 for the caller's own worker. Today's reference implementation still weighs `(f(m) + 1) × latency(m)`, a peak EWMA with time constant τ = 10 s of the time its calls took, which this rule replaces. Ties go to the caller's own worker, then to the first worker drawn. So every attempt and every copy of a call draws the same pair for the same attempt index, on any worker; only the costs, which each caller observes for itself, may choose differently.

### 6.10 Draws

Every random choice a worker makes is a **draw**: a function of the group's seed and of the position of the computation that makes it, never of a shared stream of numbers, so that a choice does not depend on how many other choices were made before it, or in what order.

```text
draw-key = BLAKE3-derive-key("noxerve 2026 draw key", seed)
draw(pedigree, label, counter) =
    u64le(BLAKE3-keyed(draw-key, u64be(len(pedigree)) || pedigree
                                 || u64be(len(label)) || label
                                 || u64be(counter))[0..8])
index(x, n) = (x × n) >> 64                     128-bit; in 0..n
```

`seed` is the group's placement seed (section 6.2), which only the members of the group hold, so a peer outside the group can neither predict nor steer a draw. The **pedigree** names the computation that draws:

| Pedigree | Bytes | For |
|---|---|---|
| a call | its 16-byte request id (section 9.3) | choices made on the call's behalf: the same for every attempt and copy of the call |
| a worker's loop | `u64be(worker id) \|\| u64be(incarnation)` | choices of the worker's own rounds; the counter is `round × 65536 + n`, where `n` counts the draws of one label in that round |
| a message | `u64be(sender) \|\| u64be(sequence number)` | choices about one broadcast message |

The **label** names the kind of choice, so that two kinds at one position never share a number:

| Label | Pedigree | Counter | Chooses |
|---|---|---|---|
| `two-choices` | call | `2a`, `2a + 1` for attempt `a` | the two workers a call without a key compares by load (section 6.9) |
| `retry-order` | call | 0 | where in another service's list of workers a call starts, so that every attempt of the call keeps one order (section 9.9) |
| `join-order` | the newcomer's own worker id and incarnation | 0 | the order in which a newcomer tries the addresses it may join through (section 9.7), a shuffle seeded by the draw; the newcomer has no group seed yet, so its draw key comes from the seed its program gives, or its service id |
| `anti-entropy` | worker's loop | round | the member a worker's replicas exchange digests with (section 9.5) |
| `sync-phase` | worker's loop | round | the phase of a member's full-list exchanges (section 9.2) |
| `probe-ring` | worker's loop | round | the shuffled order of a member's probe ring (section 9.2) |
| `probe-insert` | worker's loop | round | where a member that entered the view goes in the probe ring |
| `probe-helpers` | worker's loop | round | the members a probe asks to check a target indirectly |
| `peers` | worker's loop | round | the alive members that membership sends repairs and indirect checks to |
| `fanout-digest` | worker's loop | round | the member a fan-out relay sends a digest of what it holds |
| `fanout-pull` | message | `8 × ask + i` | the member a fan-out relay asks for a missing message |

A choice that needs more numbers than one draw seeds a generator of its own from one draw; the reference implementation uses SplitMix64. Choices of a worker's loop are local (section 10, rule 7): nothing depends on two workers making them alike, and a worker may make them otherwise. The draws of a call are not: every attempt and copy of a call must draw the same pair for the same attempt, so that a retry repeats its first try's candidates.

A worker never chooses from the operating system's randomness; that is kept for secrets, such as keys. [`spec/vectors/draw.json`](../spec/vectors/draw.json) lists draw keys from seeds, draws at the three kinds of pedigree with their indices for `n` from 2 to 16, and two-choices candidates for several attempts.

### 6.11 Hierarchy

The **hierarchy** groups nodes by the cost of communicating between them. Every process that holds the same cost table computes the same hierarchy, bit for bit.

**Costs.** A cost is a value of `ℕ ∪ {∞}`: an unsigned 32-bit integer, or `∞`, which is larger than every integer. A **cost table** is a hierarchy epoch `η` (an unsigned 64-bit integer), a set of node identifiers (unsigned 64-bit integers), and entries `(a, b, cost)`. The table is read as a symmetric dissimilarity `d` over its nodes:

- `d(a, a) = 0`, and an entry of a node with itself is ignored;
- a pair given in more than one entry, in either order, costs the least of its entries;
- a pair given in no entry costs `∞`, and an entry that names a node outside the table is ignored.

`d` need not satisfy the triangle inequality. Under the node convention, `d(a, b) ≥ 1` for distinct nodes, since cost 0 means one machine. The epoch names the table; it does not enter the computation.

**Declared cost.** An operator may instead give each node a **location path**, a sequence of place names such as `["asia", "taipei", "rack-3"]`, compared as exact byte strings. With `K` the length of the longest path, two distinct nodes whose paths share a common prefix of `c` places cost `K + 1 − c`: the node itself is the last step of its own path, so nodes with equal paths cost 1. A node given more than once keeps its least path in lexicographic order.

**Distance.** The distance `u(a, b)` is the subdominant ultrametric of `d`:

```text
u(a, a) = 0
u(a, b) = min over paths a = x0, x1, ..., xk = b of max_i d(x_i, x_i+1)      for a ≠ b
```

the least, over paths through the table's nodes, of the largest cost along the path. If `a` or `b` is not a node of the table and `a ≠ b`, `u(a, b) = ∞`. `u` satisfies `u(a, c) ≤ max(u(a, b), u(b, c))` and `u ≤ d`, and it is the largest such function below `d`. For declared costs, `u = d`. The reference implementation computes `u` by Kruskal's algorithm over the entries, ordered by `(cost, smaller id, larger id)`: `u(a, b)` is the largest cost on the spanning tree's path from `a` to `b`. Any algorithm that gives the same `u` conforms.

**Balls.** For a node `p` and a radius `r`, the **ball** `B(p, r)` is the set of nodes `q` with `u(p, q) ≤ r`; for `r = ∞` it is every node, listed in the table or not. A **cluster** is a ball, a **node** is `B(p, 0)` under the node convention, and the **root cluster** is `B(p, ∞)`. Two balls are nested or disjoint, every node of a ball gives the same ball at the same radius, and the balls of one radius partition the nodes. A ball's **height** is the largest distance between two of its nodes (`∞` for the root cluster), and its **least node** is its least identifier.

**Cover.** Given a list of nodes, one entry per candidate (section 6.12), so that a node may appear more than once, `cover(p, k)` is the least radius `r` for which `B(p, r)` holds at least `k` entries: the `k`-th smallest of `u(p, n)` over the entries. `cover(p, 0) = 0`, and `cover(p, k) = ∞` when there are fewer than `k` entries.

### 6.12 Select

Select chooses candidates for a key at a scope. It is a pure function of its inputs, computed alike by every process that holds them.

**Inputs.**

| Input | Type |
|---|---|
| `salt`, `domain`, `key` | as in sections 6.2 and 6.3 |
| candidates | a view epoch `e` and entries `(id, node, weight)`: unsigned 64-bit id and node, unsigned 32-bit weight |
| hierarchy | a cost table at a hierarchy epoch `η` (section 6.11) |
| scope | the root; a ball around a node, with a radius or `cover(k)`; or the key's home at a radius |
| order | global, or local from a node |
| count | `N(n)`; an exact share `(p, min, max)`; or a sampled share `p`. Shares are in parts per million, unsigned 32-bit |

The candidates are a set by id: an id given in more than one entry keeps the entry with the largest weight, and among those the least node. A candidate is **eligible** when its weight is above 0. A candidate of weight 0 is never selected and never counted.

**Global order.** For each candidate `m`, with `S(m)` its score (section 6.3) and `W(m)` its weighted score at its weight (section 6.5), the global order lists candidates by `(W(m), S(m), m)` descending. Each candidate's key depends only on the candidate, so the order of a set of candidates is the global order restricted to it.

**Local order from node `p`.** Candidates by `u(p, node)` ascending, and by the global order among candidates at the same distance.

**Scope.** The candidates **in scope** are the eligible candidates whose node lies in the scope's ball:

- **Root:** every eligible candidate; the radius is `∞`.
- **Around `p` at radius `r`:** `B(p, r)`.
- **Around `p` at `cover(k)`:** `B(p, r)` for `r = cover(p, k)` over the nodes of the eligible candidates, one entry per candidate.
- **Home at radius `r`:** `home(key, r)`, below.

**Home.** `home(key, r)` is the ball of radius `r` that the key ranks first among the balls of radius `r` that hold an eligible candidate. Each such ball is named by its least node `b`, weighted by the sum `w` of the weights of the eligible candidates in it (an unsigned 64-bit integer), and ordered by `(W, S, b)` descending, where `S` is the score of `b` under the domain `domain || "/home"` and `W = (w << 64) / L(h)` from that score as in section 6.5. At `r = ∞` the home is the root cluster. With no eligible candidate there is no home and nothing is selected.

**Counts.** With `c` candidates in scope, ranked in the chosen order:

- **`N(n)`:** the first `min(n, c)`.
- **Exact share `(p, min, max)`:** the first `size` of the ranking, where `p` above 1,000,000 counts as 1,000,000 and, in 128-bit arithmetic,

  ```text
  size = min(c, min(max, max(min, ceil(p × c / 1000000))))
  ```

- **Sampled share `p`:** every candidate in scope for which `sampled(m, p)` holds, in ranking order:

  ```text
  sampled(m, p) = false                              if weight(m) = 0 or p = 0
                  true                               if p ≥ 1000000
                  L(h) ≤ weight(m) × L(h_p)          otherwise (128-bit)
      where h   = u64be-decode(S(m)[0..8]) | 1       as in section 6.5
            h_p = ((1000000 − p) << 64) / 1000000    128-bit, rounded down
  ```

  A candidate of weight `w` is selected with chance `1 − (1 − p / 10^6)^w`. The decision depends only on the salt, the domain, the key, the candidate's id and weight, and `p`, so every process, the candidate included, makes it alone and alike, without a view.

**Result.** The selected ids in ranking order, the radius the scope came to (`cover(k)` as the cost it resolved to), and the epochs `(e, η)` of the inputs.

**Agreement.** A selection is as agreed as its inputs. Two processes agree on a sampled share for every candidate they both consider. Every other selection is agreed between processes that hold the same candidates and the same hierarchy; a selection on which correctness depends (voters, replica sets of linearizable keys, exact shares) is computed from an agreed view and an agreed hierarchy and names both epochs, so that a receiver that knows a newer epoch can refuse what was decided on an older one (planned, with the agreed view and the agreed hierarchy).

**Disruption.** At a fixed scope, removing a candidate that `N(n)` or a sampled share did not select changes nothing; a new candidate changes `N(n)` only by entering it, and a sampled share only by its own selection; a join or a leave changes at most two candidates of an exact share. [`spec/vectors/select.json`](../spec/vectors/select.json) lists distances, balls, heights and covers for a declared and a measured cost table, selections for every kind of scope, order and count, sampled decisions and exact sizes.

## 7. Fencing: stamps and quorums

### 7.1 Stamps

A **stamp** is a pair `(epoch, sequence)` of unsigned 64-bit integers. Stamps are ordered lexicographically: first by `epoch`, then by `sequence`. `(2, 0)` is newer than `(1, 2^64 - 1)`. For holds the whole stamp fences the holder (section 7.5).

### 7.2 Applying a write

A replica holds at most one value with the stamp and writer it was written with. A write `(writer, stamp, value)` is applied as follows:

- if the replica holds this very write (the same `writer`, `stamp` and `value`), the write MUST be accepted again, and the replica is unchanged;
- otherwise, if the replica holds a value and `stamp` is not newer than the held stamp (`stamp <= held`), the write MUST be refused as **stale**, and the replica is unchanged;
- otherwise the replica MUST store `writer`, `stamp` and `value`.

So a retried write gets the answer its first attempt got, as long as nothing newer has been stored in between (section 13). An equal stamp from another writer, or with another value, is refused. A replica that holds no value accepts any stamp.

### 7.3 Reading

Given replies from replicas, the freshest is the reply with the newest stamp among those that hold a value. If several have that stamp, the one with the larger writer identifier wins. The choice depends only on the replies, not on the order they are given in. (The reference implementation breaks a remaining tie, equal stamps and writers, by the larger value; section 7.2 makes such replies hold the same write.)

### 7.4 Quorums

A replica set of `n` replicas with write quorum `w` and read quorum `r` is valid if and only if

1. `2w > n` (two writes cannot both commit),
2. `r + w > n` (a read overlaps the latest write), and
3. `w <= n` and `r <= n` (both quorums can be gathered).

An implementation MUST refuse an invalid configuration. The reference implementation checks rule 1 first and reports `no-majority`, then rule 2 and reports `no-overlap`, then rule 3 and reports `unattainable`. Together the rules imply `n >= 1`, `w >= 1` and `r >= 1`. The usual configuration is the majority, `w = r = floor(n / 2) + 1`; an empty replica set has none, and asking for its majority MUST be refused (`no-replicas`).

Quorums intersect only within one replica set. An object whose replicas must agree (a register key, a hold) therefore **pins** its replica set: its replicas keep the first set they accept and refuse requests for any other, so that all quorums of the object are drawn from one set, whatever views its clients compute from. Section 9.5 gives the rules for registers and holds.

Section 9.5 defines the messages that read and write replicas.

### 7.5 Holds (version 0, provisional)

This section and the next are provisional. They fix the fields of the messages and the rules for handling them. Section 9.5 gives the encoding of the hold messages between workers; `spec/vectors/state.json` fixes some of them byte for byte, and `spec/vectors/hold.json` fixes the signed statements, certificates, proofs and a sink's fence. The log's encoding is not defined yet. They may change before version 1.

A **hold** grants **epochs**, each to at most one worker, its **holder**. A majority of a fixed set of `n` **voters** grants them; `q = floor(n / 2) + 1`. The workers that may have the hold are **candidates**. No clock decides anything: no message carries a time or a duration, and no worker compares its clock with another's. No rule of the hold counts rounds or waits for time: every wait ends by an event, a message, a link that closes or opens, or what membership says, and membership's heartbeat (section 9.2) is the only rhythm. A holder counts nothing, a candidate counts nothing, and neither does a voter.

**Instances.** A hold has one **instance** per scope it is declared with: one for the whole group (`group`), or one per node (`machine`), whose voters and candidates are the workers on that node. Every signed statement names its instance by these bytes, where `lp(x)` is the length of `x` as a 32-bit big-endian integer followed by `x`:

```text
instance = lp(service id) || lp(hold name) || lp(scope) || 0x00            (one instance per scope)
         = lp(service id) || lp(hold name) || lp(scope) || 0x01 || lp(key) (an instance per key)
scope    = "group" | "machine/" || node name
```

A worker on a node without a name uses `machine/worker:<its worker id>`: it is a node of its own.

**Epochs.** A hold's epoch travels as a stamp (section 7.1), in the fields named `token`. A grant names `(e + 1, 0)`, where `e` is the largest epoch among the `highest` stamps a candidate has seen in replies and the epochs it asked for before. The epoch alone names a holder's time with the hold. These hold under any pace, pause, loss or clock step:

1. epochs are unique and grow from holder to holder;
2. each epoch has at most one holder;
3. a sink that fences by epoch (below) takes effects in epoch order, and never an older epoch after a newer one.

They do not keep two workers from acting at the same instant: a holder that has not yet learned of a newer epoch still acts, and only a sink's fence refuses those effects. A service whose effects must not overlap sends them to fenced sinks.

**Lifetimes.** A **lifetime** is one start of a worker: its worker id and its incarnation (section 2.5). Each voter takes **verdicts** on candidates from its membership (section 9.2): `alive`, `suspect` or `dead`, and learns each candidate's current incarnation from the link it sends on (its `hello`, section 9.1); its own worker's it knows from the start, so a grant it stored for an earlier start of that worker is of a lifetime that is over. A holder's lifetime is **over** for a voter once its membership declared that lifetime dead, or once it has heard from the same worker in another incarnation. A suspected holder is alive. A verdict is about one lifetime. A `dead` verdict ends that lifetime and every one it comes after (section 2.5), never a later one, which is alive until a verdict on it says otherwise, and `alive` takes back a `dead` of the same lifetime only. The voter takes each verdict on the start that the membership record it was taken on names (`start`, section 9.2), never on the latest start of the worker it knows of, as news that an old start died can come after the new start's `hello`. Every record of a worker names its start, a tombstone too (section 9.2, the member list), so every verdict names one. A voter MUST NOT take a verdict on a record that names none as one on any lifetime, as a guess could take a live holder for dead.

**Rounds.** Requests and replies carry a round `(incarnation, seq)`: the candidate's incarnation (section 2.5) and a counter of its rounds within that incarnation, which every candidate of one start numbers on from the last.

**Messages.** From a candidate to a voter:

| Request | Fields |
|---|---|
| `pre-vote` | round, version, probe (a boolean) |
| `grant` | round, token, version |
| `confirm` | round, token, version, certificate (optional) |
| `release` | round, token, successor (optional lifetime), version, waits |

From a voter to a candidate, each with the voter's signature (below):

| Reply | Fields |
|---|---|
| `pre-vote` | round, refusal (optional), highest |
| `granted` | round, token, holder (a lifetime) |
| `confirmed` | round, token, holder: yes to a `confirm`, without a vote |
| `released` | round |
| `refused` | round, refusal, highest |

A refusal is one of `recovering`, `behind` (with the voter's version), `held` (with the holder), `stale`, `superseded`, `no-path`, `named` (with the worker the voter names), `dead`, `moving` (the voter promised a move of its voter set, section 9.5) and `unproven` (the voter did not grant the epoch, and asks for the certificate). `recovering` promises nothing, and only a voter whose write failed or that has no storage sends it, or one that cannot vote yet and cannot come to with the workers in reach (below). A voter that **cannot vote yet**, because it lost its state and has not recovered, awaits the moves to its set (rule 6 of the voter set, section 9.5), or is not pinned while its worker catches up (rule 1 there), answers nothing. To its candidate it is a slow voter, and an attempt waits for it as for any other, without a deadline of its own. It keeps the newest request of each candidate, in memory, and once it can vote it decides each against its state at that moment, as if the request came then, and sends the answer on the link it came over. A newer request of the candidate takes the place of the one kept; a kept request is dropped when a later start of its candidate is known, when that start is declared dead, when a `withdraw` covers its round, or when its link has closed by the time it is decided. A crash loses the kept requests. Every link to the voter closes with it, and once a link opens again the candidate takes the voter as back and asks it again what the round under way lacks. A voter that cannot vote yet **and cannot come to with the workers in reach** answers `recovering` instead, to each request it gets and to each it keeps, as nothing it waits for can end its wait. Its worker's first view is complete (section 9.5), and its catch-up waits for a worker out of that view, or its recovery only for voters that membership has out of reach. A worker that answered the catch-up only in part completes its answer once it can, and before the first view is complete a worker out of it may be one still to enter it. Neither ends the wait. So the two cases sit apart. One that may still come to vote stays silent and keeps the request, and the candidate's round waits for it; one that cannot refuses, and the round ends, as an operation on a set that cannot answer does. A `release` without a successor is the exception. The candidate counts a voter that refused it as `recovering` as one that has not answered, and nothing else would tell it once the voter can vote, as no link to it need close. So the voter keeps such a release all the same, refuses it once, and decides it once it can vote, as any kept request, and sends that answer unasked. The voter tells them apart on events alone, never on a timer. The events are a request, a change of the view and the completion of the first, a link that closes, an answer to its catch-up or its recovery, and a recovery that starts. A voter whose first view is not complete keeps its requests until it is. It completes once the list of the group's workers comes (section 9.7). The list comes from the start that admitted it, once that start is back (the test `a_worker_whose_member_crashes_goes_on_once_that_one_is_back`); from a later start of that worker that replaced it (`a_worker_whose_member_is_gone_for_good_goes_on_once_it_is_replaced`); or, once a member said that the start is gone (`start-gone`), from another worker it joins through (`a_worker_given_two_addresses_enters_through_the_other`). A worker given no other address, whose admitter stays away for good and is not replaced, stays in limbo (section 9.7), and the requests its voter keeps wait with it, as does a round of a candidate that needs that voter. A candidate refused so goes on as after any refusal. `version` is the sender's state version; `highest` is the voter's newest granted token.

Between candidates:

| Message | Fields |
|---|---|
| `back` | rank, version, incarnation, token, claims |
| `take-over` | token, certificate (optional), version, back, failed |
| `unreleased` | token, voter |

Between any workers of the group: `proof`, two votes (below).

**Signed statements.** A voter signs every reply with its peer key, under the strict rules of section 2.1. A reply `granted` is a **vote**: "I, in my incarnation `incarnation`, grant epoch `token` of `instance` to `holder`". It names no round and no candidate, so that the votes of one grant can be gathered; it names the voter's incarnation, the one of its start (section 2.5), so that a voter that lost its state signs a new statement where it votes again. Every other reply is an **answer**, signed over its round and the candidate it goes to. Both name the **trust epoch** `trust` they were made under, an unsigned integer (0 for now). The signed bytes, with every integer 64-bit big-endian:

```text
vote   = "noxerve hold vote" || 0x00 || lp(instance) || trust || token.epoch || token.sequence
         || holder.worker || holder.incarnation || incarnation
answer = "noxerve hold answer" || 0x00 || lp(instance) || trust || candidate
         || round.incarnation || round.seq || kind || refusal || parameter
         || highest.epoch || highest.sequence
```

`kind` is one byte: 1 for `pre-vote`, 2 for `released`, 3 for `refused`, 4 for `confirmed`. `refusal` is one byte: 0 for none, 1 `recovering`, 2 `behind`, 3 `held`, 4 `stale`, 5 `superseded`, 6 `no-path`, 7 `named`, 8 `dead`, 9 `moving`, 10 `unproven`; `parameter` is the version of `behind`, the holder of `held`, the worker named of `named`, and 0 otherwise. A `released` answer has `highest` `(0, 0)`, and a `confirmed` one has its token there; its holder is the candidate, in the incarnation of the round.

A candidate MUST count a reply only if its signature verifies under the key of the link it came on, and that key's worker id (section 2.4) is a voter of its set; and a vote only if the incarnation it signs is the one the link's `hello` names.

**Certificates.** The votes of `q` distinct voters for one epoch and one holder form the grant's **certificate**: the epoch, the holder, and one seal per vote, of the voter's public key, `trust`, incarnation and signature. Anyone who knows the voters' public keys checks a certificate from them alone. A certificate is **valid** for a voter set when every seal is by a key of the set, no key signs twice, every signature verifies over the vote's bytes, and there are at least `q` seals. A holder sends its epoch with its certificate, to other workers (section 9.5) and with its effects.

**Proofs.** A voter that keeps its rules never votes for two holders in one epoch within one incarnation, and in no later incarnation votes for another holder in an epoch where a certificate counts its vote (below). Two valid votes by one key for one epoch and two holders are a **proof** that the key's owner lied if they are of one incarnation, or if the first is of the earlier incarnation and a valid certificate counts it. Anyone checks the first kind from the key alone, as both votes sign the incarnation. The second kind carries the certificate, which the worker that checks the proof checks as it checks any certificate shown to it (section 9.5). A certificate that counts the later vote proves nothing, since a voter that recovered may vote again in an epoch whose vote it forgot, and that vote may reach a quorum, while the one it forgot decided nothing. Neither needs a record of recoveries. Only votes prove. An answer's seal names the voter's incarnation too, but its signed bytes do not cover it, and an answer counts in no certificate and no proof, so a changed one gains nothing. Two votes of two incarnations, of which no certificate counts the earlier, are no proof, since a voter that lost its state recovers in a new incarnation (below) and may vote again in an epoch whose vote it forgot. That costs no epoch, and convicts no voter that keeps its rules. A vote that took part in a certificate reached a quorum, and a recovery reads `n - q + 1` voters, which meet every quorum, so it sees that epoch, and votes in none at or below it. On a set that a move made, the recovery also waits for a voter that installed the move (section 9.5), whose `highest` is at least the move's floor, the largest `highest` of the quorum of the old set that sealed it, which meets every quorum of the old set. So every epoch that a certificate counts the voter's vote in, on its set or on one the hold moved on from, is at or below what its recovery reads. Only a vote that reached no quorum can be forgotten, and such a vote makes no holder and is in no certificate; what a voter that lies escapes by feigning that it lost its state is the proof of votes that decided nothing. That holds for a vote it signs under an earlier incarnation than one counted, too. If that vote is counted as well, the two certificates prove the lie with it first, and if not, it decided nothing. A vote from an incarnation below one that a recovery of its voter recorded counts in no certificate. The candidate drops it, as the replies of that incarnation (below). The record comes with the voters' replies, in their `recovered` lists, to the candidate that counts the votes; a worker that checks a certificate or a proof later needs none. Two valid certificates for one epoch with two holders hold a proof against every voter that signed both, in one incarnation or in two, with the vote of the earlier incarnation first and the certificate that counts it carried along, and two quorums always share one. A holder that breaks the rules can frame a voter that recovered (section 13, item 38). A worker that finds a proof MUST stop counting the liar's replies and votes, also those it has in a round under way, which goes on from the votes left; it SHOULD keep the proof on stable storage, and SHOULD send it to the other workers of the instance's scope, which do the same once they checked it. With crash-tolerant majorities, a voter that lies can give one epoch to two holders when it is in the meet of two quorums, but not without signing the proof against it.

**Voter state.** A voter keeps durable state: `highest` (a stamp, initially `(0, 0)`), `holder` (a lifetime or none), `released` (a boolean, initially false), `version` (initially 0) and `open`, a list of open tenures (below), initially empty. It also keeps, without storing them, the verdicts and the newest incarnation it knows of each candidate. A voter MUST decide without changing its state, store the state that follows from its decision, and only then take it in memory and send its signed reply. A voter whose write fails MUST keep its old state, and SHOULD answer `recovering`, which promises nothing. If the write reached the storage all the same, a later start has the state of a voter that stored the change and whose answer was lost: it can only refuse more.

**Open tenures.** A **tenure** is an epoch and the lifetime it was granted to. A voter that takes in a moved set (section 9.5), or that recovers (below), learns of epochs that others granted, and one of them may still be held. It keeps each that may be as an **open tenure**. An open tenure holds the tenure; whether it is `proven`, its certificate seen; and whether the voter `signs` it, that is, whether its stored state shows that it never voted for another lifetime in that epoch. A tenure **may be held**, by what some voters of a set say while `m` others say nothing, if `m` and those that name it, as their newest vote or an open tenure, are `q` together, and none of them says that it was released. A voter keeps every tenure that may be held, with two exceptions, each on evidence that the tenure ended. Of a worker, it keeps only the tenures of its newest start that anyone names, as a newer start ends the older one; and of one start, only the newest epoch, as a start holds one epoch at a time. A newer epoch alone never ends an open tenure, since one that no quorum granted leaves the holder of an older epoch holding. So the list holds at most one tenure for each start that got a vote and is not known to have ended. These are the contenders still alive, few at any group size, but the voter set's size does not bound them.

**Voter rules.** For a request from candidate `c` with version `v`, in a round of incarnation `i`:

1. The **check** for a new grant fails with `behind` if `v < version`, and with `held` if not `released`, `holder` is a lifetime of a worker other than `c`, and that lifetime is not over. It also fails with `held`, naming the newest of them, while the lifetime of an open tenure of a worker other than `c` is not over.
2. `pre-vote`: reply with the result of the check and `highest`, except that a `pre-vote` of a lifetime `(c, i)` that the voter takes for over by a verdict (section 7.5, lifetimes) replies `dead`, before any check: it waits nowhere (rule 7), and the candidate asks again in a later attempt, by then perhaps alive again or in a new lifetime; that a check that fails with `behind` for `c` while `holder = (c, i)` and not `released` replies `held` naming `c`: a successor behind the version handed over learns that the voter keeps an epoch for it, asks for it, and releases it once refused (candidate rule 2); and that a check that passes while the voter names a worker that ranks before `c` (rule 7) replies `named` naming that worker. A pre-vote MUST NOT change any state.
3. `grant` with epoch `T`: of a lifetime `(c, i)` that the voter takes for over by a verdict, refuse with `dead`, before any check, as a `pre-vote` (rule 2). Otherwise, if `T = highest` and `holder = (c, i)`, answer as in rule 6. Otherwise refuse if the check fails; with `named` if the voter names a worker other than `c` that ranks before it (rule 7), as it grants only that one while it names it, and then keeps the `pre-vote` of `c` open, or, if it keeps none, the grant's round in its place, unless `c` withdrew it; and with `stale` if `T <= highest`. To grant, set `highest = T`, `holder = (c, i)`, `released = false`, `version = max(version, v)` and `open` empty, and vote for `T` and `(c, i)`.
4. `confirm` with epoch `T`: of a lifetime that the voter takes for over, refuse with `dead`, as a `grant` (rule 3). Otherwise, if `T = highest` and `holder = (c, i)`, answer as in rule 6. Otherwise a valid certificate of `T` for `(c, i)` in the request **proves** that a majority granted it; its votes are of the voter's set, or of one before it as a fence takes them (section 9.5).
   - If `T > highest`, the voter missed the grant of `T`, which a majority gave without it: with the proof, grant `T` unless `v < version`. Without it, refuse with `unproven` if only an open tenure makes the check fail, and handle it as `grant` otherwise.
   - If `T <= highest` and `(T, (c, i))` is an open tenure, refuse with `superseded` if a newer epoch was granted, one that the voter voted for and that may be held, or an open tenure that is proven and whose lifetime is not over; with `behind` if `v < version`; and with `unproven` if this tenure is not proven and the request does not prove it. Otherwise every tenure of `T` and of older epochs but this one is over, so keep it as proven, drop those, and set `released = true` if `highest <= T`, and `version = v`. Vote for `T` and `(c, i)` if the voter signs it, and answer `confirmed` if not.
   - Otherwise refuse with `superseded`.

   A certificate that is not valid is not asked for again. Where the rule says `unproven`, the voter then refuses with `superseded`.
5. `release` with epoch `T` and successor `s`. If `s` is given, `highest` is `T` with its epoch plus one, `holder = s` and not `released`, this is a copy of a handover the voter applied: vote again for that epoch and `s`. Otherwise the release is the candidate's if `T = highest` and `holder = (c, i)`, or if `T > highest` and the check passes, a grant of `T` that has not reached the voter, or if `(T, (c, i))` is an open tenure; any other release is refused with `superseded`. A voter that names a worker ranking before `c` answers a release without a successor of `T > highest` with `released`, and changes nothing: it refused `c` the grant of `T` with `named`, so it keeps nothing for `c`, and stored, the release would void a grant of `T` to the worker named, which chose its epoch from what the same voters said. For a release that is the candidate's: with a successor `s` and `v < version`, refuse with `behind`, and change nothing: a successor at the holder's version would be refused a grant. With a successor `s` whose lifetime is not over, from which the voter sees no path to itself, take the release as without one, but refuse with `no-path` instead of replying `released`: an epoch the voter kept for `s`, a release of `s` might never reach. A voter sees a path from `s` as section 7.5 defines reach (when a holder comes), judged from the `via` records it has at that moment, and counts the first link only where a `via` record lists it; it errs only toward seeing none, which costs the handover and nothing else. With a successor `s` whose lifetime is not over, from which it sees a path, it is a **handover**: set `highest` to the next epoch `(T.epoch + 1, 0)`, `holder = s`, `released = false` and `version = max(version, v)`, and vote for that epoch and `s`: the successor holds under the state version handed over, or not at all. Without one, set `highest = T`, `holder = (c, i)` and `released = true`, and reply `released`, so that a late grant of `T` finds it used. Of an open tenure the voter drops it instead, with every older one of the same lifetime, and votes for a handover only if `T = highest`.
6. The epoch of record, again: refuse with `superseded` if `released`, with `behind` if `v < version`; otherwise set `version = max(version, v)` and vote for it again.
7. **Waiting pre-votes.** A `pre-vote` with `probe` true only asks for the voter's key: it is answered, and changes nothing else. Any other `pre-vote` refused with `held` or `named` stays **open** at the voter while the link it came on lasts, until the candidate withdraws it (a `withdraw` naming its round or a later one), and until the candidate's lifetime is over. An open `pre-vote` whose lifetime the voter comes to take for over by a verdict waits no more: the voter answers it once more with `dead`, and names it never. A worker named whose lifetime the voter comes to take for over is named no more, as if the link its `pre-vote` came on closed; it is told nothing, as it counts the voter's yes already and takes no second answer to that round but a `held` one, and the voter's word reaches it with its grant, its `withdraw`, or its next `pre-vote`. When the check passes for open pre-votes and the voter names no live worker, it answers the best-ranked of those it can grant once more, on the link that `pre-vote` came on, with a `pre-vote` reply without refusal: it **names** that candidate; if each open `pre-vote` fails the check for its version alone, each hears `behind` once. Every voter ranks by the succession order (candidate rules), the rendezvous score of the group's salt, `"noxerve hold"`, the hold's name and the worker id, so all rank alike. The naming moves only to a better-ranked worker: while the voter can grant and names a worker, a `pre-vote` of a worker that ranks before it and passes the check is named in its place, and the `pre-vote` of the one it named before is open again. A better-ranked worker whose open `pre-vote` fails the check for its version alone hears `behind` once, and asks again. Whenever the voter looks for an answer that is due while it is free to grant and names a worker, it names in its place the best-ranked open `pre-vote` that ranks before that worker and passes the check, and the `pre-vote` of the one it named before is open again: a voter that holds for a worker says yes to that worker's own `pre-vote`, and names it, while a better-ranked worker that asked meanwhile was refused with `held` and waits; a `release` of that holder of a round older than that `pre-vote`, as one sent again after a heal, ends no naming (as below), so once it is taken, that waiter would wait for a word that no event brings, while the worse-ranked ones wait at voters that name it. Otherwise the voter names nobody else until the worker it named holds, withdraws the round it was named in, asks again, or the link its `pre-vote` came on closes, or its lifetime ends; a release of an epoch that worker held before ends no naming of a `pre-vote` of a newer round than the release, as it asked again since. A `release` ends each attempt of its sender of an older round than its own, as a worker releases only between attempts and sends a release again with its round of then: the sender's `pre-vote` of an older round, open or named, waits no more, as after a `withdraw` of that round, and the voter may name a better-ranked worker; left named, a worker that asked again while it held there and then made way would keep that voter from a better-ranked waiter, while the other voters each name another worker. A `release` without a successor with `waits` true says that its sender makes way and asks again: when the voter takes it with `released`, names nobody, and keeps no open `pre-vote` of a worker that ranks before the sender, nor one of the sender of a newer round, it names the sender, as of that release's round and on the link it came on, as it named it before it granted it; the hold, free again, would otherwise wake a worse-ranked waiter that asks in vain while the sender asks again. A release that comes after a newer `pre-vote` of its sender, as one sent again over the next link, takes nothing's place: that `pre-vote` waits on, and is named as any other; so does one that comes after a newer `pre-vote` of its sender that the voter answered and kept nowhere, as one refused with `behind` or `dead`, at once or later as a second answer, since its sender asked again after that release: named as of the release, a sender that then gives the hold up would be named for good, and each worse-ranked waiter there would wait for a word that nothing brings; named as of the release, the sender would withdraw the answer to a round that is over, and its `pre-vote` would be gone where it believes that it waits. That naming ends as any other, and the sender's next `pre-vote` takes its place; once it ends, nothing of the sender waits there, as it asked nothing there. A voter takes the close of a link to the `pre-vote` that came on that link alone: a close that it learns of after a newer `pre-vote` came on another link leaves that one open, as the frames of one link and the close of another come in no fixed order. A voter keeps one `pre-vote` of each candidate, open or named: one of an older round than that one, which came late over another link, changes neither. It also remembers the newest round that each candidate withdrew, and the newest of its `pre-vote`s that it answered and kept nowhere, until it learns of a newer lifetime of that candidate (a grant refused `named` waits whatever that answer, as its round is no older than its `pre-vote`'s, and the candidate makes way): a `pre-vote` of that round or an older one that comes after is answered, and stays open nowhere, as its attempt is over. So is one of an older round than a `pre-vote` that the voter let go of answered: the one it answered with `held` naming that worker itself, after a handover made it the holder, and the one of a worker it granted the hold, of an older round than the grant's: a grant of an older attempt that comes late leaves a newer `pre-vote` open, which the voter then answers with `held` naming that worker itself. A `pre-vote` of the round let go of itself is the candidate asking again over the next link, as the link that took the first closed and the answer to it may be lost with it: the voter takes it as any other, and keeps it if it refuses it with `held` or `named`; kept nowhere, the candidate would wait there for a word that nothing brings. If another worker comes to hold first, by a grant or a handover, or as a holder that the voter took for dead and that membership says is alive again, the naming ends too, also a worker that held there before and released, whose grant of a newer epoch comes after the voter named another, and the named worker's `pre-vote` is open again, as one refused with `held`: otherwise, once that holder is lost, voters that still name two different workers that never hold would never give either a majority; meanwhile it refuses another worker's `pre-vote` with `named` naming the worker it named, unless the asker ranks before it, which it names at once, and the `pre-vote` of the worker named before is open again. Once another worker comes to hold, each worker named before, whose `pre-vote` waits here again, hears of the holder once by a `held` answer to that `pre-vote`, whatever its rank, as it counts the voter's yes no longer, which would otherwise complete a quorum for a grant round that cannot win while that holder holds (candidate rule 2). When another worker comes to hold while pre-votes are open, by a grant or a handover, the voter answers once more with `held` naming the new holder each open pre-vote of a worker that ranks before the new holder, and the best-ranked open one, each once for that holder and its epoch, and once more after a holder taken for dead is alive again, as what a waiter heard meanwhile may be a naming: a worker that ranks before the holder claims the hold from it (candidate rule 2), and one that was told nothing would wait there for good if the holder only keeps an epoch for a handover; if the new holder's own pre-vote is open, the voter answers it with `held` naming that worker itself.

A voter that restarts with its stored state goes on at once. A voter that has no stored state it can vouch for MUST NOT vote, as it would have forgotten `highest`, and could grant an epoch granted before. It cannot vote yet (above), and answers nothing until it has recovered. If it can store state, it recovers:

1. It asks the other voters of its set for their state, until `n - q + 1` of them answered (a set with fewer others cannot recover). A voter asked first **records** the recovery, `recovered[sender] = max(recovered[sender], i)` with `i` the incarnation the sender recovers in, and stores that before it answers.
2. It takes the largest `highest` read, with no holder, as open tenures those that may be held by what the voters read say, each counted once by its newest answer, while the others say nothing, itself among them; it signs none of them. It takes the largest `version`, and per voter the largest `recovered` incarnation, its own included; it stores them, and votes from then on.

Every reply names the sender's incarnation (that of the link it came on) and its `recovered`. A candidate MUST drop a reply from a voter, also one it already counted, whose incarnation is below one that a reply names for that voter in `recovered`. Incarnations of one worker id MUST grow from start to start for this (section 2.5).

**Candidate rules.** A candidate has a rank `r` from the succession order: the workers of the view ranked by section 6.4 with domain `"noxerve hold"` and the hold's name as key, `r = 0` first. Every wait below ends by an event. Every refusal for now names the event that ends it, and the candidate waits for that event. A `held` refusal waits for the release or handover of the member it names to reach the voter, for membership's verdict on that member, or for the voter's own word, and a `named` refusal waits for the voter's word. A message that tells the candidate only what its voters' refusals said already is no such event, and starts no new round.

1. A candidate starts an attempt when its program wants the hold and at least `q` voters are in its reach (section 9.2, reach), counting none proved to lie, whatever its rank. After an attempt that voters refused, it starts the next at its membership's next heartbeat, or when a voter comes back; after one that failed for want of reach, when reach changes. After a grant round that failed and that a voter refused with `named`, the candidate **makes way**: its `pre-vote` waits at each such voter (voter rule 3), and it starts no attempt at the heartbeat or when a voter comes back until one of those voters says more of that `pre-vote`, the link to one closes, one goes out of reach, or it learns moves to another set (section 9.5, "Moves"); it withdraws nothing there meanwhile. Three events start an attempt at once all the same, as each says that voters may grant it now: a `back` that names it holder of an epoch while it does not hold, from a member that does not claim the hold from it, its program asking now (`try`), and a `take-over` without a certificate that says the handover to it failed (`failed` true). A `take-over` without a certificate and with `failed` false says only that no handover comes, and starts nothing (rule 8). **Every release** it sends, of the epoch it asked for, of one it kept, or of one a `back` or a `take-over` names, goes past each voter where its `pre-vote` is to stay and that keeps no epoch of it as new: such a voter counts as one that took the release, which would end that `pre-vote` there (voter rule 7). A voter that refused it `named` stored nothing of that grant, nor keeps an older epoch of it, as it names only while nobody holds there; a voter counted out for a member that cannot release (rule 3) keeps that member's epoch. A release of a newer epoch, which such a voter may keep, as one handed over to the candidate since, goes to it, and ends the `pre-vote` there: the candidate then waits for that voter's word no more. It makes way nowhere if a voter that refused it `named` answered one of its earlier `pre-vote`s during the grant round, or if the link to that voter closed during the grant round: that `pre-vote` is withdrawn or gone with its link, and nothing of it waits there. A candidate that comes to hold by any path, its own grant round, a `take-over`, or a confirm that it takes as the grant it missed, is bound by none of these refusals from then on: what an attempt knew of its voters describes that attempt only, and a grant of it may still be on its way to a voter that refused it, so each release it sends of an epoch it held, or of a newer one, goes to every voter. So does a release of an epoch handed to it by a `take-over` with a valid certificate, until it holds: a voter that voted for that handover keeps the epoch for it, whatever it answered its `pre-vote`. So does a release of an epoch that a voter's answer to its `pre-vote` says the voter keeps for it, `held` naming the candidate itself, until it holds. That is a handover whose `take-over` has not come, and may never come, and any other voter may take it at any moment, also one that refused it `named` before. Such a `take-over` of an epoch it let go of already and never held, as one it asked for itself, it cannot take: it releases that epoch again, past no voter, once the release under way ends. A voter that comes back is in reach from then on, also when it comes back during a release or while the candidate holds, and a voter that answered a round is in reach after it, whatever request of that round found no way to it.
2. An attempt has no deadline. It sends `pre-vote` to every voter, each request once, and again only over the next link when the link that took it closed, even to a voter that answered it: the voter ends the `pre-vote` it keeps with the link that brought it, whenever it learns of the close, and the attempt would count on one that is gone; answers count however late they come. A `pre-vote` refused with `held` or `named` **waits** at the voter (voter rule 7): the voter can still vote, and the candidate sends nothing while nothing changes. In a waiting candidate's current round, a `held` answer that names another member, to a `pre-vote` that the voter answered without a refusal before, voids that answer, as the voter came to hold for another member since (voter rule 7), and is then taken in as any `held` answer, so the `pre-vote` waits there and the member named hears that the candidate is back; one that names the candidate itself voids nothing. What a voter keeps only grows within one incarnation, and a voter that lost its state answers from a newer incarnation, with an older `highest` or none. So the candidate orders a voter's answers by the incarnation it knows the voter answered in (fencing, section 2.5), then by `highest`. Any answer to the round's `pre-vote` that is older by that order than an answer heard from that voter in the round left the voter before that answer, and counts for nothing, whatever it says, and the candidate changes nothing it knows of that voter on it. If the voiding `held` answer's `highest` equals the newest heard from that voter in the round, it may have left the voter before its yes, a refusal while another member held followed by a yes once it was free, and the voter, which names this candidate then, would answer it no more, so the candidate sends that voter the `pre-vote` once more, and the voter answers what holds now. The candidate stays waiting only while at least `q` voters are in its reach; below that, the attempt fails. While a round of the candidate is under way, an attempt, a confirm or a release, it sends no `pre-vote` of another round, such as one that only asks for a voter's key, and it asks for the key once the round ends. A voter keeps one request of each candidate, and a newer pre-vote would take the place of the attempt's, or, reaching a voter before the round's request, as when both go again over a new link, leave that request unkept. A `pre-vote` that only asks for a voter's key has `probe` true, and every other one false: it waits nowhere, as a voter would otherwise name a worker that may not want the hold, and the candidate withdraws it nowhere. A candidate MUST send `withdraw` with its round to every voter at which a pre-vote of it may wait or which may have named it, when an attempt ends, when it gets the hold (to the voters that did not vote for it), and when a `pre-vote` reply without a refusal or with `held` or `named` answers a round that is over, other than a probe's. Voters that answer a `pre-vote` with `held` naming the candidate itself keep an epoch for it from a handover whose `take-over` has not come. When they and the voters that answered without a refusal are `q` together, the candidate sends `grant` with that epoch, the largest `highest` among the `held` answers: those that keep it vote for it again (voter rule 3), and the others grant it or refuse. So voters rank only candidates that can still win, and a successor holds also when its `take-over` is lost: once links stop changing, if a candidate that wants the hold reaches `q` voters, one candidate gets it. With `q` replies without a refusal, the candidate sends `grant` with a new epoch (section 7.5, epochs) to every voter. The attempt fails once fewer than `q` voters have voted in its round or still can, or once one refuses with `behind` and a version above the candidate's own. A voter cannot vote in a round any more once it refused in it, once the candidate's links found no way to it for a request of that round, directly or through another worker (section 9.8), or once it was proved to lie. A report that no way took a request counts for nothing once the voter answered the round, and a voter that came back before it answered is asked once more on such a report, once for each time it came back: the request went before the voter was back. A voter whose link stays open while it does not answer can still vote, so an attempt that needs it waits: such a wait ends with the link, which the reference implementation closes after 30 seconds without a packet (section 4.2), or when the program gives up. A refusal `named` names no holder, and the candidate tells the worker named nothing: it holds nothing to give up, and would take the word for a holder's. When a refusal `held` in a round names a holder for the first time, or with a newer `highest` than any it told that holder of in the round, as when the holder took a handover meanwhile, the candidate SHOULD send `back` to that holder, with its incarnation and the newest epoch that a voter naming that holder keeps (the refusal's `highest`). It sends it again when a `holder` frame of that holder reaches it while the attempt waits (section 9.5), or a link to that member opens, as the first may have found no link, but only if it ranks before that holder: the holder hands the hold only to such a candidate, and one ranked after it has nothing to tell it. It sends it once more in the round when that holder in turn sends it `back` with `claims` true while the attempt waits, again only if it ranks before that holder: the holder may have taken an epoch at the voters since it was first told, and makes way. It sends it once more in the round, once for each such voter, when a voter its `pre-vote` waits at names a holder with an epoch that another voter it waited at named that holder with and has stopped naming it with: the holder let go of that epoch, and the voter that still names it missed the release, or took a handover of that epoch after the release came, and gives nobody the hold until the release reaches it. When its own rank changes while the attempt waits, as the view changes, it sends `back` once more, with its new rank, to each holder named in the round that now ranks after it, unless the last `back` it sent that holder in this round, about the epoch voters keep for it now, ranks before it as well, and no link to the holder closed or opened and the holder did not start anew since, as that `back` may never have been taken: the `back` it sent carries the old one, and such a holder would otherwise never make way, while one that made way on the old one would only make way again at each change of the view. A holder that ranks before it, or has left the view, hears nothing again: it would not make way whatever rank it heard, and the rest of the `back` it heard already; told again, each holder named that has held the epoch would end its attempt and release once more on every change of the view, at every member that waits. None of these `back`s goes to a member that said in the round that no handover comes of the epoch it would name or of a newer one (rule 8), as it would only say the same again, unless that member claimed the hold since; the one sent on the word of a voter that still names that member at an epoch it let go goes all the same, as only a `back` makes the member release that epoch once more. Its `claims` is true if the candidate's program wants the hold until it has it, and false if the program asked for this one attempt only. An attempt that fails after the candidate asked for an epoch MUST release that epoch (rule 7), so that no voter keeps a grant for it. When it sent a `back` with `claims` true, it keeps the epoch instead: the holder hands over the epoch after its own, which is as a rule the one asked for, and a release of it would void the handover at every voter it reaches. It releases it all the same if a candidate ranked before it sent it a `back` with `claims` true: that one has the hold next, and the voters that keep the epoch can then name it. An older epoch that only a `back` named, which a voter may keep for it or for another member it names, is no epoch kept before: the release of the one kept now covers it. A `back` that no way took, as its links say, counts as not sent: the epoch is not kept for that holder's handover, and one kept for it alone is released at once, the attempt that waits ending and asking anew; a link to that holder that opens, or its `holder` frame, makes such a `back` count again. It releases a kept epoch when an attempt fails again, or when its program no longer wants the hold; a `take-over` of it or of a newer epoch makes it its own. A candidate whose program no longer wants the hold gives up an attempt under way the same way, and sends no `back`; if such an attempt wins anyway, it releases the hold at once. A member that does not hold, whose release of an epoch found no way to a voter, sends `unreleased` with that epoch and voter to each member that sent it a `back` with `claims`: the voter keeps the epoch for it and grants the hold to nobody else until a release reaches it. So does a member whose release request finds no way to a voter, before or after `q` voters took the release, and which that voter has not taken when the release ends; it then sends that request again once the voter is back or a link to it opens, as every request lost with its link: the voter may name it, and the members that wait there rank after it and never heard that it held. A candidate whose attempt under way met voters that named that member as holder, and that has no yes of that voter, counts the voter out of reach: with fewer than `q` voters left, the attempt ends as one that stalled (it withdraws, but not at the voters counted out, where its `pre-vote` stays, nor at those where its grant round under way made way, as rule 1 says, and asks again at the heartbeat or when a voter is back; where the grant round made way, it asks again only once one of those voters says more of that `pre-vote`, the link to one closes, one goes out of reach, or it learns moves to another set), so that the voters it waited at can name a member that can win. The voter counts in reach again once the candidate hears from it directly an answer that does not name that member as holder, or names it with a `highest` newer than the epoch of the `unreleased`, which was of that epoch alone, or a link to it opens; never on another member's word. A candidate also counts out of reach in the same way the voters of its attempt that name as holder a member that membership has in its view and out of the candidate's reach (section 9.2, reach), as no `back` tells that member to make way; those voters count in reach again on the same terms, or once a link to that member opens or membership has it in reach again. A `back` that found no way, or a link that closed, counts no voter out by itself: a holder that crashed closes its links at once, and each voter frees the epoch it keeps for it once membership says it is dead (voter rule 7), and answers the `pre-vote` that waits there; a member that membership says is dead is out of reach of nobody in this sense. The report changes no vote and no grant: it only makes a candidate make way.
3. With votes from `q` voters for its epoch and its lifetime, the candidate has the hold, and the votes are its certificate. It SHOULD announce its epoch with the certificate to the other workers.
4. A holder starts a **confirm** round, sending `confirm` with its epoch to every voter, when something happened, and never because time passed:
   - its program asks. With a round under way, whose votes may be older than the question, the next round starts as soon as that one succeeds;
   - its membership tells it that its own lifetime was suspected: the voters may have granted the hold to another meanwhile, and their answers decide;
   - a voter whose vote is not in its certificate comes back, or a link to it opens: the voter takes the confirm as the grant it missed (voter rule 4);
   - a voter of its certificate was proved to lie;
   - fewer than `q` voters are in reach (section 9.2, reach).

   A holder that is refused with `unproven` sends its certificate in the same round. With `q` voters that voted or answered `confirmed`, the round succeeds; if the certificate the holder had has a vote of a voter that was proved to lie, the votes of `q` others, from one confirm round or several, are its certificate from then on. An idle hold costs no message.

   Every request ends in an answer or in an event: the links found no way to the voter, or the link that took the request closed, and then the holder sends it again over the next one. When so many voters can't be asked that the round can't succeed for now, the hold is **unconfirmed** until a round succeeds, and the holder's program SHOULD be told: another worker may have a newer epoch, and only a sink's fence keeps the two apart. A program may pause work that no fence protects. An unconfirmed holder asks the voters it lacks again, also those that refused, when one comes back or a link to one opens, and with each round of its membership (section 9.2).

   The holder MUST stop holding when:
   - more than `n - q` voters refused a confirm round or were proved to lie (`superseded`), where a voter that was not shown the certificate yet has not refused;
   - a voter refuses with `behind` and a version above the holder's own: its state is behind;
   - it learns of an epoch newer than its own, from another holder's certified announcement or from a sink's refusal;
   - membership says that fewer than `q` voters are in reach (section 9.2), counting those that answered the round under way and not those proved to lie. It stops at once, and waits for no request to fail: it is the one cut off, and the voters on the other side may soon grant the hold to another worker. This rule is local and serves liveness and a short overlap; the fences are the guarantee.

   The confirms of a successor are never refused after a handover by more than `n - q` voters, unless the successor's lifetime ended or it let go: the `q` voters whose votes are its certificate stored its epoch before they voted.
5. Replies to other rounds, repeated replies, replies whose signature does not verify, and replies from workers that are not voters or were proved to lie MUST be ignored. So MUST a `pre-vote` or `refused` reply whose refusal is `behind` with a version at or below the candidate's own: it answers a copy of the request sent before the candidate's version rose, and the voter counts as not having answered. A request goes again, with the same round and the candidate's current version, only over the next link after the one that took it closed.
6. A holder that stops MUST release its epoch (rule 7).
7. To release the hold, the holder MUST stop acting first, then send `release` to every voter; with `q` voters that took it, it is done. A voter takes it with `released`, and also when it refuses with `superseded`: it keeps no grant of the epoch for this lifetime. A release has no deadline: it is sent again to the voters that have not taken it, those that answered `recovering` included, until `q` have. It goes again to a voter when a link to it opens; a voter that refused it as `recovering`, as it could not come to vote, answers it unasked once it can (section 7.5). It ends unfinished only when so many voters are out of reach (section 9.2, reach) that fewer than `q` are left, counting those that took it; a handover becomes a plain release by the same rule. To **hand it over** to the lifetime `s`, the holder stops acting and sends `release` naming `s`. The `release` and the `take-over` carry the holder's state version. With votes from `q` voters for the next epoch and `s`, it sends `take-over` with that epoch and the certificate of those votes to `s`, which holds the hold under it at once: no epoch passes between the two holders, and the successor's epoch is larger. A voter that refuses a handover with `no-path` took the release and will not vote for it. A handover has no deadline either: once fewer than `q` voters have voted for it or still can, as in rule 2, or one refuses with `behind` and a version above the holder's own, the holder releases its epoch plainly and sends `take-over` without a certificate, also with the epoch after its own, and `s` starts an attempt at once. After such a plain release any candidate may win the next epoch, also one that ranks after `s`; a candidate that ranks earlier and still wants the hold gets it later, by its own `back` (rule 8). A holder that handed over epoch `E` never releases `E` itself, nor names it as its own: `E` is the successor's. A `release` without a successor has `waits` true while the candidate's program wants the hold until it has it, as after an attempt that failed, and false otherwise, and always with a successor: a voter that takes one with `waits` names the candidate (voter rule 7). A candidate that sent one since its last attempt began, and whose program then wants the hold no more, sends `withdraw` with its newest round to every voter, once idle; an attempt it starts instead takes the place of each such naming with its `pre-vote`.
8. A candidate takes a `take-over` with a certificate only if the certificate is valid for its voter set, names its own lifetime, is newer than every epoch it released, is not older than an epoch it knows, and its own version is not below the `take-over`'s. A candidate that does not take a valid one MUST release that epoch (rule 7), at once if it is idle. A `take-over` whose epoch is not newer than one that the receiver has held itself comes from a holder before that, and arrives late: it does not make the receiver's program want the hold again, and without a certificate the receiver ignores it. A `take-over` has `back` true if the sender handed the hold over because of a `back` of the receiver, and false if the sender's program or its departure did. If the program of the receiver gave up the hold after it had asked for it, and has not asked again since, a `take-over` with `back` true is not wanted any more: the receiver does not ask for the hold, and releases the epoch of a valid certificate at once. The former holder, whose program still wants the hold, then gets it again. A candidate's rank follows the view, also while it holds. A holder that receives a `back` with `claims` true from a candidate ranked before it, both ranked in the holder's current view, whose version is not behind its own SHOULD hand the hold over to that candidate's lifetime; the `rank` of the `back` is the sender's own, and ranks from two views do not compare. A worker keeps the latest `back` of each sender outside its view, and takes it once the view holds the sender. A candidate that receives a `back` with `claims` true while it asks for the hold keeps it as if it held, and once it holds, hands the hold over by the same rule. If it is still reading the voters with `pre-vote`, voters keep for it the `back`'s `token`, and the sender ranks before it, it makes way at once instead, as a holder would: it ends its attempt, releases that epoch, and asks again, so that the voters that keep it can name the better candidate. A candidate that does not hold and has no attempt under way, while its program wants the hold, makes way the same way: it releases that epoch before it asks again, else the better candidate would wait on the voters that keep the epoch, and this one on the voters that name the better one. The epoch may be one it held and released already: a voter that was down then missed the release, and keeps the epoch until it hears it again. Such a voter, or one that took a handover of the epoch after its release came, gives nobody the hold meanwhile: so a candidate whose attempt waits, and hears that a voter keeps for it an epoch that it held or let go already, by a `held` answer that names it or by a `back` from any member whatever its rank, ends the attempt, releases that epoch once more and asks anew; a holder that stops holding answers the claims it kept, as below, and forgets them, and so does a candidate whose program gives up asking with the claims it heard while it asked: handed the hold later, it owes it to no member that may have given up too, and one that still wants it claims again. A member MUST tell each member whose claim it does not take that no handover comes, by a `take-over` without a certificate and with `failed` false, with `back` true and the epoch it let go or that the claim names, not the epoch after it, which a handover that failed names: when it releases the hold without a successor while it keeps claims, to each of them (a handover tells them nothing: the voters that vote for it answer the pre-votes that wait there, naming the successor); when its program gives up asking, to each member whose claim it heard while it asked; when a claim reaches it while it holds nothing and wants nothing, or while its release is under way, unless that release hands the hold to the claimant's lifetime, whose own `take-over`, with or without a certificate, follows. The claimant may keep the next epoch at a voter for a handover it waits for (rule 2), and would keep it for good, the voters there naming nobody else. Told, it releases an epoch it keeps for that member's handover alone, ending an attempt that reads the voters, and asks anew. Otherwise the word changes nothing, as no voter voted to hand the epoch to the claimant, and an attempt under way waits at the voters that keep that epoch for the sender until the sender's release reaches them, the event their refusals named; the attempt tells the sender of that epoch no more (rule 2). A handover round that gathers no quorum ends with a `take-over` without a certificate and with `failed` true, of the epoch after the sender's, and the receiver asks, ending an attempt under way, as the voters that voted for the handover answered the `pre-vote` that waited there. A candidate that keeps an epoch for the handover of one member only, and hears that member claim the hold itself, keeps it for nothing: that member holds nothing to hand over, whatever their ranks in the candidate's view. It releases the epoch, ending an attempt that reads the voters. And a candidate whose attempt reads the voters makes way, as for a claimant ranked before it, for a claimant that a voter where its `pre-vote` waits names in its place, whatever their ranks in its view, both when that refusal `named` came before the claim and when it comes after: the voters' order decides whom they name, views may disagree with it, and two candidates that each wait on the other would wait for good. A holder keeps the hold when `claims` is false: an attempt that was refused has ended for its program, and moves no hold. A candidate that does not have the hold and receives `back` SHOULD ask for the hold at once if its program wants it, keeping the `token` of the `back` as rule 2 keeps an epoch; otherwise it SHOULD release the last epoch it asked for, at least that `token`, so that no voter keeps it for a lifetime that no longer holds. While an attempt is reading the voters with `pre-vote`, a candidate takes a valid `take-over` only once more than `n - q` voters answered and none showed a newer epoch; otherwise it releases that epoch.

```mermaid
sequenceDiagram
    participant A as holder A, epoch 5
    participant V as voters
    participant B as successor B
    A->>V: release (5, 0), successor B
    V-->>A: vote: epoch (6, 0) to B, from each voter
    A->>B: take-over (6, 0), certificate of q votes
    Note over B: holds (6, 0) at once
```

**Why each epoch has one holder.** A voter votes for an epoch only if it is newer than every epoch it has granted, and stores it before it answers; a handover's epoch is the next one after the epoch of record, so it too is newer. Two holders of one epoch would each have `q` votes for it, and any two sets of `q` voters share a voter, which would have voted for the same epoch twice. Epochs grow from holder to holder for the same reason: a candidate that starts an attempt after an epoch was granted reads `highest` from `q` voters, one of which granted that epoch, and asks for a newer one. Neither argument needs a clock, a bound on message delay or a correct verdict. A wrong verdict can only let a newer epoch begin while an older holder still acts; the sink's fence refuses the older holder's effects, and its refusal makes that holder stop. A voter that breaks the rules can break the argument only by signing two votes for one epoch, which is a proof against it. An honest one never does, since a `confirm` of an open tenure gets a vote only from a voter whose stored state shows that it voted for nobody else in that epoch.

**Why a holder keeps its epoch.** An open tenure ends only on evidence, never by a newer epoch alone. The evidence is its holder's release, a later epoch proven by a quorum's certificate, the end of its holder's start, or a word from the voters that no quorum may have granted it. While a holder lives and nobody suspects it, no newer epoch is granted, also as its voters move or lose their state, since a majority voted for its epoch, and of each such voter that moves or forgets, what it passes on or reads from the others says that the epoch may be held. A contender is refused with `held`, for each such tenure in turn, and sends its `back` to the lifetime named. One that holds the epoch hands it over or keeps it, and one that does not releases it, so a contender gets past every open tenure that nobody holds.

**Why the naming may move.** A voter grants only the worker it names while it names one, unless the asker ranks before it (voter rule 3), and holders come from grants alone. A voter grants each epoch once and keeps `highest`, so two quorums that granted one epoch share a voter that granted it twice, which a voter that keeps its rules never does: at most one holder per epoch, whoever was named. A naming that moves leaves a **lost yes**: the worker named before may count the yes it had, unaware that the voter names another now. Its grant there is refused with `named`, and if the attempt fails it makes way (candidate rule 1): it releases the epoch it asked for where a voter may keep it, its `pre-vote` waits at that voter, and it asks again only once the voter says more of it. The better worker is never refused for it: each voter it has a yes of names it, and grants it alone. So a lost yes costs the worse worker one attempt, and the better one nothing, and two workers cannot take turns at failing each other. No stall comes of it either: the worse worker waits at a voter that keeps its `pre-vote` and answers it once it names it, a holder comes there, or the link closes (the paragraph after).

**Attempts per event.** What these rules prove is an account of where attempts come from, and not a bound on them. A candidate starts an attempt on an event of its own: its program asks, membership's heartbeat after an attempt that voters refused, a voter back, a change of reach, a link that opens or closes, a change of rank. It starts one with no event of its own in five cases, each in answer to a message: a voter's word to a `pre-vote` that made way changes (rule 1); its grant round fails, and it asks again at once and releases the epoch it asked for (rule 2); a voter answers, or a `back` of another candidate says, that a voter keeps for it an epoch that it held or let go, and it ends the attempt, releases that epoch once more and asks anew (rule 8); a `back` makes it make way, or names it as holder while it is idle and wants the hold, and it asks at once (rule 8); a `take-over` without a certificate says that the handover to it failed, or a valid one ends the attempt that reads (rule 8). A `take-over` that says only that no handover comes is not among them. It says that the sender lets go of the epoch that voters keep for it, which the voters' refusals named already as the event to wait for, and the `pre-vote` waits at those voters until the release reaches them. Asking anew on it, a candidate would hear the voters name the sender again, tell it again with a `back`, and get the same `take-over` back, for as long as the release is late, and a run of the hold model once did so without end, within one round (`asks-again-on-no-handover`). Nor does the candidate tell that sender of that epoch again in the attempt. A round of a candidate sends a worker that voters named to it a `back` for each epoch they name it with, and once more if that worker claims the hold too; other `back`s go out on events: an announcement, a link that opens, a change of rank (rule 8). A make-way changes no word to a worse-ranked waiter: its release, with `waits`, names its sender again where it is taken, unless a better-ranked worker waits there, which is named instead and can win. So the attempts of a candidate are at most its own events, the words of voters to it, and the messages of the other candidates' rounds that name it; and the rounds of those candidates are counted the same way. That is a recursion, not a bound: from the rules alone, no bound polynomial in `c` on the attempts of one event follows. One candidate can start several attempts in one event: in a run of the waits model, a candidate whose grant failed at the holder's voters, and that then heard a `back` sent before a voter took its release, started five after the last event. What is checked, at `c = 3` and in every run of the waits model, is that a run of `e` events sends at most `(e + 1) × c × a` messages, with `a` the messages of one attempt: a `pre-vote` round, a grant round and a release round, one `back` to each other candidate and one `take-over` (`the messages stay within the bound`). With `n` voters, `l` of them live, that is `a = 4n + 4l + c`: `2n + 2l` for the `pre-vote` round, with a second answer of each live voter and a `withdraw` to each voter, `n + l` each for the grant and the release rounds, `c − 1` `back`s and one `take-over`; 27 with 3 voters, all live, and 3 candidates. The hold model checks the same allowance round by round, with faults, handovers, changes of wish and views that disagree: a round handles at most `(1 + e) × c × a` messages, with `e` its events, each action of the model but a delivery (a candidate's round, a fault, a change of wish or of view, a handover, a write), and calm one more for each candidate and voter that it brings back in reach (`the_messages_of_a_round_stay_within_the_allowance`, `a = 26` with 3 voters and 2 candidates). Every world of the hold model, with up to four faults, checks a looser bound, which held in every run explored, that no round handles more than `(1 + E) × c × a` messages, with `E` every event of the run so far. A round without end breaks it, and shows as a counterexample instead of a search that never ends. It cannot see a livelock that spans rounds, which the `leads_to` properties of the model cover after calm. The bound round by round does not hold with four faults, as a crash, a lost request and a late one can leave a round with more than its own events' share of a recovery that is finite all the same. A candidate that asks again at once after a refused attempt, not on an event, breaks it within one round (`retries-a-refused-attempt-at-once`). The attempts are measured, not checked against a bound: in the waits model, the candidates have started at most `c` attempts per event in all, counting as events each voter that learns of a crash, each hold, link fault, heartbeat and change of ranks; counted once per crash instead, runs of the model exceed that. No law of attempts is claimed. A rule that ends the give-way on both sides, by which a candidate that a worse-ranked holder stops keeps the yes votes of its round so that only the worse-ranked side makes way, was tried and rejected: where membership has the two apart, the worse-ranked one keeps an epoch at one voter for the better one's claim while it waits at a voter that names the better one, and the better one waits at the first, so that neither ever holds. Without the `waits` flag, one failed attempt frees each voter it reached, which names the next worse-ranked waiter, whose attempt fails on the better one's new `pre-vote` in turn: the attempts of one event could double with each candidate.

**A worker never waits for nothing.** If a candidate believes that its `pre-vote` of a round waits at a voter, then the voter keeps that `pre-vote`, open or named, or the last answer the voter gave it was no refusal with `held` naming another worker, or the candidate is yet to hear that the link closed, or a copy of that `pre-vote` is on its way to the voter over the next link: an answer given over a link that closed may come after the candidate sent the request again, as a relayed one can. A voter that dropped a waiting `pre-vote` any other way would leave its candidate waiting there for good, where the quorum may need that voter: so the rules above keep a `pre-vote` that a late grant of an older attempt, the close of another link, or a better-ranked worker named in its candidate's place would otherwise end unanswered, and answer one that it may not name for its version alone.

**A better waiter hears of the holder.** A voter's **word** to a candidate is the last answer it sent to the `pre-vote` it keeps of that candidate. Whenever a worker holds at a voter, each waiter there that ranks before the holder has as the voter's word a refusal `held` naming the holder, or the voter is yet to take in the close of that waiter's link. The voter tells it so as it grants (voter rule 7): once for each holder and epoch, and once more for a holder it took for dead that is alive again. Told nothing, the waiter could wait there for good, while the holder keeps an epoch for a handover that the waiter's claim would end (step 1 below).

**When a holder comes.** A hold that a candidate wants gets a holder if, from some moment on, the links stay as they are and some candidate `C` and some `q` voters `Q` exist such that `C` reaches every voter in `Q`, and every member that a voter in `Q` keeps an epoch for reaches that voter or is dead in membership's view. One worker reaches another over a direct link, or through one or two relays along links that `via` records list (section 9.8): the last link is one that the receiver lists, a middle one is listed by either of its ends, and the first is the sender's own. These are the paths the relay order is sure to try. The protocol keeps the second half of the condition for the epochs it grants: a grant reaches its voter, and so does its candidate's release; a voter votes for the successor of a handover only if it sees a path from it (voter rule 5). A contender links directly to each of its voters (section 9.8, "Links to a hold's voters"), so that the voter finds that path; a handover falls back to a plain release only where no direct link can open and no listed path leads to the voter.

The claim assumes, from that moment on: that membership's verdicts are right in the end, so that a dead worker is declared dead and a live one is not suspected for good, and that its reach is what the links allow; that a frame on a link that stays open arrives, and a lost one closes its link; that every voter in `Q` has its stored state; that the candidates go on wanting the hold; and that a candidate's state version catches up with the voters', so that a `pre-vote` refused `behind` passes the check when it asks again. The argument, in four steps:

1. Every voter in `Q` comes to be free or to hold for a live holder. An epoch it keeps is for a member that reaches it, whose release or take-over reaches it, or for a dead one, whose lifetime is over at the voter once membership says so. An epoch that a member keeps for a handover it claimed (candidate rule 2), while it waits elsewhere, ends too, by rule and not by chance: when the keeper comes to hold at a voter, the voter tells each waiter there that ranks before it (voter rule 7). A waiter that reaches the keeper claims the hold, and the keeper releases the epoch for that better-ranked claim (candidate rule 2). A waiter whose membership has the keeper out of its reach counts that voter out of reach and withdraws once too few voters are left (candidate rule 2); if every waiter that ranks before the keeper does so, the voters they leave name the keeper, which then gets the hold itself. This step needs membership's reach to be what the links allow, as assumed below: a closed link alone counts no voter out.
2. Let `B` be the best-ranked candidate that reaches `q` voters; `C` is one, so `B` exists. A candidate that ranks before `B` reaches fewer than `q`, and waits nowhere: candidate rule 2 withdraws it as soon as membership's reach says so. So at every free voter that `B` reaches, the naming moves only to better-ranked workers, of which none stays, and settles on `B` after at most as many moves as there are candidates.
3. `B`'s `pre-vote` waits at each voter it reaches until that voter names it: no voter drops it unanswered (the paragraph before), and an answer `behind` makes `B` ask again under a version that passes the check.
4. Named by `q` voters, `B` asks for the grant, and each of them grants `B` alone while it names it (voter rule 3); so `B` is granted, or a worker that ranks before it is, and either way the hold has a holder.

Where no candidate and quorum meet the condition, the hold may stay without a holder for as long as the links stay so; each candidate then waits, as one whose attempts stalled, and asks again when a voter is back, a link opens or membership's heartbeat comes.

**Sink fence.** A receiver of a holder's effects keeps the newest epoch it has seen and the ids of the effects it has taken. It MUST refuse an effect whose epoch is older than the newest, and an effect whose id it has taken; otherwise it takes the effect and keeps its epoch if newer. A new holder SHOULD first **raise** the fence of each sink it will read or write to its epoch, which refuses older epochs from then on without taking an effect, and only then read: what it reads then comes after every effect of an older epoch the sink will ever take. A refusal SHOULD name the newest epoch, which the former holder takes in (candidate rule 4). Effect ids SHOULD be derived from the request an effect answers, so that a new holder redoing unanswered work produces the same ids.

A fence takes an effect id once, for good, whatever the epoch that comes with it. A new holder that redoes work its predecessor left unanswered, under the same ids, is refused with `duplicate` for every effect the predecessor's request took, and MUST take that refusal as done: the effect happened once, under the older epoch, and the fence keeps no outcome to answer with. This is the rule for effects that must happen at most once, such as a charge or a message to a device. Some sinks are instead a **ledger** that keeps, per id, the epoch and the outcome it took, and lets a newer epoch replace an entry an older one left (a redo then takes effect again, under the new epoch), or answers the redo with the outcome kept. A ledger fits effects whose newest version must win, such as setting a record's current value, or whose outcome the new holder needs. The fences of this section are not ledgers; a sink that needs one keeps it itself, under the same epoch order.

A sink that can check signatures **pins** the voters of the instance, by their public keys, and the instance's bytes, and takes an epoch, with an effect or a raise, only with a certificate valid for that set and naming that epoch. Such a sink cannot be fenced by an epoch nobody granted. When it is shown a second valid certificate for an epoch it took, naming another holder, it refuses it, and the two certificates are a proof against every voter in both. A sink that cannot check signatures fences by the epoch alone, and trusts whoever can send to it not to invent an epoch.

### 7.6 Logs (version 0, provisional)

A **log** is one append-only log per writer, replicated without coordination.

**Entries.** An entry is `(writer, seq, counter, payload)`: the writer's worker id, a sequence number starting at 1, the writer's Lamport counter (an unsigned 64-bit integer) and opaque bytes. A writer appends only to its own log, with `seq` one more than the largest it has used and a counter larger than every counter it has issued or received. No wall clock enters an entry. A writer MUST NOT use a sequence number twice.

**Marks.** A replica's **high-water mark** for a writer is the largest `m` such that it holds every entry `1..=m` of that writer, or 0. Its **digest** is the list of its non-zero marks, one per writer.

**Messages.** Between any two replicas:

| Message | Fields | Answer |
|---|---|---|
| `delta` | entries | `pull` if a gap remains in a writer's log that the delta touched |
| `pull` | ranges `(writer, from, to)`, inclusive | `delta` with the entries held in the ranges, if any |
| `digest` | marks | `repair` with the entries above the asker's marks and the answerer's marks, unless the marks are equal and no such entry is held |
| `repair` | entries, marks | `delta` with the entries above the answerer's marks, if any |

A `pull` names, for each such writer, the first gap: from `mark + 1` to one less than the smallest sequence number held above the mark.

**Merging.** A replica stores each entry it receives, unless it already holds the same `(writer, seq)`. Of two different entries at the same position, it keeps the one with the larger `(counter, payload)`, payloads compared as byte strings. On every entry it receives, its clock takes in the entry's counter: it becomes the larger of the two. Entries with `seq = 0` MUST be ignored.

**Fold.** Readers fold, for each writer, the entries `1..=mark`, sorted by `(counter, writer, seq)`, smallest first. Replicas with the same digest MUST produce the same sequence.

**Compaction.** A replica MAY replace the entries at or below a **cut** with a **snapshot**. Keys `(counter, writer, seq)` are ordered as in the fold. A cut is `(token, key, marks, hash)`: the epoch (section 7.5) of the holder of the log's hold, a key, per writer the largest `seq` the snapshot holds (writers with none left out), and the BLAKE3 hash of the snapshot's state. The snapshot holds exactly the entries whose key is at most the cut's key. Its state is the result of a fold function, supplied by the service and the same on every replica, applied in fold order to those entries, starting from the empty byte string; for a later cut, it starts from the previous snapshot's state and takes the entries between the two cuts. A snapshot is `(cut, state)`. A replica's high-water mark for a writer counts the entries in its snapshot.

Compaction adds these messages:

| Message | Fields | Answer |
|---|---|---|
| `query` | token | `ack`, unless the replica has seen a newer token in a `query` or a `cut` |
| `ack` | token, marks, appended, floor | none |
| `cut` | token, key, marks, hash | `fetch` if the replica cannot apply the cut |
| `fetch` | marks, cut key (optional) | `install` |
| `install` | snapshot, entries | none |

`appended` is the largest `seq` the replica appended itself; `floor` is the largest counter its clock has issued or received. A digest also carries the key of the sender's cut, if any, and a `repair` carries the answerer's cut if it is newer than the asker's.

The holder chooses a cut only with an `ack` under its token from every replica of the set. For each writer `w` that appears in the acks or in the holder's log, and each replica, let `A` be the smallest of the acked marks for `w`. The bound of `w` is `(floor, M, M)` from `w`'s own ack if `w` is a replica and that ack's `appended <= A`; otherwise it is `(t, M, M)`, where `t` is the counter of `w`'s entry `A`, and there is no cut if `A = 0` or the holder does not hold that entry. `M` is `2^64 - 1`. There is no cut either if the holder's own mark for some writer is below `A`. The cut's key is the smallest bound, and MUST be larger than the key of the holder's current cut. Its marks are, per writer, the largest `seq` whose key is at most the cut's key. The holder applies the cut to its own log and sends `cut` to the other replicas.

A replica MUST ignore a `cut` whose token is older than the newest token it has seen, or whose key is not larger than its own cut's. Otherwise it applies the cut if it holds every entry `1..=marks[w]` of every writer, the entries it holds up to those marks have keys at or below the cut's key, the next entry it holds of each writer has a larger key, and folding the entries gives the cut's hash. Otherwise it MUST NOT change its log, and answers `fetch`. A replica that receives `install` MUST check the snapshot's state against the cut's hash, and installs a snapshot whose cut is newer than its own: it drops the entries up to the cut's marks, and raises its marks to at least them.

Once a replica has a cut, it MUST ignore every entry with `seq <= marks[writer]`, and every entry whose key is at or below the cut's key. On applying or installing a cut, its clock MUST take in the cut's counter. A writer MUST NOT append an entry whose key is at or below its cut's key. A replica answers a `digest` with `install` (its snapshot and the entries above the asker's marks), instead of `repair`, if the asker's mark for some writer is below the cut's; it does the same for the answerer's marks in a `repair`. A `pull` is answered only with entries held, never from a snapshot.

### 7.7 Blobs (version 0, provisional)

This section is provisional, like sections 7.5 and 7.6: it fixes the fields of the messages and the rules for handling them, but not their encoding.

**Chunks and chunk lists.** A blob is a byte string of `size` bytes, cut into chunks of `chunk_size` bytes, the last of which may be shorter; `1 <= chunk_size <= 2^20`, and writers SHOULD use `2^20` (1 MiB). An empty blob has no chunks. A chunk's hash is its BLAKE3 hash. The chunk list (the field `manifest` on the wire) is these bytes:

```text
size        8 bytes, unsigned, little-endian
chunk_size  4 bytes, unsigned, little-endian
hashes      ceil(size / chunk_size) chunk hashes of 32 bytes, in order
```

A chunk list with a `chunk_size` outside the range, or another number of hashes, MUST be refused. The **blob id** is the BLAKE3 hash, in key-derivation mode with the context `"noxerve 2026 blob manifest"`, of the chunk list's bytes.

**Items.** A replica stores **items** by hash: a chunk list under its blob's id, a chunk under its own hash. Before it stores an item it asked for under a hash, it MUST check it: a chunk list must be valid and its blob id must be that hash; a chunk's hash must be that hash. An item that fails the check MUST be dropped.

**Messages.**

| Message | Fields | Answer |
|---|---|---|
| `pin` | blob id, chunk list (optional), pinner, pin number, sources | `pinned` or `unpinned`; none if the chunk list's blob id is not the blob id given |
| `unpin` | blob id, pinner, pin number | `unpinned` or `pinned` |
| `pinned` | blob id, pinner, pin number | none |
| `unpinned` | blob id, pinner, pin number | none |
| `get` | hash | the item as `item` pieces if the replica stores an item under the hash and can send it, else `missing` |
| `item` | hash, offset, size, bytes: one piece of the item | none |
| `missing` | hash, sources: the workers that may have the item | none |

A pinner (the field `holder` on the wire) is an opaque byte string, naming whatever references the blob on the worker that pins: two workers that pin under one name are two pinners. A **pin number** is the pair (incarnation, count) of the worker that pins: its incarnation (section 2.5), and a count that rises with every new pin within it. A number **covers** another if both have one incarnation and its count is at least the other's; numbers of two incarnations have no order. Sources is a list of workers, normally the blob's replica set, chosen by placement (section 6) with the blob id as the key, and its writer. `pin` and `unpin` are idempotent; a pinner resends them until it gets the answer for its number.

**Pins.** A replica keeps, per blob, its set of pinners, each with the number of its pin, and its sources. Two workers may have more than one link, so a message about a pin can overtake another, and the number says which pin a message is about. A `pin` takes effect unless the replica holds a pin of the pinner whose number covers it, or ended one whose number covers it within the last grace period. An `unpin` ends the pinner's pin if its number covers the pin's, and no other. Either way the replica answers with what it holds for the pinner afterwards: `pinned` with the number of the pin it holds, or `unpinned` with the number it was asked about. A blob with at least one pinner is **pinned**. A replica fetches the chunk list of a pinned blob, if it lacks it, then every chunk of it that it lacks, from the blob's sources other than itself. When the last pinner unpins a blob, the replica starts counting the ticks of its store. After a grace period with no pinner, it MAY remove the blob, and the items no blob it still keeps uses. A replica MUST NOT remove a pinned blob, or an item that a pinned blob uses.

**Fetching.** A replica asks for an item with `get`, from one source at a time, and SHOULD limit its requests in flight, in all and per source. A request ends with the item, with `missing`, with an answer that fails its check, or when the source is lost: the request cannot be sent to it, or membership declares it dead or gone (section 9.2). A request whose link closes before its answer came, or whose source membership begins to suspect, is asked again, of the source that is best then: one not yet asked for the item if there is one, otherwise possibly the same source, over another link. A suspicion alone MUST NOT end a request: the source may refute it. Each `get` carries a `request` number, at least 1 and unique among the asker's requests; the `item` pieces and the `missing` that answer it carry the number back. An answer ends a request, or counts against its source, only if it carries the number of the request out to that source for that item; an item that matches its hash is taken whichever request it answers. A replica keeps the pieces of one answer apart from those of another, so the answers of two requests to one source for one item may interleave. A request MUST NOT end on time alone: a source that can be reached answers. A request also counts as a failure of its source once the source has answered several requests sent after it, and the item MAY then be asked of another source. That source MUST NOT count as having answered for the item: it may serve requests in parallel, and its answer may still come. A replica SHOULD back off from a source after a failure, doubling the back-off with every failure in a row, and SHOULD prefer sources it has not yet asked for the item, then those with fewer failures in a row. After `missing`, or an item that fails its check, it SHOULD NOT ask that source for that item again for a while. A replica answers `get` from what it stores, whether or not it pins the blob. Before it sends an item, it SHOULD check it against its hash, and it MUST NOT send one that fails: it drops it, answers `missing` and fetches the item again if a blob it pins uses it.

**Missing.** A worker that answers `missing` names in `sources` the workers that may have the item: the pinners, then the sources, of the blobs it keeps that use the item, other than itself and the workers outside its view, at most 16. The bound keeps an answer small and what it adds to the asker's sources bounded: a replica's sources for a blob are the blob's replica set and its writer (section 9.5, rule 1), so 16 names all of them for a replica set of up to 15 workers, and of a larger set the workers named name the others. A receiver MUST first drop the names outside its own view, then keep the first 16 of the rest, and adds those to the sources of the blobs it pulls that use the item. A member that declares no `blob` object of the frame's name MUST answer a `get` with `missing` for its hash and the `get`'s `request`, a `pin` with `missing` for its blob id and `request` 0, naming no source, and an `unpin` with `unpinned`, so that no request, write or unpin waits for it.

**Unavailable.** A worker asks each source for an item at most once until every source it knows for the item has failed it: answered the request for it with `missing`, sent it failing its check, or could not be sent the request. The item is then **unavailable**. Only what a source answered after a read began to wait for the item counts for that read: a read asks each source again as it begins to wait. A failure counts for every read that began to wait before it, so a read that begins later MUST NOT undo what one before it waits for. A source the worker backs off from has not failed the item: the read waits until it is asked. A member that membership declared dead or gone is no source. A read (section 9.5) that waits for an unavailable item fails with `not-found`. The sources are finite and a read needs one failure of each after it began, so a read ends on answers alone, however many reads begin after it, also when replicas that lack the item name each other. A worker MAY ask the sources again later, at the pace of its back-offs, to pull a blob it pins.

**Pieces.** An item is sent as `item` messages of at most 65536 bytes each, in order and on one link: the first has offset 0, each next one starts where the one before ended, and every one carries the item's whole `size`. A receiver takes the pieces of an item only from the source it asked for it, and only up to a size of 16 MiB; it puts them together, checks the whole item as above, and takes an answer whose pieces do not continue where they left off, or whose size is above 16 MiB, as an item that fails its check.

The reference implementation counts a request as failed after 4 answers to later requests, and uses back-offs from 2 to 256 ticks of 100 ms (200 ms to 25.6 s), asks a source that lacked an item again after 16 other items arrived, the view changed, or 50 ticks (5 s) passed, 16 requests in flight and 4 per source, and a grace period of 10 minutes.

### 7.8 Epochs (version 0, provisional)

An **epoch counter** is a monotone counter kept by a replica set with read quorum `r` and write quorum `w`, `r + w > n` and `2w > n` (section 7.4); NoXerve uses majorities. Its values are **epochs** `(number, maker, incarnation, op)`: four unsigned 64-bit integers, ordered lexicographically, where `maker` is the worker id of the worker that made the epoch, `incarnation` that worker's incarnation (section 2.5) and `op` the number of the operation that made it, unique within the incarnation. The zero epoch `(0, 0, 0, 0)` is the value of a counter never incremented. The numbers grow, but not always by one: nothing may rely on an epoch one above another. An epoch fences: a sink that has taken an epoch refuses every smaller one, with no clock.

Every change of the counter's value is a round of single-value Paxos whose ballot is an epoch: a round prepares its ballot on a read quorum, then stores a value under it on a write quorum. A ballot names its operation, and the ballots of one operation grow, so no two rounds ever share one, as long as every start of a worker has an incarnation of its own. So a `prepare` that arrives twice asks for the same round, and a replica promises it again, also after it accepted under that ballot, and after a restart. The **value** of the counter is the epoch accepted under the largest ballot.

**Replica state.** A replica keeps `epoch`, the epoch it accepted last; `accepted`, the ballot it accepted `epoch` under; `adopted`, true when it took `epoch` and `accepted` from other replicas in a recovery (below) and has not accepted an epoch since; `promised`, the largest ballot it promised, never below `accepted`; and `recovered`, for each replica that recovered from it, the latest incarnation it recovered in. All start empty, at zero or false. A replica MUST store a change to them on stable storage before the reply that follows from it leaves. Beside them it keeps, in memory only, `claim`: what the round it promised last claims (below), or none.

**Requests.** Each carries an `id` as register requests do (section 9.5): the sender's incarnation, an operation number unique within it, and an attempt.

| Request | Fields | Answer |
|---|---|---|
| `query` | `id` | `query` with `epoch`, `accepted`, `adopted`, `promised` and `claim` |
| `recover` | `id`, whose incarnation is the recovering replica's | the replica first sets `recovered[sender]` to at least that incarnation, then answers as `query` |
| `prepare` | `id`, `ballot`, `since`, `bids` | if `ballot` is below `promised`: `rejected` with `promised` and `claim`; otherwise sets `promised = ballot`, sets `claim` to the request's `since` and `bids` if `bids > 1` and to none if not, and answers `promise` with `epoch`, `accepted` and `adopted` |
| `store` | `id`, `epoch`, `ballot` | if `ballot` is below `promised`: `rejected` with `promised` and `claim`; otherwise sets `claim` to none if `ballot` is above `promised`, sets `promised` and `accepted` to `ballot`, `epoch` to the request's `epoch` and `adopted` to false, and answers `stored` |

Every reply carries the request's `id`, the replica's incarnation and its `recovered` list. A replica that lost its state answers every request with `recovering` until it has recovered (below).

**Operations.** A client counts at most one answer per replica in each phase, and drops an answer from a replica whose incarnation is below one that a reply of the same operation names for that replica in `recovered`: the state behind that answer may be lost. Answers `recovering` count as none.

In each phase below, `f` is the `epoch` of the answer with the largest `accepted`, and `a` that `accepted`. A write quorum **reported** `a` when a write quorum of answers carry `accepted = a` with `adopted` false: an epoch a replica adopted shows a value that some replica accepted, but this replica did not accept it. Before it lost its state, it may have promised a larger ballot that it had accepted nothing, and the round of that ballot may go on to store another value from the promises it got; counting the adopted epoch would let a read return an epoch that never was the value.

- **Read**: `query` a read quorum. If a write quorum reported `a`, return `f`; otherwise `store` `f` under ballot `a` on a write quorum, then return `f`. If that store is `rejected`, the read goes on as a round: `prepare` a ballot above everything seen, then `store` the `f` of the promises under it unless a write quorum reported its `a`, and return it.
- **Increment**: `query` a read quorum; let `n` be the largest `number` among the `accepted` and `promised` reported. `prepare` the ballot `e = (n + 1, me, my incarnation, op)` on a read quorum, then `store` `e` under `e` on a write quorum, and return `e`. A store under a ballot that no read quorum promised could pass a round of a smaller ballot that runs at the same time, so an increment always prepares.
- **Compare-and-set** from `expected`: `prepare` a ballot `b` above everything seen (at first `expected` with the number raised by one, and the client's own `maker`, `incarnation` and `op`) on a read quorum. If `f = expected`, `store` `b` under `b` on a write quorum and return **swapped** `b`. If `f` is an epoch the operation stored as its own in an earlier round, it took: write it back under `b` unless a write quorum reported it, and return **swapped** `f`. Otherwise, if the operation stored no epoch of its own yet, write `f` back under `b` unless a write quorum reported it, and return **mismatch** `f`; if it did, return **conflict**: it may or may not take effect, also later.

An increment whose promises show an epoch it stored as its own in an earlier round returns that epoch, after writing it back under its ballot unless a write quorum reported it. A phase that gets `rejected` starts the operation over, in a new attempt, as a round with a ballot above everything it has seen, unless another operation goes first. A worker may run any number of operations of a counter at once, as long as their operation numbers differ.

**Who goes first.** Rounds that reject each other could do so without end, and an operation of a slow worker could be passed without end. So the operation that contends for longer goes first, in an order that every worker computes alike:

1. An operation counts the rounds it has started, `bids`, and keeps `since`, the largest `number` it saw when it began: in the answers to its `query`, or, for a compare-and-set, in the first `rejected` that its first `prepare` gets. Its prepares carry both. Until then, the `since` of a compare-and-set is the `number` of `expected`.
2. From its second round on, an operation **claims** the counter. Its claim has the ballot of its last round, `since` and `bids`; in an answer, the ballot is the `promised` that the claim comes with. Claims are ordered by `since`, then by the ballot's `maker`, `incarnation` and `op`, and the smaller goes first. Since numbers only grow, only finitely many operations go before any one. A claim with `since + bids²` above the `number` of its ballot is false, by rule 4, and MUST be ignored. A false claim that passes this check has `bids` of at most the square root of that `number`, which bounds the wait of rule 3.
3. An increment before its first round, and any operation whose phase gets `rejected`, waits if an answer names a claim that goes before its own. It sends `query` to the replicas once at first and then once per tick of its client's loop. When a read quorum has answered, it turns to the claim that goes first among those named and the one it waited for, leaving out those that are done: a claim is done once a write quorum of answers have `accepted` at or above its ballot, with `adopted` false. If none is left that goes before its own, it starts its round. It also stops waiting for a claim after `3 + (bids - 2)` ticks spent on that claim's ballot, with the claim's `bids`, so that a worker that stopped holds nobody up for good, while one that is slow is waited for longer each time it claims. It then turns to the next claim in the same answers, if one is left that goes before its own.
4. The `k`-th round of an operation takes a `number` that is `k²` above the largest one it has seen: 1 above in its first round, as given above. So an operation whose messages are slow still gets above the rounds that start meanwhile.
5. An operation that has started more than one round and ends without a store of its own, since a write quorum already reported the epoch it returns, still sends the `store` of that epoch under its ballot, and waits for no answer. Its claim is then done too.

What a replica promises and accepts does not depend on claims: they decide when an operation starts a round, and no law but the last below needs them. An operation that nobody contends with claims nothing: an increment sends `query`, `prepare` and `store`, and nothing more. The counter relies on its proposers keeping these rules, for ballots and claims alike.

**Recovery.** A replica that restarts with its stored state goes on at once. A replica that lost its state takes a new incarnation and answers `recovering` until it has sent `recover` to the other replicas and received `query` answers from `n + 1 - min(r, w)` of them, other than replicas that answered `recovering`; with majorities, that is a majority of the whole set. It then takes the `epoch` and `accepted` of the answer with the largest `accepted`, the largest `promised` and, per replica, the largest `recovered` incarnation among the answers, sets `adopted` to true unless `accepted` is zero, stores them, and answers again.

**Laws.** With fewer than `min(r, w)` replicas without their state at once:

1. a replica's `accepted` and `promised` never decrease, restarts included, and neither does the counter's value;
2. no two completed increments return the same epoch;
3. an increment that completes before another starts returns a smaller epoch, with a smaller number;
4. a read that starts after an increment completed returns that epoch or a larger one;
5. only a side of a partition that holds a quorum completes an increment or a read;
6. a replica that lost its state answers nothing but `recovering` until it holds every epoch completed before its recovery started;
7. while a quorum answers and no message is delayed for ever, every operation completes, also when others never stop starting new ones.

The vectors in `spec/vectors/epoch.json` give the order of epochs and a replica's answers. Section 9.5 gives the encoding of the messages, and how registers use one counter per key.

## 8. Packages

A service ships as one **package** file named `<id>-<version>.nox`, where `<id>` and `<version>` are the manifest's `service.id` and `service.version`.

### 8.1 Layout

A package is a tar archive compressed with Zstandard (RFC 8878). It contains:

| Path | Content |
|---|---|
| `manifest.toml` | the manifest (section 8.4), REQUIRED |
| the component path | the WebAssembly component, at `service.component` (default `service.wasm`), REQUIRED |
| `assets/...` | every regular file under the source's `assets/` folder, recursively, OPTIONAL |

### 8.2 The tar stream

Packing MUST produce the following tar stream, so that the same inputs give the same bytes:

1. **Entries.** One entry per file and nothing else: no directory, link or device entries. Paths are relative, use `/` as the separator and are UTF-8. Entries are sorted by path, compared bytewise; a path appears once.
2. **Header.** Each entry has one 512-byte header block in the GNU format:

   | Offset | Size | Field | Value |
   |---|---|---|---|
   | 0 | 100 | name | the path, NUL-padded |
   | 100 | 8 | mode | `"0000644"` NUL |
   | 108 | 8 | uid | `"0000000"` NUL |
   | 116 | 8 | gid | `"0000000"` NUL |
   | 124 | 12 | size | the content length, 11 octal digits, NUL |
   | 136 | 12 | mtime | `"00000000000"` NUL |
   | 148 | 8 | checksum | 7 octal digits, NUL; computed as in POSIX, with this field taken as eight spaces |
   | 156 | 1 | type flag | `0x00` (regular file) |
   | 157 | 100 | link name | all zero |
   | 257 | 8 | magic and version | `"ustar  "` NUL (`7573746172202000`) |
   | 265 | 247 | user name, group name and the rest | all zero |

3. **Long paths.** A path that does not fit in the name field is preceded by a GNU long-name entry: a header as above with the name `"././@LongLink"`, type flag `'L'` (`0x4c`) and size `len(path) + 1`, followed by the path and one NUL byte, padded to 512 bytes. The file's own header then holds as much of the start of the path as fits in 100 bytes without splitting a UTF-8 character.
4. **Content.** The file's bytes follow its header, padded with zero bytes to a multiple of 512.
5. **End.** Two zero blocks (1024 bytes) end the archive. There is no further padding to a record size.

### 8.3 Compression and digest

The tar stream is compressed with Zstandard at level 19 into a single frame, with no dictionary. The package **digest** is the BLAKE3 hash of the tar stream:

```text
digest = BLAKE3(tar stream)
```

where the tar stream is every byte that decompressing the whole `.nox` file gives, including any bytes after the end of the archive. It is written as 64 lowercase hexadecimal digits, and in text that names a package as `blake3:` followed by them.

The digest names a package's contents, not its compression. The tar stream is fixed by section 8.2, so every packer that follows it gives the same digest for the same inputs, whatever Zstandard encoder, version or level it uses, and a package compressed again keeps its digest. A reader computes the digest while it decompresses the package. Package stores, signatures (section 8.7), revocation lists (section 8.9), hellos (section 9.1) and service descriptions (section 9.9) all name a package by this digest. Vector `pkg.json` gives the tar stream's size, its first header and the digest: the tiny package's tar stream is 11776 bytes, and its digest is `blake3:5c9a57979314a0889c77141097262ea93796ac15b7b7a17aaa8e93d218e3ba3f`.

### 8.4 The manifest

`manifest.toml` is a TOML 1.0 document. A reader MUST refuse unknown keys in every table, and MUST refuse a manifest that breaks any rule below.

| Key | Type | Default | Rule |
|---|---|---|---|
| `service.id` | string | REQUIRED | not empty; ASCII letters, digits, `.`, `-`, `_` |
| `service.name` | string | REQUIRED | |
| `service.version` | string | REQUIRED | not empty |
| `service.description` | string | `""` | |
| `service.world` | string | `"noxerve:platform/service-worker@0.1.0"` | |
| `service.component` | string | `"service.wasm"` | a relative path of normal components only (no `..`, `.`, root) |
| `service.mode` | string | `"user"` | `user` or `kernel` (section 8.5) |
| `interfaces.exports` | array of strings | `[]` | interface names, not in `noxerve:platform/` |
| `interfaces.imports` | array of strings | `[]` | interface names, not in `noxerve:platform/` |
| `state.<name>.kind` | string | REQUIRED in each `state.<name>` | `counter`, `set`, `map`, `register`, `blob`, `lock` or `queue`; `<name>` is not empty and uses `a`-`z`, `0`-`9`, `-` |
| `state.<name>.key` | string | none | not with `blob` |
| `state.<name>.replicas` | unsigned 32-bit integer | `workers.replicas` | only with `blob`; at least 1 |
| `needs.features` | array of strings | `[]` | |
| `needs.at-least` | table of unsigned integers | `{}` | |
| `storage.data.size-mb`, `storage.cache.size-mb` | unsigned 32-bit integer | no space | at least 1 |
| `capabilities.network` | array of strings | `[]` | `host:port` destinations |
| `capabilities.process` | boolean | `false` | |
| `workers.min` | unsigned 32-bit integer | 1 | |
| `workers.max` | unsigned 32-bit integer | unbounded | at least `workers.min`; absent when `workers.placement` is `per-node` |
| `workers.replicas` | unsigned 32-bit integer | 3 | from 1 to 64 |
| `workers.placement` | string | `"distributed"` | `distributed` or `per-node` |
| `limits.memory-mb` | unsigned 32-bit integer | 64 | |
| `laws.<function>` | string, or table of `law` (string) and `effect-key` (string) | none | the law: `read-only`, `idempotent` or `once`; `effect-key` only with `once`, a parameter name, whose value the callee takes once (section 9.11); `<function>` as below |
| `access.<function>` | array of strings | `access."*"`, else `["anyone"]` | who may call the function: `anyone`, `authenticated`, `group:<name>` or `subject:<name>`; `<function>` as below, or `*` for every function without an entry |

An **interface name** is `namespace:package/interface`, optionally followed by `@` and a version. `namespace`, `package` and `interface` are not empty and use `a`-`z`, `0`-`9` and `-`.

The **mode** says which world of `noxerve:platform` the component may import from. In `user` mode it imports from the user world, `service-worker`: `types`, `group`, `peer`, `state` and `log`. In `kernel` mode it may also import the **kernel interfaces** of the kernel world, `kernel-worker`: `dynamic` (describe and call any service of the root cluster, section 9.9) and `manage` (the service management contract, section 9.10). A manifest only asks for kernel mode; the program that embeds the host running the service grants it, or the service does not start (section 8.5).

A **function key** of `laws` and `access` is `interface#function`, where `interface` is listed in `interfaces.exports` and `function` is the function's name in that interface as the Component Model names it (`echo`, `[constructor]session`, `[method]session.greet`); or, for a function the world exports directly, the function's name alone. A **law** states what running the function twice does: `read-only` (it changes nothing; implies `idempotent`), `idempotent` (copies of one call have the effect of one, whether they overlap or other calls run between them; a write to keyed state with `linearizable` consistency is not, since a copy that runs after another write brings its value back) or `once` (it must not run twice for one call).

The **access list** of a function says which callers may call it, by the caller credential the call presents (section 14.9): `anyone`, with or without a credential; `authenticated`, any caller with a valid credential; `group:<name>`, a caller in that user group; `subject:<name>`, that subject. A caller may call the function if any entry admits it, or else if the root cluster's policy allows the call (section 14.5); an empty list leaves the decision to the policy alone. A function without an entry takes the entry `*`, and without that it is open to anyone. A name after `group:` or `subject:` is not empty and has no whitespace or control character. Every key other than `*` MUST name a function the component exports (section 8.5).

```toml
[access]
"*" = ["authenticated"]
"example:notes/notes@1.0.0#list" = ["anyone"]
"example:notes/notes@1.0.0#purge" = ["group:admins", "subject:ops"]
```

### 8.5 The component

The component MUST be a WebAssembly component whose embedded WIT names its imports and exports. Its interfaces are named `namespace:package/interface@version`; functions exported or imported directly by the world are named by their world key. A package is valid only if:

1. the component exports `noxerve:platform/lifecycle@<any>` and `noxerve:platform/callables@<any>`;
2. its exports outside `noxerve:platform/` are exactly `interfaces.exports`;
3. every import outside `noxerve:platform/` and `wasi:` is in `interfaces.imports`;
4. it imports a `wasi:sockets/` interface only if `capabilities.network` is not empty;
5. every function it exports outside `noxerve:platform/` has exactly one entry in `laws`, every entry of `laws` and every entry of `access` other than `*` names such a function, and every `effect-key` names a parameter of its function;
6. it exports no interface of `noxerve:platform/` other than `lifecycle` and `callables`, and imports none outside the user and kernel worlds (section 8.4); and
7. it imports a kernel interface (`noxerve:platform/dynamic`, `noxerve:platform/manage`) only if `service.mode` is `kernel`.

A packer MUST refuse to pack, and a reader MUST refuse to install, a package that breaks these rules.

A host links the kernel interfaces into a component only if two things hold: the component's manifest declares `service.mode = "kernel"`, and the program that embeds the host granted that service kernel mode, through the host's own interface (in the reference implementation, `Wasm::kernel`). The grant comes from the program that embeds the host, for example from what a user's deployment or the cluster record granted; never from the package. A host MUST NOT start a component whose manifest declares kernel mode without the grant, nor one granted kernel mode whose manifest does not declare it. Without both, the kernel interfaces have no definition in the host's linker, so a component that imports one cannot be instantiated.

**API levels and optional imports (planned, step 1 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library)).** NoXerve is to export its interfaces to services by **API level**, and a level is the version of its WIT package: level L is `noxerve:platform@1.L.0`, every item carries `@since(version = 1.L.0)`, and an item still being designed carries `@unstable(feature = …)` ([packages.md](packages.md#api-levels)). A manifest's `[service]` then declares `min-level`, the oldest level the component runs at, which the packer checks against the component's imports and the manifest's declarations, and `target-level`, the level whose behaviour it was built and tested for. Imports above `min-level` are optional imports: the component reaches each only under a guard, the packer writes their list into the package, and the host links each of them as a trap on a node whose NoXerve lacks it. A guard asks the group's level, not the node's: the group runs at one level between `min-level` and `target-level`, held in its serving record and raised by a fenced write once every node that hosts the group can serve it. A level that changes a stored or replicated format is one-way for the group that used it. Until this lands, the rules above are the whole of a component's validity, and a reader refuses an unknown key (rule 6 of section 10).

### 8.6 Reading and unpacking

A reader MUST refuse an entry whose path is absolute or has a component other than a normal name (`..`, `.`, a root or a drive prefix), and MUST refuse a package without `manifest.toml` or without the component the manifest names. Unpacking MUST NOT write outside the destination folder.

### 8.7 Signatures

A publisher signs a package with an Ed25519 key (RFC 8032), its **publisher key**. The signature is a separate file, the **signature file**, which travels with the package and is kept next to it under the package's name followed by `.sig` (`<id>-<version>.nox.sig`). It is 132 bytes:

| Offset | Size | Field | Value |
|---|---|---|---|
| 0 | 4 | magic | `"NXS1"` |
| 4 | 32 | publisher | the publisher key's public key |
| 36 | 32 | digest | the package digest (section 8.3) |
| 68 | 64 | signature | pure Ed25519 (RFC 8032, section 5.1.6) over `L_S \|\| digest` |

```text
L_S = "noxerve package v1: signature"    (29 bytes)
```

The label keeps a package signature from being taken for any other signature by the same key, such as a transcript of section 4.3.2 signed with a peer key.

A verifier MUST verify Ed25519 signatures of this section and of section 8.9 by the strict rules of section 2.1.

**Why the digest is signed.** The signature covers the digest of the tar stream, not the compressed file, so it holds for every compression of the same contents and every implementation can check it from section 8.2 alone. The signature file names the publisher's whole public key, so a verifier looks the key up instead of trying candidates, and two keys never share a name.

**Why the signature is a separate file.** The alternative, an entry inside the archive left out of the signed bytes, was rejected:

- Signing changes neither the package nor its digest. A package is packed, pinned by digest, stored and copied between nodes the same way before and after it is signed, and a publisher that changes keys signs its packages again without changing any digest that names them.
- The digest stays the hash of the whole tar stream. An entry left out of the signed bytes would make two archives that differ in that entry share a digest, and every reader would have to agree on which entry to leave out.
- A `.nox` file stays an ordinary tar archive, with no entry that tools must skip.
- A host can fetch the 132 bytes of a signature first, and refuse a package whose publisher it does not trust before it fetches the package.

The cost is a second file: whoever copies a package copies its signature with it. A package without its signature file is unsigned.

Example (vector `signing.json`): the RFC 8032 test 1 key, with the public key `d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a`, signs the tiny package of `pkg.json`; `signing.json` gives the signed message and the signature file byte for byte.

### 8.8 Trust set and install policy

The **package trust set** is the package part of the root cluster's trust set, next to the credential issuers of section 14.5. It holds:

- `publishers`: publisher public keys. A package that one of them signed is trusted.
- `revokers`: the public keys of **revocation keys**, which sign revocation lists (section 8.9).

A key in either list MAY be a threshold key (section 8.10), listed with its declared `k` and `n`; its signatures are checked as any key's are.

Each role is a separate list, and a key is trusted only in the roles it is listed in: an issuer key signs no package, a publisher key signs no revocation list, and a revocation key signs no package, unless the trust set lists the key in that role too. A trust set MAY list one key in several roles. The lists are separate from the issuer keys because the two checks share nothing but the kind of key: a key that leaks from one role can then be used in no other, and checking a package needs no credential library. Like the issuer keys, the package trust set is part of the host's configuration, given by the program that runs it; it never comes from a package. How it reaches each host is outside this section.

A host that installs packages runs with one of two **install policies**:

- **Signed**, the policy of every host that has a package trust set. The host installs a package, and starts workers of an installed package, only if the check below admits it. It fails closed: a package without a signature, with a signature that fails, signed by a key outside `publishers`, or revoked is refused, and a trust set without publishers admits no package.
- **Allow unsigned**, for development, which the program MUST choose explicitly. The host installs signed and unsigned packages. A package that has a signature file is still refused unless steps 2, 3 and 5 of the check pass; no trust set says whose signatures count, and the host accepts no revocation list.

**The check.** A host checks the package with digest `d` and signature file `s`, given its package trust set and its newest revocation list `R` (section 8.9), by the steps below, in order. The first that fails gives the refusal, named as in the vectors.

1. If there is no signature file, refuse with `unsigned`.
2. If `s` is not 132 bytes or does not start with `"NXS1"`, refuse with `malformed`.
3. If the digest of `s` is not `d`, refuse with `wrong-package`.
4. If the publisher of `s` is not in `publishers`, refuse with `unknown-publisher`.
5. If the signature does not verify (section 8.7), refuse with `bad-signature`.
6. If `R` revokes the publisher's key, refuse with `publisher-revoked`.
7. If `R` revokes `d`, refuse with `package-revoked`.
8. Admit the package, signed by that publisher.

A host MUST run the check when it installs a package, and again, with its current trust set and newest list, before it starts a worker of a package it installed earlier, so that a revocation or a change to the trust set also applies to packages installed before it. In the reference implementation, the `PackageStore` of `noxerve-runtime` runs the check in `install`, `get`, `find` and `list`.

### 8.9 Revocation lists

A **revocation list** names the package digests and the keys that a host no longer trusts. A revocation key signs it. Lists are ordered by an **epoch**, an unsigned 64-bit counter that grows with every new list, never by dates. A list is complete: a newer list replaces an older one whole, so it names everything revoked at its epoch, and a digest or key that a newer list leaves out is no longer revoked.

| Size | Field | Value |
|---|---|---|
| 4 | magic | `"NXV1"` |
| 8 | epoch | `u64be` |
| 32 | signer | the revocation key's public key |
| 4 | key count | `u32be(n)` |
| `32 * n` | keys | revoked public keys |
| 4 | digest count | `u32be(m)` |
| `32 * m` | digests | revoked package digests |
| 64 | signature | pure Ed25519 over `L_V \|\| body`, where `body` is every byte before the signature |

```text
L_V = "noxerve package v1: revocations"    (31 bytes)
```

Keys and digests are each in strictly ascending bytewise order, so each list has one encoding. A reader MUST refuse, as `malformed`, a list longer than 4194304 bytes (4 MiB), with another magic, whose counts do not account for its length exactly, or whose keys or digests are not strictly ascending.

A revoked key is revoked in every package role: a host refuses the packages it signed (`publisher-revoked`) and the lists it signs (`revoker-revoked`). Revoking a publisher's key refuses every package that only it signed.

**Accepting a list.** A host keeps the lists it has accepted. Its **newest list** is, among them, the one with the largest epoch whose signer is in `revokers`; a host without one revokes nothing. When a host receives a list `L`, it checks it by the steps below, in order:

1. If `L` breaks the format above, refuse with `malformed`.
2. If the signer of `L` is not in `revokers`, refuse with `unknown-revoker`.
3. If the signature does not verify (section 8.7), refuse with `bad-signature`.
4. If `L` is byte for byte the newest list, accept it again: nothing changes.
5. If the newest list revokes the signer of `L`, refuse with `revoker-revoked`.
6. If the epoch of `L` is smaller than the newest list's, or the host has no newest list and the epoch of `L` is 0, refuse with `stale`.
7. If the epoch of `L` equals the newest list's, refuse with `conflict`: one epoch, two lists.
8. Accept `L`: it is the host's newest list.

A host MUST store a list it accepted durably before it uses it or reports it accepted, so that it never goes back to an older list, also across restarts. It then applies the list: it no longer starts workers of the packages that the check of section 8.8 now refuses, and SHOULD stop those that run.

**No time.** A list carries no date, expiry or period of validity, and a host never ages it. Revocation takes effect at a host when the host receives the list. A host that cannot get a newer list keeps checking against the newest list it has, and goes on installing and starting what that list admits: nothing waits for a list, and no length of time without one changes what a host admits. A list proves itself by its signature, so a host MAY take it from any source, such as a peer, a URL or a folder, and SHOULD pass the newest list it has on to the hosts it shares packages with.

**Changing the trust set.** When the root cluster's operator removes a key from `revokers`, the lists it signed no longer count, and a host's newest list is again the one with the largest epoch among those signed by keys still in `revokers`. An operator whose revocation key leaked removes it this way, which also undoes a list it signed with an epoch too large for the root cluster's other lists to pass. A publisher whose key leaked has it revoked, signs its packages again with a new key, and has the new key added to `publishers`.

Example (vector `signing.json`): the RFC 8032 test 2 key, `3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c`, is the revocation key. Its list at epoch 2 revokes the tiny package, and its list at epoch 3 revokes the publisher's key; the file gives each list byte for byte, the checks of section 8.8 with and without them, and the lists a host refuses with each reason.

### 8.10 Threshold keys

A publisher key, a revocation key (sections 8.7 to 8.9) or an issuer key (section 14) MAY be a **threshold key**: its secret exists only as `n` **shares**, one for each of `n` **key holders**, and any `k` of them together make a signature, while fewer than `k` learn nothing about the secret and cannot sign. The scheme is FROST(Ed25519, SHA-512) of RFC 9591. Its signatures are ordinary Ed25519 signatures by the key's public key, the **key**, so every check of this document verifies them as it verifies a signature by a single key, by the strict rules of section 2.1, and cannot tell the two apart. A threshold key has `2 <= k <= n <= 255`. Holders are numbered 1 to `n`; holder `i` has the FROST identifier `i`, the scalar of that value.

`k` and `n` are the key's declared fault bounds: up to `k - 1` holders may leak their shares, or sign whatever they are asked, without the key signing anything that `k` holders did not agree to; and up to `n - k` holders may be lost or refuse without the key being lost. A trust root that is a single key is the case `k = n = 1`, which tolerates neither. No bound is global: each threshold key declares its own.

**Key record.** What a verifier learns about a threshold key is its **key record**:

| Offset | Size | Field | Value |
|---|---|---|---|
| 0 | 4 | magic | `"NXK1"` |
| 4 | 2 | k | `u16be` |
| 6 | 2 | n | `u16be` |
| 8 | 32 | key | the public key |
| 40 | `32 * n` | verifying shares | holder `i`'s at `40 + 32 * (i - 1)`: the public key of its share |

A reader MUST refuse a record, as `malformed`, that is shorter than 40 bytes, has another magic or does not have `40 + 32 * n` bytes; as `bad-threshold`, one whose `k` and `n` break `2 <= k <= n <= 255`; and as `inconsistent`, one where:

1. the key or a verifying share is not the canonical encoding of a point of prime order other than the identity (it is of small order or has a torsion component);
2. two holders have the same verifying share;
3. the first `k` verifying shares, `Y_1` to `Y_k`, do not interpolate to the key at 0: `sum_{i=1..k} lambda_i(0) * Y_i != key`, with the Lagrange coefficients `lambda_i(x) = prod_{j != i} (x - j) / (i - j)` over `{1, ..., k}`;
4. a further share `Y_m`, `m > k`, is not the value at `m` of the same polynomial. A reader checks them all at once: with `w_m = SHA-512("noxerve key record check" || record || u16be(m))` read as a little-endian integer modulo the group order, it refuses unless `sum_{m>k} w_m * (Y_m - sum_{i=1..k} lambda_i(m) * Y_i)` is the identity. The weights come from the record, so no record can choose its shares to cancel each other;
5. the first `k - 1` verifying shares interpolate to the key at 0 over `{1, ..., k - 1}`: the polynomial would have a degree below `k - 1`, and fewer than `k` holders could sign.

A record that passes is a key whose shares lie on one polynomial of degree exactly `k - 1`, so its declared `k` is the true number of holders that sign. The **fingerprint** of a record is `BLAKE3(record)`; holders compare fingerprints to agree that they hold shares of the same key.

**Trust roots.** A trust set lists a threshold key by its key, in the role it is trusted in (sections 8.8 and 14.5), as it lists any key, and with its declared `k` and `n`, taken from its record. A verifier needs only the key. The record lets anyone check what the trust set declares.

**Shares.** A holder keeps its share in a **share file**, which is secret: whoever has `k` of them can sign. Every value below is in the reference implementation's files; the share file, the nonces and the key generation packages of round 2 are secret, and the reference tools write them with file permissions `0600`.

| Value | Bytes |
|---|---|
| share file | `"NXH1"`, holder `u16be`, k `u16be`, n `u16be`, key (32), share (32): a canonical scalar other than 0. 74 bytes. |
| nonces | `"NXN1"`, holder `u16be`, key (32), hiding nonce (32), binding nonce (32), canonical scalars. 102 bytes. Secret, and used once. |
| commitment | `"NXC1"`, holder `u16be`, key (32), hiding commitment (32), binding commitment (32), points of prime order. 102 bytes. |
| signing request | `"NXQ1"`, key (32), count `u16be`, then for each signing holder in strictly ascending order its holder `u16be`, hiding and binding commitments (32 each), then `u32be(len(message))` and the message, at most 4194368 bytes (4 MiB and 64 bytes) |
| signature share | `"NXZ1"`, holder `u16be`, key (32), share (32): a canonical scalar. 70 bytes. |

**Making a key.** A key comes from a **trusted dealer**, which draws the polynomial, gives each holder its share and forgets it; or from an existing Ed25519 key that a dealer **splits**, which keeps the key's public key, so that trust sets and signatures that name it stay valid; or from **distributed key generation**, in which no one ever holds the whole secret. A dealer holds the secret until it erases it, so the bound of `k - 1` holds from then; with distributed key generation, it holds from the start.

Splitting expands the key's 32-byte seed with SHA-512 and clamps the first half as RFC 8032, section 5.1.5, does, and shares the scalar it gives.

A dealer shares as RFC 9591, appendix C, does. Distributed key generation is the one of the FROST paper (Komlo and Goldberg, figure 1): Pedersen's, with a proof of knowledge of each holder's constant term. It takes three steps that every holder runs:

1. The holder draws a polynomial of degree `k - 1`, keeps it, and sends every other holder its **round 1 package**: `"NXD1"`, holder `u16be`, k `u16be`, n `u16be`, `k` commitments to the polynomial's coefficients (32 bytes each, points of prime order), and the 64-byte proof of knowledge of the first.
2. Having every holder's round 1 package, it checks each proof and sends each other holder `j` a **round 2 package**: `"NXE1"`, from `u16be`, to `u16be`, and its polynomial's value at `j` (32). 40 bytes, secret, for `j` alone.
3. Having a round 2 package from every other holder, it checks each against the sender's commitments, adds them to its own value into its share, and computes the key record. A step that fails names the holders whose packages failed.

Every holder computes the same record, and the holders compare its fingerprint before the key is used.

**Signing.** A signature takes two rounds, with a **coordinator** that gathers and passes on what the holders send; the coordinator learns nothing secret and can be anyone, a holder too.

1. Each signing holder draws fresh nonces, keeps them, and sends their commitment.
2. The coordinator puts at least `k` commitments, from distinct holders of the key, with the message into a signing request, and sends it to those holders.
3. Each of them checks that the request is for its key, that it has at least `k` commitments, from holders of the key, among them its own, which must be the commitment of the nonces it holds; it shows its holder the message (below), computes its signature share as RFC 9591, section 5.2, does, sends it, and erases its nonces.
4. The coordinator takes a share from every holder of the request, none from outside it, and none twice, and aggregates them as RFC 9591, section 5.3, does. It checks each share against the holder's verifying share, as section 5.4 does, and names every holder whose share fails; it then checks the signature by the strict rules of section 2.1.

A holder MUST NOT sign two requests with the same nonces: two shares from one set of nonces give its share away. The reference tool removes the nonces file before it signs.

**What is signed.** A threshold key signs the same message a single key does:

- a package signature (section 8.7): `L_S || digest`, and the coordinator writes the signature file;
- a revocation list (section 8.9): `L_V || body`. An **unsigned revocation list** is the list without its last 64 bytes, its body, which is what a coordinator puts in its request;
- a credential (section 14.1): the signature payload of its authority block, as Biscuit defines it. An **unsigned credential** is `"NXI1"`, the issuer key (32), and the credential's bytes with 64 zero bytes in place of the authority block's signature. It holds the credential's next secret key, so it is as secret as the credential, but the message it gives the holders is not. Putting the signature in gives the credential, byte for byte the one the issuer key would have signed directly. The credential's bytes in it MUST be the one encoding the reference implementation's token library writes of the token they decode to, which writes each field in the order of its number, a field that is not repeated at most once, every required field, and no field the schema lacks. Bytes that decode to the same token in another encoding, such as with a field twice, a field the schema lacks, or a next key without its algorithm, are refused, so that the bytes the holders sign for are the ones the file holds.

A holder's tool shows what it signs before signing: the package digest, the list's epoch, packages and keys, or the credential's Datalog.

Example (vector `threshold.json`): the RFC 8032 test 1 key, split 2 of 3, keeps its public key `d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a`; holders 2 and 3 sign a revocation list with it. A 2-of-3 key from a dealer signs the tiny package of `pkg.json`, and one from distributed key generation issues a credential. The file gives every value of each step, and the records and steps that must be refused, each with its reason.

### 8.11 Evolution

During an update, two versions of a service run side by side (rule S7 of [contract.md](contract.md)): the later version accepts every call the earlier one accepted, gives only results the earlier one's callers can read, keeps the promises of its laws, and reads the earlier one's state. A package **may follow** another, its previous version, when the relation below holds and the versions it declares are high enough for what changed. `cargo noxerve pack --previous` refuses to pack a package that may not follow its previous version, and `cargo noxerve inspect --previous` shows what changed.

**Types.** A type `a` **fits** a type `b`, `a ≤ b`, when NoXerve's decoder for `b` accepts every value of `a`, as a NoxDataType value, and reads it as `a` does:

| `a` | fits `b` when `b` is |
|---|---|
| a primitive: `bool`, an integer, a float, `char`, `string`, `callable`, `error-context` | the same primitive |
| `list<t>`, `option<t>`, `list<t, n>` | the same with `t ≤ u` (and the same `n`) |
| `map<k, v>` | `map<l, w>` with `k ≤ l`, `v ≤ w` |
| `tuple<t_1, ..., t_m>` | `tuple<u_1, ..., u_m>` with each `t_i ≤ u_i` |
| `result<t, e>` | `result<u, f>` with `t ≤ u` and `e ≤ f`; a side without a payload fits only a side without one |
| a record | a record that has each field of `a`, with a type `a`'s field fits; each field of `b` that `a` lacks is an `option` |
| a variant | a variant that has each case of `a`, with a payload `a`'s fits, or no payload on both sides |
| an enum, flags | an enum, flags, whose names include `a`'s |
| `own<r>`, `borrow<r>` | the same kind of handle to the resource of the same name, its interface's version left out |
| `future<t>`, `stream<t>` | the same with `t ≤ u` and `u ≤ t` |

A name stands for the type it names; the name itself does not count, since a value does not carry it. A missing `option` field is read as `none`, which is why a record may gain one. Integers do not widen: a type change is a change to every caller's bindings.

`≤` is a preorder: reflexive, and transitive. Types that fit each other are the same to callers.

**Laws.** A law **promises at least** what another does when it licenses no more: `read-only` promises more than `idempotent`, which promises more than `once`; and a `once` function that names an effect key promises more than one that does not. A `once` function with an effect key promises at least what another `once` function with an effect key does only if the key is the same parameter.

**Functions.** A function `f` **evolves to** `g`, `f ⊑ g`, when:

- they have the same parameters, by name, in the same order;
- each parameter of `f` fits the one of `g`: calls flow from the earlier callers to the later function;
- both have a result and the result of `g` fits the one of `f`, or neither has one: results flow back;
- the law of `g` promises at least what the law of `f` does.

**Interfaces and packages.** An interface evolves to another when each of its functions evolves to the function of the same name; the later interface may add functions. A package evolves to another when they have the same service id, each interface the earlier exports evolves to the interface of the same name that the later exports, its version left out, and each state the earlier declares, the later declares with the same kind and key. Each is a preorder, since `≤` and the order of laws are.

**Change.** From an earlier version to a later one, a type, function, interface or package is:

- **same**, when each evolves to the other;
- **compatible**, when the earlier evolves to the later but not back: the later adds;
- **breaking**, when the earlier does not evolve to the later.

A package's change is the greatest of its parts'.

**Versions.** `service.version`, and the version of each interface that has one, are semantic versions (SemVer 2.0.0) when a package is checked against its previous version. Their **classes** are Cargo's: the major version from 1.0.0 on, `0.y` for `y > 0`, and each `0.0.z` alone. Their **feature version** within a class is the minor version from 1.0.0 on and the patch version in `0.y`. From a version `v` to a later version `v'`:

1. `v'` is not lower than `v`;
2. a compatible change needs a greater feature version, or another class;
3. a breaking change needs another class.

The rules hold for the service's version, against the change of the whole package, and for each exported interface that has a version, against the change of that interface. An interface without a version takes the service's. So a caller that binds to an interface by its class keeps working within it, and an interface that breaks gets a new class, as the service that exports it does.

Example: a service at 1.2.0 adds a function and an `option` field to a parameter's record: a compatible change, which needs 1.3.0 and refuses 1.2.1. It then removes a case from a parameter's variant: breaking, which needs 2.0.0, and for the interface `example:x/api@1.3.0` a version of class 2.

## 9. Frames between workers and clients (version 0, provisional)

This section describes the frames that workers and clients exchange on the links of section 4: one envelope for every kind of message, membership, calls and their routing, callables across workers, replicated state, admission and joining, and relayed streams. It is **version 0 and provisional**: it records what the reference implementation does, so that the parts fit together, and it will change before version 1. The reference implementation defines every frame in one place, [`crates/noxerve-runtime/src/wire.rs`](../crates/noxerve-runtime/src/wire.rs).

The timeouts and intervals given here are the reference implementation's local choices (section 10, rule 7).

### 9.1 The envelope

Each frame (section 3) holds exactly one CBOR data item (RFC 8949): a map with a single entry, whose key names the frame's kind and whose value is a map of the frame's fields. Field names are text strings in kebab case. Optional fields may be absent; an absent field takes the default given below. Byte strings are CBOR byte strings. NoxDataType values inside frames are the CBOR data items of section 5.1, embedded as they are.

| Kind | Fields | Sent by |
|---|---|---|
| `hello` | `version`, `service`, `digest`, `listen`, `credential`, `proof`, `detail`, `incarnation`, `asks` | each side, as its first frame: the side that opened the link first, the other once it has admitted that hello |
| `join` | `id` (section 9.7) | a newcomer, to the worker it contacts |
| `joining` | `id`, `reports` (section 9.7) | a worker that is joining itself, to one that asks it |
| `admitted` | `id`, `worker`, `epoch`, `members`, `seed`, `earlier` (section 9.7) | the worker, admitting the newcomer |
| `refused` | `id`, `reason`, `message`, `incarnation` (section 9.7) | a side that refuses a hello or a join (section 9.7 says who closes the link); the only frame a refused peer receives from the side that accepted the link |
| `watch-start` | `id`, `start` (section 9.7) | a worker in limbo, to a worker at another of its addresses |
| `start-gone` | `id`, `start`, `later` (section 9.7) | the worker asked, answering a `watch-start` |
| `membership` | one membership message (section 9.2) | workers of the same group |
| `call` | `id`, `function`, `args`, `callables`, `key`, `deadline-ms`, `idempotent`, `any`, `credential`, `credential-ref`, `caller-peer`, `request`, `root`, `mark` (section 9.3) | clients and workers |
| `invoke` | `id`, `target`, `args`, `callables`, `deadline-ms`, `request`, `root`, `mark`, `reads` (section 9.4) | clients and workers |
| `reply` | `id`, `result` (section 9.3) | the side that received a `call` or `invoke` |
| `release` | `export`, `count` (section 9.4) | the side that holds a borrowed callable |
| `state` | `name`, `message` (section 9.5) | workers of the same group |
| `hold` | `name`, `message` (section 9.5) | workers of the same group |
| `pins` | a message of a catch-up (section 9.5, "Lost state and joining") | workers of the same group |
| `blob` | `name`, `message` (section 9.5) | workers of the same group |
| `local-hold` | `id`, `name`, `op` (section 9.5.1) | a local client, to the worker it is connected to |
| `local-hold-reply` | `id`, `result` (section 9.5.1) | the worker, answering a `local-hold` |
| `local-hold-event` | `id`, `name`, `event` (section 9.5.1) | the worker, to a local client that watches a hold |
| `relay-open` | `stream`, `to`, `from`, `hops` (section 9.8) | a worker that opens a relayed stream, and each relay on its way |
| `relay-opened` | `stream` (section 9.8) | the next hop, accepting a `relay-open` |
| `relay-refused` | `stream`, `reason`, `message` (section 9.8) | the next hop, refusing a `relay-open` |
| `relay-data` | `stream`, `opener`, `data` (section 9.8) | either side of a relayed stream |
| `relay-close` | `stream`, `opener` (section 9.8) | either side of a relayed stream |
| `effect-wait` | `key`, `claim` (section 9.11) | a worker whose attempt waits for an attempt of another worker |
| `effect-done` | `key`, `claim` (section 9.11) | the claim's worker, once no attempt runs under the claim there |
| `echo` | `id` (section 9.2) | a worker, on a link that another one of the same start replaced, once that one closed |
| `echoed` | `id` (section 9.2) | the worker asked, answering an `echo` from a worker of its group with the same `id` |
| `drain` | none (section 9.2) | a worker, on a link that can serve no more, and the peer in answer: the sender opens no request on the link any more |

**Hello.** The side that opened the link (the connecting side of section 4, the opening end of a relayed link) sends its hello as its first frame. The side that accepted the link sends nothing until it has admitted that hello (section 9.7): then its own hello, as its first frame, and if it refuses the peer, only `refused`. So a peer that the accepting side does not admit learns nothing of it from the link but its peer ID, which the handshake proves, and the envelope version, which a refusal for another version names. A worker that is still joining also waits for a peer that it has admitted: it sends its hello to one that asks to join (section 9.7), before its answer, and to one whose watch it answers as a later start, and on any other link once it runs, so that until then such a link does not open, and it sends another if it goes on as a later start meanwhile. Any other receiver ignores a later hello on the link.

| Field | Type | Meaning |
|---|---|---|
| `version` | unsigned integer | the envelope version: 11. It is not the version of this document |
| `service` | text, optional | the id of the service the sender runs (section 8.4); absent for a client |
| `digest` | text, optional | the sender's package digest, hex (section 8.3) |
| `listen` | text, optional | the sender's worker address: the link address (section 4.1) at which other workers reach it; absent for a client |
| `credential` | byte string, optional | the sender's admission credential (section 14.8), bound to its peer ID; absent means empty. It is never a shared secret: a secret is proven, in `proof` |
| `proof` | byte string, optional | 32 bytes: the proof that the sender holds a shared secret, bound to this connection and to the sender (section 9.7); absent means none |
| `detail` | map of text to text, optional | facts about the sender, such as a name; absent means empty |
| `incarnation` | unsigned integer, optional | the sending worker's incarnation (section 2.5); absent for a client |
| `asks` | text, optional | `join` or `watch`: the sender opened the link to ask that one question (section 9.7), and the link carries only it and its answers; absent for a link that serves the sender (section 9.2). A worker refuses a hello whose `asks` has any other value, with `denied` and the reason, as one its admission decision turns down |

On receiving a hello with another `version` than its own, the receiver MUST answer with a `refused` frame of reason `denied`, close the link, and take nothing else from that peer: an answer's fields and what they allow, such as whether a `sealed` answer is a promise (section 9.5), hold only between peers of one version. Otherwise it decides admission (section 9.7). A refused peer gets a `refused` frame and the link closes; the receiver reads nothing else from it. An admitted peer is treated as a **worker** of the receiver's group if and only if the hellos of both ends name the same `service` and `digest` and each a `listen` address, and the peer is not the receiver itself. Both ends read the same two hellos, so they agree on it; neither its view nor the other's plays a part. Only workers of the same service and the same package therefore form a group. A worker MUST ignore `membership`, `state`, `hold` and `blob` frames from a peer that is not a worker, and MUST refuse invocations by name and relayed streams from it (sections 9.4 and 9.8). Calls and invocations of exported callables are accepted from any admitted peer.

**An envelope range (planned, step 1 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library)).** So that NoXerve can be updated a node at a time, the hello is to carry a range of envelope versions instead of one, and the two ends then speak the highest version both name. A release would speak its predecessor's envelope and its own, a sender would send a new kind of frame only to a peer whose hello showed it (rule 5 of section 10), and the old envelope would be dropped one release later. The envelope version stays separate from the API level. It is negotiated for each link, between NoXerve on two nodes, while the level is the group's, between a service and NoXerve. Until this lands, the rule above holds, and a hello with another version is refused.

**Opening a link.** The end that opens a link sends nothing but its hello until the other end's hello has come, because what a frame may carry depends on who the peer is (`root`, `mark` and `caller-peer` in section 9.3). Until then the link is not open: no request waits on it but the one that opens it, and a peer that takes the connection and sends no hello counts as one that did not answer. The opener waits for it until a whole round of membership (section 9.2) passes in which its connection took no frame from it, as for a refused link; then it closes the connection, and tries the address again only after the ticks any failed attempt costs. An end that accepts a link sends nothing before it has admitted the opener's hello, and then its own hello first. The exception is a newcomer's join (section 9.7), whose `join` follows its hello at once: it is the same for every peer.

**Requests and replies.** `call` and `invoke` are requests. The sender chooses `id`, unique among its requests still open on this connection; the receiver answers each with one `reply` that carries the same `id`. Replies may come in any order. `result` is a map with one entry: `{"Ok": returned}` or `{"Err": failure}`.

| Map | Fields |
|---|---|
| returned | `value`: a NoxDataType value; `callables`: an array of callable descriptors (section 9.4), the table that the value's callable indices refer to; absent means empty |
| failure | `kind`: one of `not-found`, `unavailable`, `denied`, `invalid`, `timeout`, `failed`, `refused`; `message`: text for people; `settled`: `true` when the outcome is unknown, a run cut short under its claim or a copy whose root is closed (section 9.11), which every copy of the call answers alike, so none is sent again, whatever the kind; absent means `false` |

`deadline-ms` is how long, in milliseconds, the sender waits for the reply. The receiver stops waiting for any work done on the request's behalf when it passes, answers with `timeout` if it can, and passes the time that is left on when it forwards the request. A reply that arrives after its deadline is discarded.

A frame that does not decode ends the connection. When a connection ends, every request open on it fails with `unavailable`. **Unknown and refused.** `unavailable` and `timeout` say that the outcome is not known. No answer came, or it came too late, and the call may or may not have run. `refused` is definite. A worker refused to start the call, for a reason of its own, such as its limits or its state, so nothing of the call ran or changed there. Its caller sends the call to another worker, whatever the function's law, or reports the refusal, unless another attempt of the call may have run or still runs, as then the call's outcome is not known and it fails with `unavailable` (section 9.3). A worker never answers `refused` for a call it started. A refusal that a function's or a callable's run met and passed up is `unavailable`, since the run may have changed something before it. A worker admits a call before it reads the records of the call's effect key, so a refusal leaves them as they were (section 9.11). A refusal is never `settled`. A full queue of item pieces on a link (section 9.5) refuses no call, since the worker answers the request for the item with `missing`, which sends the reader to another source.

### 9.2 Membership

Each worker runs one membership state machine (`noxerve-membership`, described in [placement.md](placement.md#gossip-membership)), and carries its messages as `membership` frames:

- The worker id is the worker id (section 2.4). The identifier of a message's sender is the worker id of the peer the link authenticated, never one claimed inside the message.
- The worker address is the address at which other workers reach the worker, in the text form of section 4.1. It is the address the worker advertises, if it advertises one, and otherwise its first listener's address as the listener reports it (with a port of 0 resolved). A worker whose first listener is bound to an unspecified address (`0.0.0.0` or `[::]`) MUST advertise another address, since no peer can dial an unspecified one; the reference implementation refuses to start without one. An advertised address uses the first listener's link, and the worker must be reachable there: it may differ from the bound address because of the unspecified address, a NAT or a published port. The hello's `listen` field carries the same worker address.
- The membership metadata is a map of text to text: `service` (the service id), `digest` (the package digest), `addrs` (the worker's other addresses, separated by spaces, when it has any), `peer` (the worker's peer ID in the text form of section 2.3), `via` (up to three workers that hold a direct link to the worker, by worker id in decimal, separated by spaces, when it has any; section 9.8), `via-dialled` (`1` while the worker accepted none of its direct links; absent otherwise; section 9.8), one entry `detail.<key>` for each entry of the worker's detail, one entry `hold.<name>` for each hold whose voter set the worker is pinned to, with the worker ids of the set in decimal, separated by spaces (section 9.5), `node` (the node the worker runs on, as its host names it, when the host says), `start` (the worker's incarnation in decimal, section 2.5), and `health` (`degraded` or `draining`; absent while the worker serves as usual). A reader MUST treat a `health` value it does not know as `degraded`, and MUST ignore a key it does not know. A worker that announces new addresses or a new detail sets new metadata, which membership spreads with a new incarnation; the others report it as an update. A change to `via` or `hold.<name>` spreads the same way, but is not reported as an update.

The value of a `membership` frame is the membership message in the serde form of `noxerve-membership`'s `Message`: a CBOR map with one entry whose key is the variant's name (`Ping`, `PingReq`, `Nack`, `Ack`, `Join`, `Sync` or `Gossip`), and whose value maps the variant's field names (`heartbeat`, `seq`, `target`, `target_addr`, `digest`, `gossip`, `member`, `members`, `reply`) to their values. Every variant has `heartbeat` first: the sender's round count, an unsigned integer that it raises by one every round. No field carries a time or a duration. An update (an element of `gossip` or `members`) is a map of `id`, `incarnation`, `status` (`"Alive"`, `"Suspect"`, `"Dead"` or `"Left"`), `addr`, `meta` and an optional `accuser`. This form is the crate's own and is provisional with it. A `Sync` carries the sender's whole list in one frame, also the one that answers a `Join`, so the list must fit the frame limit (section 3.2, 1 MiB). Once it does not, no newcomer is admitted (`denied`, section 9.7) and no full list is sent. [`spec/vectors/membership.json`](../spec/vectors/membership.json) lists sequences of messages and rounds with the verdicts they lead to.

Sending:

- A message addressed to a worker goes over the pooled link to that worker. Without one, it goes over another open direct link to the worker that **may serve** it: one that no newer link replaced and that was not opened to ask a question (below). Without such a link, it goes over one opened to the worker's address, or relayed (section 9.8) if no direct link can be opened or a relayed one opens first. A relay picks its next hop the same way: a link it holds to a worker is one that may serve it. A worker keeps at most one pooled link per peer worker; a link opened by either side serves both. The newest link a worker of the group opens replaces the pooled one. If the two links' hellos name different incarnations (section 2.5), the older link leads to an earlier start of that worker, which is gone: the worker closes it at once. If they name the same incarnation, both lead to the same process, and the replaced link stays open, since it may serve again (below). A worker holds at most one such link per worker: once a replaced link can no longer serve again, because a newer link replaced the serving one again, or because another link serves before its echo comes back, the worker **drains** it, since requests may be under way on it in either direction: each side picks its links for itself. It sends `drain` on the link, and opens no request there any more: a request it is queuing as the drain starts goes out before that `drain`, never after. A request the peer sends on the link before it receives that `drain` is answered as any other: the peer could not have known. A worker that receives `drain` takes the link out of its pool as if it had closed, opens no request on it either, and sends `drain` back unless it sent one already. Each side closes the link once it has received the other's `drain`, every request it sent there has its answer or has passed its deadline, and it has answered every request it received there. Frames on a link keep their order, so the peer's `drain` follows every request the peer sent on it. Events end the drain, never a timer: the last answer, a request's deadline, the link's close, or membership's verdict on the peer, which closes its links. A worker that runs a request answers it with a failure if the run ends without an answer. Once nothing is awaited on the link either way, the worker closes it once its queued frames are written, and cuts it only if a whole membership round passes in which it writes none. A peer that never answers keeps its side waiting until those requests pass their deadlines, the link closes, or membership finds the peer gone. A link that drains never serves again, even if its `echoed` comes back. A link that serves nothing is not held, and nothing under way on it is cut. A link's hello says what it is for. One whose hello has `asks` (section 9.1) was opened to ask one question, to join or to watch a start (section 9.7), and its asker reads only the answers there: it is never pooled, replaces no link and never takes a place back, and frames for its worker never take it. When the newer link closes, the replaced one serves the worker again only on evidence that it carries frames both ways now. The worker sends `echo` on it, with an `id` it never used before, and pools it again when `echoed` with that `id` comes back on it, unless another link serves the worker by then. Frames read before the close, answers to earlier requests and the retransmits of a half-open link prove nothing, and the worker may have opened the newer link because the old one was half open. If the replaced link closes before the answer, nothing is given back. Until then, frames for the worker take the path of a worker without a pooled link. No timer plays a part: the answer or a close ends the wait. A link that has closed never serves again, since a worker marks a link closed before it takes it out of the pool, and pools only a link not marked. Two relayed links between the same pair are the exception: both ends keep the one opened by the smaller peer ID (section 9.8). A relayed link that replaces an open direct link of the same start takes the place as any newer link does, but the direct link is asked to echo at once, not only once the relayed one closes: frames over it take one hop where the relayed link's take two. When its `echoed` comes back, which shows it carries frames both ways, it takes the place back, and the relayed link becomes the replaced one. A half-open direct link never answers, and its close ends the wait. A replaced link that was waiting already loses its way back as above, and drains. The one exception is a relayed link that replaces another relayed link while that direct link's echo is out. The direct link keeps its way back, and the relayed link replaced drains instead. The reference implementation closes no pooled link while QUIC keep-alive holds it open (section 4.2.1), and probes reach every worker of the view, so a worker of a group of `n` holds a link to each of the `n − 1` others ([benchmarks.md](benchmarks.md#what-breaks-its-promise-today)).
- A membership join request, which names an address but no worker, goes over a new link to that address: first the address of the worker that admitted the newcomer (section 9.7), then, each time a link to the current address does not open or its hello shows a worker of another group, the next of the newcomer's other join addresses.
- A message that answers a worker not yet in the membership (the `Sync` that answers a `Join`) goes back over the link the request came in on.
- If a link does not open within a count of the worker's own ticks (300 in the reference implementation, whose ticks come every 10 ms), the message is dropped, and the worker does not dial that address again until its next membership round. Membership tolerates lost messages. A membership join request is sent again to the same address in each later round, and goes to the next address only when a link to that address does not open.

The worker runs membership in **rounds**: it calls the state machine's `tick`, which carries no value, once per round of its own loop, by default every second. Before each tick it hands the state machine every membership message that has arrived. The pace decides no outcome: every wait in membership counts the worker's own rounds or fresh heartbeats of other workers, so a worker that runs slower or stalls delays its own verdicts and never hastens one. The **view** that placement and the platform interface use (`group.peers`) is the state machine's view: every worker that is alive or suspected. Its epoch is local to each worker (section 6.1). When a worker is declared dead or leaves, the worker closes its pooled link to it.

**Verdicts.** A worker suspects another one that missed a probe, or on the word of an accuser, and declares it dead by a count. In a view of `n` workers, the verdict needs

- **rounds**: `4 × max(1, log10 n)` of the worker's own, rounded up, each with a fresh heartbeat of a worker other than the suspect, since the suspicion began or the suspect was last heard. With fewer accusers of the suspect's incarnation than `min(3, n - 1)`, the rounds are more, up to six times as many with one accuser;
- **witnesses**: those heartbeats came from `min(3, n - 2, n / 2)` different workers, `n / 2` rounded down, that are in the view now, not suspected, and were last heard in the worker's current round or one of the two before. So a witness that crashed, left or is cut off from the worker counts no more two rounds after it was last heard. The worker keeps that many witnesses per suspicion; a worker heard later takes the place of one that was silent longer than that. If none are needed (`n` is 2), every round of the worker's own counts; and
- **accusers**: `min(3, n - 1)`. With fewer, the worker first checks the suspect itself: it probes it out of turn, and declares it dead once two such probes in a row missed. Such a probe is missed only with the nacks of at least as many workers as the verdict needs witnesses, and at least one. If the suspect is heard, the count starts again.

The witnesses are a majority of a view of 3 to 7 workers, together with the worker itself, so a majority that is left declares the others dead even if they were lost at the same moment, and a worker or a pair that is cut off declares nobody dead. Fewer workers than that keep the others in their view, suspected.

That majority is one of the view of now, and the view shrinks only by verdicts that such a majority gave and by departures that the leaving workers announced themselves. So a side that was cut off goes on declaring workers dead only once it was a majority of an earlier view: three workers of five that declared the other two dead hold a view of three, and two of them that still hear each other are a majority of it. A side that never was a majority of a view it held declares nobody dead. In a view of 8 or more, any four workers decide, so two sides of four or more each declare the other dead, and they merge once the links work again (merging after a partition, below).

**Corrections.** The `gossip` of a `Ping` or a `PingReq` may hold a worker suspected or dead that has refuted it since. If the receiver holds that worker alive at a higher incarnation than the update's, the `Ack` it answers with carries its own record of the worker, before the updates it spreads, however often it has sent that record before. A helper corrects the requester the same way with the `Ack` that it forwards, and it applies the target's `Ack` before it forwards it, so that a refutation in there goes along. A `PingReq` about a target that the sender suspects carries that suspicion first. Corrections fill at most half of an `Ack`'s updates. So a worker that missed a refutation learns of it from the first worker that answers it and knows better, as long as it still spreads the suspicion or the death, or asks about the suspicion (below). A worker that holds the other at the same or a lower incarnation corrects nothing. All of this is the same over a relayed link (section 9.8), which carries the messages unchanged.

**Asking while suspecting.** The `gossip` of every `Ping` a worker sends as a probe begins with up to two of its running suspicions that it no longer passes on as rumors, those it put to a worker longest ago first, each an ordinary suspect update with an accuser of the suspicion; the probed worker itself is left out, since it gets its own record. A worker that holds the suspect alive at a higher incarnation answers with that record first in its `Ack` (corrections, above) and does not take the suspicion in, so the suspicion ends at the worker that asked; one that holds the suspect at the same incarnation takes the suspicion in, as any it hears. With `k` such suspicions running, each is put to the worker probed at least once every `ceil(k / 2)` probes: a worker whose probes reach workers that hold the refutation learns it within that many of its probes, one a round unless its health score spaces them, and the suspect itself, which it probes within one pass over its view, always answers with its own record. A refutation thus reaches the workers that accused, not only those it meets by chance. It costs no message, and its bytes are bounded: a probe carries at most two such updates, in place of as many rumors within the 16 updates a message holds, and none while the worker suspects nobody or still passes its suspicions on. They are updates of the `gossip` field as any other, so a worker of an earlier version answers them as it answers any gossip.

**Asking before a verdict.** When a verdict is due after one more round of progress, the worker asks the verdict's witnesses that it holds alive: it sends each of them a `Ping` whose `gossip` carries the suspicion. A witness that holds the suspect alive at a higher incarnation corrects it in its `Ack`, and the suspicion ends. The worker asks once per suspicion and count, and the verdict does not wait for the answers: without one it falls in the same round as if nobody had been asked. Verdicts that are due in the same round share these pings, so a worker sends at most three of them per round; each carries up to as many suspicions as any message carries updates, and suspects that find no room are not asked about.

**Reach.** A worker with too few others to hear gives no verdict, so it needs another answer about the workers it has lost. It is on the **small side** of its view of `n` workers when, for more of its own rounds than a suspicion waits at most (the rounds above with one accuser, `6 × 4 × max(1, log10 n)` with each factor rounded up as there), it took fresh heartbeats of fewer different workers than a verdict needs witnesses, and no worker came into its view. Another worker is **out of reach** for it when it is dead, left or unknown, when the worker itself is degraded (below), or when the worker is on the small side and did not hear that other one in those rounds. A worker that was degraded, and hears others again, stays as one on the small side that heard only those since, until it heard as many different workers since as a verdict needs witnesses: it may hear one again before the clock puts it on the small side, and decides nothing all the same. In a view of two workers there is no small side and degradation says nothing about reach: there the verdict always follows.

So every worker that another one hears nothing of ends for it in a verdict or out of reach, after a bounded number of its own rounds: at most 28 in simulated groups of 2 to 9 workers in every split and every crash of some of them, and 5 for two workers cut off from 298. Reach is local and changes no view: a worker out of reach stays in the view, nobody else is told, and it is in reach again as soon as enough workers are heard. It says when waiting for others is in vain (section 7.5, candidate rules 4 and 7). It never lets another worker take over: only a verdict does.

**First members.** The first members of a suspicion are the workers that were in the view when it began, after the message or the round that began it was handled, and that still are, the worker and the suspect included. A worker that comes back after it left the view is a newcomer. Only first members count as accusers. The verdict is also due once the worker has run the rounds above for `n` equal to the number of first members. The worker then checks the suspect: with one probe if the accusers are enough for that `n`, with two in a row otherwise. The nacks have to come from as many first members as `n` workers need witnesses; if that is none, one nack of any worker is needed while the view holds another worker that is not suspected. So workers that join during a suspicion, such as the replacement of the one that was lost, cost its verdict one probe at most, whatever their number, and give a worker that is cut off no vote over the others.

A newcomer takes a suspect that its first list names into its view, as suspected. The suspect may not know the newcomer yet, so the newcomer always checks it with two probes before it declares it dead. An update in `gossip` that says that a worker is dead or left is recorded and passed on even if the receiver never knew that worker.

**Passing on a refutation.** Every update a worker learns is a rumor that it passes on in the `gossip` of its later messages, a bounded number of times. Refutations go first, then suspicions, deaths and departures, then the rest. An alive update with a higher incarnation than the receiver holds goes as a refutation if the receiver held the worker suspected, whatever its metadata or start: a worker refutes with the metadata it has now, and a change of it, which spreads with the rest, may not have reached the receiver yet. It goes as a refutation too if it is of the **same start** as the receiver's record, the same address and the same `start` entry or none on both sides, and the receiver held the worker dead, or heard it suspected or declared dead within the shortest wait of a suspicion: `suspicion_mult × max(1, log10 n)` rounds of its own, rounded up, with `suspicion_mult` 4 by default and `n` the size of its view when it heard it. A suspicion that waits longer for confirmations still spreads only from the workers that hold it, and each of those corrects it (below); a longer window would only give a worker that raises its incarnation often more room. Any other alive update goes with the rest: a new start over a death held is a rejoin after a real crash, and goes behind the failure news of the workers still down. A worker that hears a suspicion or a death of a worker that it holds alive at a higher incarnation, of the same start, passes on its own record of that worker as a refutation, unless it already does; it does so once per incarnation of the record, so stale copies keep no refutation ahead of failure news. Such a late accuser is corrected all the same: it asks (above). A worker that raises its incarnation with nobody accusing it gains no room in others' messages. This does not make a refutation as fast as what it answers: outside the workers that heard an accusation it travels as plain news. In `noxerve-sim`, with one worker in eight starved, of the workers that keep up and suspected an incarnation, those that hold its refutation 16 rounds after it was made are all at 300 workers, 99% at 1,000 and 70% at 3,000 (50% at 3,000 if only a worker that holds the other suspected or dead passes a raise on first).

**Restarting with the same key.** A worker that starts again with the same peer key has the same worker id and starts at incarnation 0, while the others may remember its earlier life at a higher incarnation, alive, suspected, dead or left. The membership it receives when it joins names that earlier life; the worker takes the next incarnation above it, as for a refutation, and its alive update at that incarnation brings it back into every view, with its new address and metadata. The view keeps the records of dead and left workers until the worker has observed 240 fresh heartbeats of other workers since, counted from the burial of the start the record names, so that older gossip cannot revive them and the burial of an earlier start at the same incarnation forgets no later one; a restarted worker is admitted again within that time as after it. The member list (planned, below) keeps them longer, as tombstones, until the worker id is removed by agreement (planned), so that no list of any age revives them. When it joins, the worker that admits it closes at once every other link it has from the same worker id with another incarnation in its hello: those lead to the earlier start, which is gone (section 9.7). Of two records of one worker that name different starts in their `start`, the record of the start that comes after (section 2.5) wins, whatever the two incarnations: so a suspicion, death or departure of an earlier start that comes late never ends the later one, which stays in the view, is probed, and is declared dead itself if it dies. Records that name the same start, or of which one names none, go by incarnation and status as above.

**The member list (planned).** Workers compare their lists by [reconciliation](foundations.md#r14-reconciliation) in place of `Sync`, so that only the records that differ cross. A record of the list is an update without a suspicion or an accuser. Of two records of one worker that name different starts, the record of the start that comes after (section 2.5) wins, whatever the two incarnations, as in the view, and a record that names no start counts as start 0, so that the list stays one order; of one start, the larger incarnation wins; of one incarnation, `Left` over `Dead` and `Dead` over `Alive`; of one state, a tombstone (below) over the record it was; and of records that differ in address or metadata alone, the one whose strings have the larger fingerprint, 61 bits of their BLAKE3 hash, then the larger strings. Every record will be signed: an `Alive` or `Left` record by the worker it is about, a `Dead` record by the worker that gave the verdict, and a list takes no record whose signature does not verify. So no worker makes a record that wins over another worker's own of the same start and incarnation, and no correct worker makes two of them that differ in their strings, as one start takes a new incarnation for new metadata. A worker that restarts, also with an empty data directory, names its new start in its record, which wins over every record of its earlier life at once, whatever their incarnations, so a list that is wired to the view gives the restarted worker no false suspicion. A worker forgets a worker that is dead or left by keeping a **tombstone**: the record without its address and metadata, except its `start`, which wins over the record it was, over every record of an earlier start, and over every record of its start with an older incarnation. The tombstone keeps `start` because a verdict is on one start (section 7.5, lifetimes): a voter that hears of a death by its tombstone alone takes it on that start, and a tombstone without one would end no lifetime. So a list of any age, also one of a worker cut off since before the verdict, brings no forgotten worker back alive; only a later start or a new incarnation does. A tombstone goes when the worker id is removed for good by agreement (planned); until then each costs a copy about 80 bytes. To the view, a tombstone is a `Dead` or `Left` update like any other: about a worker the view knows, it changes the status and incarnation and keeps the address and metadata the view knew; about one it does not know, the view records the worker out of the view with an empty address, which no link uses. The view forgets both after 240 fresh heartbeats, as above, while the list keeps the tombstone.

**Merging after a partition.** A worker that declared another worker dead, or heard it declared dead, while that worker was in its view, keeps it as **lost** for 3,600 of its own rounds. About five workers of each view (the membership's `observers`), chosen for each lost worker by a fixed hash of both worker ids, try it again every 10 rounds, starting at a round also given by the hash; a worker makes at most one such attempt per round. The attempt is a `Ping` to the lost worker's last address whose `gossip` carries the dead record and the sender's own alive record. A lost worker that is alive refutes the dead record with a higher incarnation, and its `Ack` brings it back into the sender's view. In the other direction, a `Ping` from a sender that the receiver holds dead or left is answered with an `Ack` that carries that record first, so the sender refutes it as well. When an `Ack` brings its sender back into the receiver's view, the receiver sends it its full list (`Sync` with `reply` set), and the two lists merge, as below. A lost worker that comes back, or whose record is forgotten, is no longer lost; one that does not answer is tried until its 3,600 rounds have passed, and is then forgotten as lost.

An update in a `Sync` list applies as an update in `gossip` does, with one exception: a dead record about a worker the receiver holds alive is applied as a suspicion of that worker by the list's sender, if it is of the start held at the same or a higher incarnation, or of a start that comes after it at any incarnation (by start first, as above). A suspicion of a later start is one of that start, and names it. After a partition, each side's list declares the other side dead; taken as suspicions, those records are refuted by the workers that are alive, while a worker that is truly gone is declared dead by the usual verdict. Dead records in `gossip` apply as they are. No timer decides any of this: lost workers are tried in the worker's own rounds, and a merge completes as soon as the links carry messages again, if the partition ends while some worker of one side still keeps a worker of the other as lost. A side that has forgotten the other after its 3,600 rounds (`lost_rounds`, about an hour at the default pace) does not try it again: the two sides stay two groups, each placing the same keys, until a worker of one side restarts and joins through an address of the other. In `noxerve-sim`, two halves of 1,000 workers kept apart until each declared the other dead hold one view again 26 rounds after the partition heals, and a single worker cut off alone, 26 rounds after (10 and 6 rounds at 50 workers).

A worker cut off from all the others gets no answer to its probes. Once it holds against itself the evidence that the others need to suspect it, it is **degraded**: one of its probes ended with neither an ack nor a nack, and no fresh heartbeat came since it was sent; when there is no helper to ask (a view of two, or every other worker suspected), `alone_misses` (3) direct probes in a row went unanswered. A verdict of the others on it waits for at least `suspicion_rounds` rounds more after their suspicion, so a worker cut off is degraded before any of them can declare it dead. This evidence does not wait for the worker's local health score: after a whole round in which it heard nobody, it probes every round; a probe during which nobody was heard asks its helpers once the direct phase of a healthy worker is over, and counts as unanswered once their nacks would have come to a healthy worker. Only the round of the cut itself is lost to the score: a worker cut off just after an answered probe cannot tell that round from a calm one, so it waits for a whole round in which it heard nobody before it probes every round, and finds it out up to one round later than a healthy worker would, still no later than the others' first verdict. It stays degraded (`Worker::is_degraded` in the reference implementation) until it hears a fresh heartbeat: it accuses nobody and keeps its view, while the others may declare it dead. It still computes placement over that view. Being degraded is a hint for routing and for the program's health, never a guard: work that must not run on both sides of a partition takes a hold or uses state that needs a majority.

**Replicated state across a merge.** Membership only decides who is in each view; replicated state does not take its replica sets from a view that has just merged. `map` and the other merge types (section 9.5) resume anti-entropy between the replicas each view places, and their join makes both sides' writes one state. Registers, epoch counters and holds keep their own agreed replica sets and quorums: a worker that comes back into the view after a partition, or after a restart without its data, counts as a replica of those only after it recovered its state from a quorum of the agreed set. What membership offers them is the event that a worker is back (`joined` again), its incarnation, and the list of lost workers.

A crashed worker leaves every other worker's view within `4 + 4 × max(1, log10 n) + 4 × ceil(log10 n)` rounds of `n` workers: 12 rounds, 12 seconds at the default pace, for three workers. In one or two of 100 crashes in a group of 4 to 10 workers it takes longer, by up to 6 rounds in simulation. If others join while it is suspected, the probe that they cost adds up to 4 rounds. When many crash at once, most probes ask helpers that crashed too, and it takes longer. A worker that stops normally announces that it leaves, and the others record it as left at once. Until its links close, it keeps probing the members whose links still hold frames for them, and only those (section 2.5).

### 9.3 Calls and their routing

A `call` asks the receiving worker to run its function `function`:

| Field | Type | Meaning |
|---|---|---|
| `id` | unsigned integer | see section 9.1 |
| `function` | text | `interface.function`, with the interface's short (`greet`) or full (`example:hello/greet@0.1.0`) name; or one of the reserved names `functions`, `members`, `describe` and `drop-session` |
| `args` | array of NoxDataType values | the arguments, one per parameter, in order |
| `callables` | array of descriptors, optional | the table that the arguments' callable indices refer to (section 9.4) |
| `key` | byte string, optional | route by placement, as below |
| `deadline-ms` | unsigned integer | see section 9.1 |
| `idempotent` | boolean, default false | a hint: the sender believes the call is safe to repeat. It never decides a retry |
| `any` | boolean, default false | without `key`: any worker of the group may run the call, and the receiver chooses one by load |
| `credential` | byte string, optional | the caller's credential (section 14), presented with this call |
| `credential-ref` | unsigned integer, optional | the credential's number on this connection, from 1 to 64: with `credential`, the number it is kept under; alone, a credential presented earlier under that number |
| `caller-peer` | byte string, optional | the 32-byte peer ID of the caller that presented the credential to the group, for a call that a worker passes on; ignored from a peer that is not a worker |
| `request` | byte string, optional | the call's 16-byte request id, the same for every attempt and copy of the call (below) |
| `root` | map of `worker`, `incarnation` and `number` (unsigned integers), optional | where the call's tree began: the worker, its incarnation, and the root's number among that start's roots (below); on every call between workers of one group, and on no other |
| `mark` | unsigned integer, optional | with `root`, on the same calls: the mark of the root's start as the sender knows it; every root of that start with a smaller number is closed |

A host converts each argument to the parameter's WIT type of its component and the result back to a NoxDataType value: records are maps by field name, variants and enums are `"case"` or `{"case": payload}`, `result` is `{"ok": ..}` or `{"err": ..}`, `option` is null or the value, `list<u8>` is bytes, and a `callable` is a callable. An application error is a successful call whose value is `{"err": ..}`; a failure means the call did not run to completion. `functions` is answered by NoXerve itself, with the list of the worker's functions as text values. So is `members`, with a list of the view's workers, the receiver included, in the view's order: each a map of `worker` (int), `addrs` (list of text, the worker address first), `node` (text, or null when its host did not name it), `health` (`serving`, `degraded` or `draining`) and `detail` (map of text). A client of a per-node service picks the worker on its own node from it. `describe` is answered with the service's description (section 9.9), and `drop-session`, whose one argument is a session's text `session:<n>`, closes that session of the caller's connection (below); it fails with `not-found` when the connection holds no such session. Neither is ever forwarded. The reserved names need no credential.

**Caller credentials.** A call presents its caller's credential, if the caller has one, so that the worker knows who calls (section 14.9). Its bytes cross each connection once: the sender gives the credential a number between 1 and 64 on that connection and sends `credential` with `credential-ref` the first time, then `credential-ref` alone. A new credential under a number in use replaces the old one; a sender that presents more than 64 credentials on one connection reuses its numbers, the least recently assigned first. The receiver keeps the credentials of a connection by number, reads them in the order the calls arrive, and answers a call that names a number it does not hold, or a number outside 1 to 64, with `invalid`. A call with `credential` and no `credential-ref` presents a credential for that call only, and a call with neither presents none. When a worker forwards a call, it presents the same credential on its own link, under its own number there, and sets `caller-peer` to the peer ID of the link the call came in on; so does a worker for a call to another worker of its group that it makes while it runs a call for a caller. Invocations of callables carry no credential: a callable is its own permission (section 9.4).

**Requests, roots and marks.** Every call has a **request id**, which its attempts and copies share and at which the draws that route it are taken (section 6.10). A worker that receives a call from a peer that is not a worker of its group, or makes a call on nobody's behalf, opens a **root**: the next number of its start, the numbers counting from 0 in each incarnation. The root's request id is the client's `request` when it sent one, and otherwise

```text
root-request = BLAKE3-derive-key("noxerve 2026 root request",
                   u64be(worker) || u64be(incarnation) || u64be(number))[0..16]
```

A call that a worker makes while it runs another, for that call, belongs to the other's tree: it carries the other's `root` and

```text
child-request = BLAKE3-derive-key("noxerve 2026 child request",
                    parent-request || u64be(len(function)) || function || args)[0..16]
```

where `args` is the CBOR array of the call's arguments (section 5) and `function` the name the call uses. So a call that runs again, as a retry or a second copy on another worker, makes the same calls under the same ids. A root **closes** when its call ends; a root a client opened stays open while the client's connection is open, until 256 later roots of the client on that connection have ended, since the client may send the call again on it. A start's **mark** is the number of its oldest open root, or of its next root when none is; it only grows. A worker MUST send `request`, `root` and `mark` on every call to another worker of its group, and `request` alone on a call to any other peer, and keeps, for each start, the largest mark it has received.

The receiver MUST refuse a call from a worker of the group that lacks any of the three, and a call from any other peer that carries a `root` or a `mark`. It never opens a root of its own for such a call: an effect record under that root (section 9.11) would end with the receiver's start, while the caller still repeats the call, and the function would run twice. The failure is `invalid`, given before a credential is checked, an effect key is claimed or a function runs, so nothing of the call ran, and it is never sent again, as the sender would send it alike to any worker. A worker knows a start is **over** when a later hello of the same worker names another incarnation (section 2.5).

**Routing.** A call with `key` runs on the worker responsible for the key:

```text
ranked = place(salt, view, service_id, key, number of workers in the view)
```

with the group's salt (section 6.2), the receiver's current view, and the service id's UTF-8 bytes as the domain: the same ranking that `place` gives in the placement crate; a service is not shown it. The receiver chooses by bounded loads over `ranked` (section 6.9), which is `ranked[0]` unless that worker is overloaded as the receiver sees it. Health comes before load: the receiver then moves the workers whose `health` (section 9.2) is `degraded` behind the others, and those that are `draining` behind all, keeping the bounded-loads order within each part; it reads its own health from what it announces. A call without `key` runs on the receiving worker, unless it has `any` set and comes from a peer that is not a worker of the group; the receiver then chooses among the workers of its view and itself by two choices (section 6.9), over the healthiest of them only: the serving ones if any, else the degraded ones, else the draining ones. It still runs a call with `any` itself when the function takes or returns a session (below), or when the caller is a local client (section 9.7), whose process only the receiver knows. If the chosen worker is the receiver, it runs the call. Otherwise it **forwards** the call once: it sends a `call` without `key` and without `any`, with the remaining time as `deadline-ms`, to that worker over the pooled link, and answers with that worker's reply. The worker that receives the forwarded call runs it, whatever its own view says.

**Retries.** The receiver retries by the law of `function` as its own package declares it (section 8.4), never by the call's `idempotent` flag. A function **may repeat** when its law is `read-only` or `idempotent`, or when it is `once` and names an effect key, whose records take each key once (section 9.11). If the call fails with `unavailable` where the receiver sent it, itself included, and the function may repeat, the receiver tries another worker, up to three workers in all, while the deadline allows. For a call with `key` it tries the next in the order of section 6.9, and for a call with `any` it makes a new choice by two choices among the workers not tried yet, with the draws of the next attempt. A call that a worker, the receiver included, answered with `timeout` when the receiver's own deadline for it was at most 2 ticks of its pacer away is not tried again, as every attempt shares the deadline that worker saw pass; an earlier `timeout` is the callee's own, which the function or a call it made may give, and is tried again as `unavailable` is. A `refused` attempt ran nothing, so it counts as no attempt, and the receiver tries another worker after it whatever the function's law, a `once` function's too. As every worker tried, the one that refused is never tried again, and it counts among the six workers a call chooses at most, so a call in a group whose workers are all at their limits meets six refusals at most. Its refusals feed the load of the workers that gave them, as failures do (section 6.9), so later calls go to others first, and come back to them as that load decays. **Once unknown, unknown.** Within one call, while an attempt that went out is under way, or once its outcome is not known (`unavailable` or `timeout`), every later failure that says nothing ran at its worker (`refused`, `not-found`, `invalid`, `denied`) is reported as that unknown failure, since the earlier attempt may have run. The call fails with `refused` only if no attempt of it may have run. Any other `once` function is never repeated. It goes to exactly one worker, whichever load chose, and its failure goes back to the caller, whatever the flag says; a failure by the deadline or by a closed link says that it is not known whether the call ran. A function the receiver has no law for is `once`. When it forwards a call, a worker sets `idempotent` to whether the function may repeat. A worker with functions of its own program states their laws when it registers them, and a function registered without one is `once`. A failure that is `settled` is never tried again, whatever its kind. A host refuses every change a call whose law is `read-only` attempts, and every call it makes of a function that is not `read-only`, and that refusal is definite. It travels as `invalid`, with a message that starts `read-only: `, and is never tried again.

**The last attempt.** Several workers may be lost together, such as all of one cluster, and the next in order are then as likely lost as the first. So may a worker heard a moment before. So the receiver makes the last of the three attempts at a worker that surely lives: at itself, if it may run the call and has not tried, or else at one **heard since** that attempt became due, by two choices: a fresh heartbeat of it came in a later round of the receiver's membership than the one under way then, or it answered a call after that. The last attempt becomes due when the attempt before it has failed, or when the call moves on from workers in doubt. If no worker has been heard since, and a worker of the view that the call has not tried is left, the last attempt waits and is not spent: the next such news sends it. An attempt for which no link to the worker opened never went out and does not count, up to six workers in all, of which the last is chosen in the same way; after it even a call that may not repeat goes to the next worker, for it has surely not run. Every other attempt counts, whatever became of its worker, so a call that brings down the worker that runs it meets three workers that run it at most, plus those that refused it, and not the whole group; the receiver may itself be the third. An attempt **went out** as soon as a link to its worker was open, whether or not its frames arrived: opening a link carries nothing of a call, neither on a direct link nor through a relay, and no link uses early data.

A call that may repeat fails at once when its last attempt fails, when it has chosen six workers, or when its last attempt waits and no worker of the view that it has not tried is left. Otherwise it fails only at its deadline, the `deadline-ms` that every call has, if no attempt has answered by then; while its last attempt waits, that is when no worker that it has not tried and that could run it is alive, or when the receiver hears none of them. So it is answered although any number of workers are lost together, if the receiver stays and another worker that may run it lives on and is heard before the deadline: its last attempt goes to no worker heard only before that attempt became due. It may still fail if losses go on while it is under way: if the worker of its last attempt is lost as well, after it was heard.

**Workers in doubt.** A call that may repeat does not wait for membership's verdict on a worker. A worker is **in doubt** for a receiver while the receiver's membership suspects it (section 9.2), and every other worker is while the receiver hears nobody: no fresh heartbeat of any worker has come since it sent a probe whose direct phase is over. Once every attempt of such a call that is under way is with a worker in doubt, the receiver makes the attempts that are left of the three at once, but for those at workers in doubt. It lost time to one worker, and does not lose as much again if the next is gone too. The attempts under way go on beside the new ones: the first answer is the call's, and a failure is the call's only when no other attempt may still answer. More than one worker may run the function, as its law or its effect key allows. A worker that leaves the receiver's view while a call waits for it counts as one in doubt. A receiver chooses workers in doubt last, behind all others whatever their health. That is all a doubt changes: it closes no link, accuses nobody and counts for nothing in a worker's load, so once it is over calls go to the worker as before. If every worker left is in doubt, the call stays where it is. The news of a suspicion takes the longer to reach a worker the larger the group is, so a receiver SHOULD NOT wait for it: while a call that may go to another worker has waited for a whole round, the receiver probes the worker that the call waits for with a `ping` out of turn (section 9.2), and again in each round in which nothing was heard of it. A sign of life, which is a fresh heartbeat or an answer to any call, puts the next probe off by two rounds, or by a quarter of the rounds that the call has waited if that is more. So a call of 30 rounds to a worker that is well costs seven probes at most, and none if other calls to it are answered meanwhile. This probe asks six helpers, twice as many as any other, and needs no more of their nacks: many workers may be lost with the target, and helpers among them do not answer. So the receiver suspects a lost worker after the rounds that a probe takes, whatever the size of the group and though a sixth of it is lost with the worker.

**Relays.** A call to another worker goes over a relayed link (section 9.8) when the caller has no direct one. If that link ends while the call waits for its reply, because a relay failed, the call is sent again to the same worker through the next relay when the function may repeat, up to three attempts in all, while the deadline allows; a `once` call fails with `unavailable` and is not sent again. This holds for calls with `key`, calls with `any` and calls to a named worker alike, before any retry on another worker. A `refused` answer is an answer, and the link that brought it did not end, so it is never sent again to the same worker through another relay. One that comes over the next relay, after the link that took the call before ended under it, is reported as `unavailable`, since the worker may have run the call that went first and refused only the copy. The callee's law decides, as for every retry: a call goes over one path at a time, and only a call that may repeat is ever sent over a second one.

**Draining.** A worker about to leave announces `health = draining`, waits for the group to hear it (the reference implementation waits three rounds of its membership loop), keeps answering the calls it gets until those it runs have finished or its grace time ends, and then leaves (section 9.2). Keyed calls and calls with `any` go elsewhere meanwhile, as do `peer.call-any` and `peer.call-key`; calls sent to it directly still run.

**Calls within the group.** No call of the platform interface names its worker. `peer.call-any(function, args)` sends a `call` to another worker of the same service that NoXerve chooses by two choices, and `peer.call-key(key, attempt, function, args)` to the worker at position `attempt` (modulo the length) of the bounded-loads order for `key` (section 6.9), computed over the view without the calling worker, which cannot run its own exports while it waits. The host routes both as a receiver does (section 9.3): a call that may repeat goes to up to three workers, and not to the calling one. The SDK repeats a call that failed all the same, if the component asks for it and the function's law allows it. Its payload's value MUST be a list, the arguments; its callables become the call's `callables`. `peer.broadcast` sends the same call to every other worker of the view, all at once, and collects the replies. A call with no other worker in the view fails with `invalid` without any message. Each of the three has a `-within` form that takes the caller's deadline, as the time left until it; the host ends the call by it and sends what is left as `deadline-ms`. The reference implementation takes deadlines up to a day away, refuses a longer one with `invalid`, and gives a call without one a deadline of 10 seconds.

**Sessions.** A function that returns a session (a WIT resource other than `callable`) to a peer that is not a worker of the worker's group (a client, or a worker of another service calling through `dynamic`, section 9.9) returns the text `session:<n>`; the session stays open while that connection does, and later calls on the same connection pass it as an argument to the session's methods with that text. A call that arrives from another worker of the group cannot return a session; it fails with `invalid`. The holder closes a session with `drop-session`; when the connection closes, its remaining sessions are dropped. Either way the worker learns that the holder is gone.

A hosted component runs one call or invocation at a time, in the order they arrive. While its own outgoing call waits for a reply, it runs nothing else; its host meanwhile keeps forwarding, answering membership and replicating state. In today's Rust code, a Rust program that registers functions of its own, as the examples do, runs each call in a task of its own, so its calls run concurrently; services reach NoXerve only as components ([architecture.md](architecture.md#nodes-workers-and-hosts)).

```mermaid
sequenceDiagram
    participant C as Client
    participant W2 as Worker 2
    participant W1 as Worker 1
    participant G1 as Worker 1 (wasm)
    C->>W2: call greet.greeter, key "ada", deadline 10000 ms
    Note over W2: place(salt, view, service, "ada") ranks worker 1 first<br/>and its load is within the bound
    W2->>W1: call greet.greeter, no key, deadline 9990 ms
    W1->>G1: greet.greeter()
    G1-->>W1: callable 1
    Note over W1: export 1 on the link to worker 2
    W1-->>W2: reply: Callable 0, [lent export 1]
    Note over W2: import it; export 1 on the link to the client is a proxy
    W2-->>C: reply: Callable 0, [lent export 1]
    C->>W2: invoke export 1
    W2->>W1: invoke export 1
    W1->>G1: callables.invoke(1)
    G1-->>W1: "hello from worker 1"
    W1-->>W2: reply
    W2-->>C: reply
```

### 9.4 Callables across workers

A callable always belongs to the worker that created it, and is named by that worker's id and the **local id** the worker gave it. A local id is 64 bits, and its top bit says whether the call that created the callable was `read-only`, which its owner reads it from. Between two workers, or a worker and a client, a callable travels as a **descriptor** in the `callables` table next to a value. Each side keeps, per connection:

- an **export table**: the callables it lent on this connection, by **export id**, each with the number of times it sent that export;
- an **import table**: the callables it borrowed on this connection, by the peer's export id, each with the number of times it received that export.

| Descriptor | Fields | Meaning |
|---|---|---|
| `{"lent": {...}}` | `export`, `owner`, `local-id` | entry `export` of the **sender's** export table. `owner` and `local-id` name the callable for people and grant nothing. |
| `{"returned": {...}}` | `export` | entry `export` of the **receiver's** export table: a callable the receiver lent earlier, given back in a value |
| `{"named": {...}}` | `owner`, `local-id` | a callable named by owner and local id, as replicated state keeps it; no table counts it. Only workers of the group (section 9.1) send it. |

**Lending.** To put a callable in a frame, the sender looks up its export table: if the callable is already there, it sends the same export id and counts one more sending; otherwise it adds an entry with a new export id and a count of one. A callable that the sender itself borrowed on this same connection is sent as `returned`, and changes no count. A callable it borrowed on another connection is lent as a **proxy**: an entry of this connection's export table whose invocations the sender forwards to the connection it borrowed it on. There is no third-party handoff: calls always follow the chain of proxies back to the owner.

**Receiving.** For each `lent` descriptor the receiver counts one more reception of that export in its import table. A `returned` descriptor that names no entry of the receiver's export table is an error (`not-found`).

**Names stay in the group.** Workers of the group trust a name and the law bit of its local id, since they run the same program and pass on only names their hosts gave out. No other peer names a callable, so none can make one up or clear its law bit. A worker refuses a `named` descriptor, and an invocation by name, from a peer outside the group with `denied`, before anything runs, and the peer passes back what it was lent as `returned`. A worker that puts a named callable in a frame to such a peer lends it instead, as an entry of its export table, whose invocations it sends on by name to the owner.

**Invoking.** An `invoke` frame names its callable by `target`:

| `target` | Meaning |
|---|---|
| `{"export": e}` | entry `e` of the receiver's export table on this connection |
| `{"named": local-id}` | the receiving worker's own callable `local-id`. Only workers of the group (section 9.1) may invoke by name; others get `denied`. |

`args` is one NoxDataType value and `callables` its table. `reads`, `true` or absent, says that the invocation comes from a call whose law is `read-only`. A callable runs under the law of the call that created it, so its owner refuses such an invocation of a callable created in a call that is not read-only, and of one its own program registered, with `invalid` and a message that starts `read-only: `, and runs any other as a call that reads. The top bit of the local id says the same to every holder, so a worker refuses such an invocation itself, before it sends it and before anything says whether the callable is gone, on the law bit of the handle it holds, a `lent` descriptor's included, and its own refusal is never sent again. A peer that lends a callable under a local id it made up can have only that callable of its own refused this way, and the owner checks the law again whatever the invoker did. The receiver runs its own callable (a host calls its component's `callables.invoke(local-id, args)`, async at level 2), or forwards the invocation along the proxy, and answers with a `reply`. A callable that the owner has dropped, or a target the receiver does not know, fails with `not-found`.

An invocation belongs to a call tree as a call does (section 9.3), so that what the callable does is recorded under the root of the call that invokes it, whichever worker owns the callable. The frame carries `request`, `root` and `mark` by the rules of `call`, all three between two workers of one group, where the receiver MUST refuse an invocation that lacks one, and no `root` or `mark` on any other connection. An invocation that a worker makes while it runs a call is a child of that call, with `callables.invoke` as `function` and the CBOR array of the callable's owner, its local id as 8 bytes big endian, and the argument as `args`; one made on nobody's behalf, or received from a peer outside the group, opens a root. A worker that forwards an invocation along a proxy passes its `request` and `root` on unchanged. The calls that a callable makes while it runs are children of its invocation.

**Waiting on a callable.** At level 2 a component invokes a callable with the async import `call.invoke`, wherever the callable lives, its own worker included, and the host runs a callable of its component through the async export `callables.invoke`. Each gives up the worker's instance while it waits, as a call does, so the worker runs its other calls meanwhile. A callable that calls back into a worker whose call waits on it runs there as another task, under the law it was created with, and a cycle of calls and invocations through any number of workers costs only the waits of its own calls. On one worker an invocation is a step of the chain in place, as a call is. Its path names it `callables.invoke:<local-id>`, and a host refuses a chain of calls and invocations in place deeper than 16 steps, and with `cycle` one that comes back to a function or a callable on its path. So a callable that calls the function that invoked it, on the same worker, is refused at once, and a chain through callables is bounded as one of calls is. A chain that goes to another worker does not take its path there, for an invocation as for a call. Every call and invocation in the chain takes a share of its worker's budget while it is outstanding, and all of them end by the deadline of the call at the root of the tree, which none of them can extend. Level 1's `callable.call` and the `peer` interface hold the instance while they wait, so a level 1 component that waits there on a chain that comes back to it waits until its deadline.

**Releasing.** When a side holds no more references to a borrowed callable, it removes the import entry and sends `release` with the export id and the number of receptions it recorded. The exporter subtracts `count` from the entry's sendings and removes the entry when that reaches zero. Counting receptions keeps a `release` that crosses a new sending of the same export from removing an entry that is still in use. When a connection closes, both of its tables are emptied. The exporter drops its entries, and invocations of the importer's handles fail with `unavailable`.

**Dropping.** A worker counts its references to each of its own callables: one for each export entry, one for each handle its program or component holds that came from the worker, and one, never given back, for each value stored in replicated state. When the count of a callable falls to zero, the worker frees it: a host calls the component's `callables.drop(local-id)`. Handles that a component created and kept for itself are not counted.

**Named callables.** A value stored in replicated state keeps each callable by name, `(owner, local-id)`. A worker that reads it gets `named` handles, which it invokes by name over a link to the owner. At level 2 a worker invokes a handle to one of its own callables as any other, through `call.invoke`. A named handle to one of a worker's own callables runs on that worker, as a handle of its own does, and never goes out on a link. At level 1 a worker that calls such a handle through `callable.call` gets the answer `invalid("own-callable:<local-id>")` and runs the callable itself, under the law of the call it runs. So it gets that answer only when that law is the one the callable was created under. From a call that reads it is refused one created in a call that is not `read-only`, as above, and from any other call it gets `invalid` for one created in a call that reads. A worker at level 2 that calls one of its own through `callable.call` is refused with another `invalid`, which names `call.invoke`.

### 9.5 Replicated state

A `state` frame carries one message of the declared state object `name` (`[state.<name>]`, section 8.4) between workers of the group. Each key of a map has a **replica set** (a register key's set is pinned instead, below):

```text
replicas = place(salt, view, service_id || "/state/" || name, key, k)
k = min([workers] replicas, number of workers in the view)
```

| `message` | Fields | Answer |
|---|---|---|
| `{"map-delta": [entry, ...]}` | entries to merge | none |
| `{"map-digest": digest}` | the sender's digest | `map-repair`, or nothing if the digests are equal |
| `{"map-repair": {...}}` | `delta`: entries in the buckets that differ; `digest`: the answerer's digest | `map-delta` with what the answerer lacks, or nothing |
| `{"map-hand-over": {"id": n}}` | the question's number: the sender leaves, and asks whether the receiver holds what it holds (below) | `map-held`, or `map-leaving` |
| `{"map-held": {"id": n, "digest": digest}}` | the question's number; the answerer stays; the digest of its copy, with everything merged that came before the question on the link | none, or `map-delta` and the question again |
| `{"map-leaving": {"id": n}}` | the question's number: the answerer leaves too, or does not declare the map | none |
| `{"map-get": {...}}` | `id`, `key` | `map-got` |
| `{"map-got": {...}}` | `id`, `entry`: the entry, tombstones included, or null | none |
| `{"watch-open": {...}}` | `id`: the watch, among the sender's; `prefix` (bytes); `digest`: the digest of the watcher's copy of the keys under `prefix` | `watch-batch` with `synced` true |
| `{"watch-batch": {...}}` | `id`; `entries`; `synced`: a boolean | none |
| `{"watch-close": {...}}` | `id` | none |
| `{"register-request": {...}}` | `key`; `set`: the key's replica set as the sender knows it, an array of worker ids in ascending order; `request` | `register-reply`, or nothing (below) |
| `{"register-reply": {...}}` | `key`, `reply` | none |
| `{"register-requests": [{...}, ...]}` | from a worker that leaves (below), requests of many keys, each with `key`, `set` and `request` as in `register-request` | `register-replies`, in one or more frames |
| `{"register-replies": [{...}, ...]}` | the replies to the requests of one `register-requests` that the replicas answered, each with `key` and `reply` | none |
| `{"epoch-request": {...}}` | `key`; `set`: the replica set the operation asks, an array of worker ids in ascending order, absent when empty; `request` | `epoch-reply`, or nothing (below) |
| `{"epoch-reply": {...}}` | `key`, `reply` | none |

Answers go back over the link the message came in on.

**Map.** An entry is a map of `key` (bytes), `premise` (a register tag, in the form below: the tag of the register value the write was made from; absent when it is the zero tag), `counter` (the writer's Lamport counter when it wrote), `writer` (a worker id), `incarnation` (the writer's incarnation, section 2.5) and `value` (bytes, or null for a tombstone). Merging follows [replication.md](replication.md#map-coordination-free): the entry with the larger premise wins, ordered as register tags are, then the entry with the larger tag (`counter`, `writer`, `incarnation`). A worker's counter starts at 0 at every start, rises by one at each of its writes, and takes in the counter of every entry it merges: it becomes the larger of the two. A write that names no premise takes the premise of the entry the worker holds for the key, or the zero tag. A write that names a premise smaller than that of the entry the worker holds for the key MUST NOT be applied or sent, and its caller MUST be told that it was superseded. So a write made after a worker merged another write of the same key wins over it, a write made from a newer register value wins over one made from an older value, and no wall clock decides anything. The premises named for one key MUST be tags of one register. The reference implementation names no premise yet: it sends no `premise`, and drops one it receives. A digest is 1024 bytes: 64 buckets of 16 bytes, each the big-endian encoding of a 128-bit value. A key's bucket is the first byte of `BLAKE3-derive-key("noxerve 2026 map bucket", key)` modulo 64, and a bucket's value is the XOR of the hashes of its entries, where an entry's hash is the first 16 bytes, big-endian, of

```text
BLAKE3-derive-key("noxerve 2026 map entry",
    u64be(len(key)) || key || u64be(counter) || u64be(writer) || u64be(incarnation) ||
    (0x00 for a tombstone, or 0x01 || u64be(len(value)) || value) ||
    (nothing for the zero premise, or u64be(epoch) || u64be(sequence) || u64be(writer) ||
     u64be(incarnation) || u64be(op) of the premise))
```

An entry without a premise hashes as it would if entries had none.

A worker applies a write to its own copy and sends the delta to the other workers of the key's replica set. Every worker keeps a copy of each declared map; a worker outside a key's replica set reads the key with `map-get`, asking the workers of the replica set one after another, waits up to one second for each, merges the first answer, and returns its own copy if none answers. A clock thus decides whether a read returns the replica set's value or the local one. Every 2 seconds, each worker sends the digest of each map to one worker chosen at random, so that every copy converges, also after lost deltas and when workers join.

**Leaving with a map.** A write is done once the worker that took it holds it, so a worker that leaves may be the only one that holds some entries. It hands them over first:

1. From the moment it starts to leave it MUST NOT take a write, nor merge an entry that another worker sends, so what it has to hand over is fixed.
2. It asks workers of its view with `map-hand-over`, one question for each map that holds an entry, all of them to one worker over one link. Each question has an `id` that the leaver never used before, and its answer returns it. The leaver MUST ignore an answer unless it came on the link of the question it names, and that question is its newest about the map on that link: an answer to an earlier one was given before the entries of step 3 came, and shows nothing about them. The reference implementation asks as many workers at once as a key has replicas, in the order `place(salt, others, "leave", u64be(own worker id), n)`, and the next one for each that drops out.
3. A worker that stays answers `map-held`. If the buckets in which the leaver has an entry are equal in both digests, the answerer holds them all. If not, the leaver sends the entries of the buckets that differ as `map-delta`, in frames of at most 256 KiB unless one entry is larger, and then asks again on the same link, under a new `id`. A link keeps its frames in order, so the answer to that question covers them, whatever its digest.
4. A worker that leaves itself MUST answer `map-leaving`. It drops out, so two workers that leave at once never count on each other. A start that knows that a later start of its worker passed it (section 2.5) MUST NOT answer: its worker may stay. An answer from a start that the leaver knows to be passed counts for nothing, and the leaver refuses it like its hello; it asks the worker again over a new link. An answer it gave before it started to leave stands: the entries it held then are among those it hands over itself.
5. A worker whose link closes or does not open is asked about every map again from the leaver's next membership round, up to a count of attempts (3 in the reference implementation), and then drops out, as does one that leaves the view.
6. The handover is **complete** once one worker has shown that it holds every map. It is **incomplete** once every worker dropped out, or there was none. A worker whose own join is still under way waits for its view, for the same count of requests to each address it joins through. Either way the worker then announces that it leaves (section 9.2), and closes each link once its frames are written. It tells its program which of the two it was.
7. What a leaver knows of the first sets in use is handed over too. A worker that catches up waits for an answer of each worker it asked (the catch-up), and lets a worker go once that worker announced that it leaves, so the announcement says that the leaver owes no catch-up an answer. A leaver first completes each answer it said was not complete and can complete, as its first view completes or a newcomer it waits for enters its view or leaves it, events that membership brings (a worker in its group sees each worker its join answer named enter its view or leave it by a verdict, also when it is cut off, and its view then stays the same for a round). A leaver whose own join has not finished completes none. One that still owes an answer then, as it answered that it lost its state and has not caught up, MUST NOT announce that it leaves. Its handover is incomplete, and it ends as a start that crashes ends, with its links closed. Those that asked it wait for it as for a worker that is down, which keeps what only it may know from being passed over.

No time limit decides whether the handover is complete.

**Map watches.** A watch is identified by the watcher's worker id and its `id`. A worker that receives `watch-open` serves the watch: it answers with the entries of its copy of the map whose keys start with `prefix`, in every bucket where the digest of those entries (computed as above, over them alone) differs from `digest`, with `synced` true. Then, until the watch is closed or expires, whenever an entry under `prefix` strictly changes its copy (a write, a `map-delta`, `map-repair` or `map-got` it merges), it sends that entry to the watcher in a `watch-batch` with `synced` false. A worker MAY drop a watch whose watcher has left its view or is suspected, or whose `watch-open` it has not received for some rounds of its own membership loop (the reference implementation: 10). The watcher merges every entry it receives into its own copy, as a replica does, and reports to its program only the entries that changed that copy: a value as a put, a tombstone over a value as a removal. It sends `watch-open` with its digest once per round of its own loop (every second in the reference implementation) to the worker that serves it, and moves to another when membership suspects that worker, when it leaves the view or the link to it fails, or when it has left several `watch-open` in a row unanswered (the reference implementation: 3).

The watcher's worker chooses the serving worker by placing `prefix` as a key of the map: itself if it is one of the `k` workers placed first, else the first of those it has not left for not answering, else the first such worker of the whole ranking. A **cursor** is the CBOR map of `name`, `prefix` and `entries`, the watcher's copy, in the form of entries above; any worker serves it, by its digest.

**Register.** Each key is a register (ABD, section 7 and [replication.md](replication.md#register-leaderless-quorum)) kept by its replica set, with majority quorums. `request` and `reply` carry the messages of the register's state machines:

| Message | Fields |
|---|---|
| request `{"query": {...}}` | `id` (`incarnation`, `op`, `attempt`), `epoch` |
| request `{"recover": {...}}` | `id`, whose incarnation is the recovering replica's |
| request `{"prepare": {...}}` | `id`, `epoch`, `ballot`: a tag |
| request `{"store": {...}}` | `id`, `epoch`, `tag` (`epoch`, `sequence`, `writer`, `incarnation`, `op`), `value` (bytes or null), `lineage`: an array of tags, absent when empty |
| request `{"freeze": {...}}` | `id`, `epoch`, `ballot`: a tag; `to`: the set the key grows to, an array of worker ids in ascending order |
| request `{"seal": {...}}` | `id`, `epoch`, `ballot`, `to`, `tag`, `value`, `lineage` |
| request `{"install": {...}}` | `id`, `epoch`, `tag`, `value`, `lineage`; `adopted`: a bool, absent when false |
| request `{"finished": {...}}` | `id`, `ballot`: a tag. A notice: no reply |
| reply | a map of `id`; `incarnation`: the replica's; `recovered`: an array of maps of `worker` and `incarnation`, absent when empty; `from`: the set that the replica's pin grew from (below), absent for a first set; `answer` |
| answer `{"query": {...}}` | `tag`, `value`, `lineage`; `adopted`: a bool, absent when false; `promised` and `finished`: tags, each absent when it is all zeros; `moving`: the set a growth the replica promised moves to, absent when none |
| answer `{"record": {...}}` | `unresolved`: whether the replica recovers itself, absent when false; `record`: all it holds of the key, a map of `epoch`, `promised`, `tag`, `value`, `lineage` and `adopted`, these last four as for a register never written if it holds a seal record, whose value is the one that counts; `set`, its pin, and `from`, the set that one grew from; `awaiting`, a bool; `moving`; and `sealed`, its seal record, a map of `ballot`, `to`, `tag`, `value`, `lineage` and `adopted`. All but `epoch` and `value` are absent when zero, empty or false |
| answer `{"promise": {...}}` | `tag`, `value`, `lineage`, `adopted` |
| answer `{"rejected": {...}}` | `above`: a tag |
| answer `{"fenced": {...}}` | `epoch` |
| answer `{"pinned": {...}}` | `set`: an array of worker ids in ascending order |
| answer `{"moving": {...}}` | `to`: an array of worker ids in ascending order |
| answer `{"sealed": {...}}` | `ballot`, `promised`, `to`, `tag`, `value`, `lineage`: the replica's record of a seal, with the largest ballot it promised; `adopted`: whether it copied the record in a recovery, absent when false |
| answer `{"stored": {}}`, `{"recovering": {}}`, `{"awaiting": {}}` | |

A client numbers its operations within its incarnation (section 2.5) (`op`), never repeating a number. A request id carries both, and `attempt`, which an operation raises each time it starts a new phase over; so a reply to a request of a client's earlier start, or of an earlier attempt, never matches one of its present operations.

A tag is a map of five unsigned integers. `epoch` and `sequence` form its stamp (section 7.1); `writer` is the worker id of the client that made it; `incarnation` and `op` are those of the operation that made it. A tag therefore names one write: a client MUST make every tag with its current `incarnation` and the operation's `op`, so that two writes never share a tag, also when a client restarts with no memory of the tags it used, or runs operations at the same time. Tags are ordered by `epoch`, then `sequence`, `writer`, `incarnation` and `op`.

A value's **lineage** is the tag under which the value was first stored (its **origin**), then, for a value a round of Paxos made (below), the lineage of the value that round found, newest first, at most 8 tags. A write's lineage is its own tag; a register never written has an empty lineage and the zero tag as its origin; a value stored again keeps its lineage.

**Register replica set.** Each worker keeps its **universe**: the set of every worker it has seen in a view or in a `set`, which only grows. A worker with a data directory MUST store its universe whenever it grows, before it uses it. While it cannot, its replicas and voters that are not pinned yet answer `recovering`, and it answers no question for its pins. A register key first used is placed on

```text
replicas = sort(place(salt, universe, service_id || "/state/" || name, key, k))
k = min([workers] replicas, number of workers in the universe)
```

1. A replica keeps a **pin**, empty at first, with its state. Every `register-request` names a `set`.
2. A replica pinned to a set answers a request that names another set with `pinned` and its pin, and changes nothing, except as the growth rules below say.
3. A replica with an empty pin that does not await an install adds the request's `set` to its universe and, for `query`, `prepare` and `store`, and for `freeze` and `seal` if it is in the request's `set`, computes the key's replica set as above. If it differs from `set`, the replica answers `pinned` with the set it computed and changes nothing; otherwise it pins `set`, with the change the request makes.
4. A worker one of whose operations on a key completed on a set `S` keeps `S` as the key's set while it runs, and a replica of it with an empty pin answers a request that names another first set with `pinned` and `S`, in place of the set it would compute. If its replica is pinned to another first set and holds neither a tag above zero nor a seal, it changes its pin, to `S` as a replica outside `S`, which holds nothing and names `S`, if `S` does not hold it, and as rule 5 says otherwise. It stores that pin before it answers again.
5. A replica that answered `pinned` to a request whose `set` holds it, with an empty pin or while it is on a first set and holds neither a tag above zero nor a seal, SHOULD ask the members of `set`, as a recovery does (below), whether the key is on it. It pins `set`, with what it read, once a quorum of `set` belongs to it without this replica, and never otherwise. A replica that holds a value or a seal stays on its set, as an operation on that set may have counted it.
6. A client sends an operation to, in this order: the set a replica last named for the key; the set its own replica of the key is pinned to; the key's replica set over its universe. Before an operation, a client grows a set that holds fewer than `min([workers] replicas, number of workers in the set or in its view)` workers (below). When an operation ends naming a set, the client adds that set to its universe and goes on there with the same operation, its `op` unchanged and its `attempt` raised.
7. A client counts, in each phase, the replicas that answered `pinned`, `moving` or `awaiting`. A `pinned` answer with `from` and a set that strictly holds the operation's ends the operation at once, and it goes on on that set, since the growth that reached it was decided, and nothing completes on the old set. Otherwise the operation ends once the replicas that did not so answer can no longer form the phase's quorum, or, at its next round at the latest, if one answered `moving`, or named a set that does not lie within the operation's and that the operation has not been on, and goes on to a set a replica named that holds the operation's set, if one did; else, for `moving`, on the same set, where its own growth adopts the growth under way; else, if every such replica named a set inside the operation's set or answered `awaiting`, to the largest set named, once every replica answered or a round passed; else to any set named, one it has not been on if it ends for that. Replicas that this operation installs (below) do not count as refusing.

A worker that starts without state learns every pin before its replicas answer (below, lost state), so an empty pin means that no worker it knew had used the key. Every quorum of a key is a majority of one set, a set only grows into a set that holds it, and a worker whose view shrank, or a side of a partition, completes an operation only if it reaches a majority of that set. Two sets can be pinned for one key only in the cases of section 13, item 26.

**Growth.** A growth of the set `S`, the key's pin, to a set `T` that holds it is an operation on `S` whose ballot is a tag, as a compare-and-set's. It first **looks** whether `T` can hold the key. It sends a look (step 1) to `S` and to the members of `T` outside `S`, and goes on only once a read quorum of `S` answered and the members of `S` that answered, with those outside it that answered anything but `recovering`, are a write quorum of `T`; or once a replica of `S` answered with a seal, since that growth may be decided. A look changes nothing, so `S` serves reads and writes as before while a growth waits, and one given up there leaves nothing behind. A growth that waits there is given up, and the operations that wait for it run on `S`, once the members of `T` that can still be ready are too few for a write quorum of `T`, because enough of them answered `recovering` or are out of the worker's view or its reach, or once enough of `S` answered `recovering` that the others are no read quorum of `S`. That is decided on those answers and on the view's changes, never on a count of rounds. A known limit is that a look waits on a new member that stays in the view and in reach but never answers until its link closes. Membership counts such a member alive while the register path to it delivers nothing, and only that link closing ends the wait. The planned links rule closes a link once it has missed a stated number of answers, counted once in the links machine, and the look then sees the member out of reach and is held up. Until that rule lands, an operation that waits for such a growth ends only at its caller's deadline, once operations carry it while they wait for a growth (planned); today nothing else ends it. Then:

1. `freeze` with the ballot and `to` = `T` to `S`, until a read quorum promised. A `sealed` answer is a promise if and only if its `promised` is the ballot. A `freeze` with the zero ballot, a tag whose fields are all 0, is a **look**. A replica pinned to `S` that sealed nothing answers it as `query`, and promises nothing. It handles any other as `prepare` and, if it promises, records `to` as its **moving** set; while it holds a moving set, it answers `prepare` and `store` with `moving` and that set.
2. Among the promises and `sealed` answers, the operation takes the `sealed` record with the largest ballot, if any. Its `to` replaces `T`, and its value is the one to seal. Otherwise it takes the value with the largest tag found. It sends `seal` with the ballot, `T`, and that value under its own tag and lineage, to `S`, until a write quorum answered `stored`. A replica pinned to `S` whose promise is not above the ballot promises the ballot and keeps a **seal record**, in place of any it had, which holds the ballot, `T`, and the value with its tag and lineage. It stays pinned to `S`, and keeps the value it held. Otherwise it answers with the record it has, or `rejected` with its promise if it has none.
3. `install` with the sealed value to `T`, until a write quorum answered `stored`. The growth then ends, naming `T`.

In every phase of steps 1 and 2 the operation keeps, for each replica of `S`, the ballot of the last seal it knows of, from `stored` answers and from `sealed` answers without `adopted`. Once a write quorum of `S` sealed under one ballot, the growth is decided. The operation MUST go to step 3 with that seal's `to`, value, tag and lineage, and MUST NOT send another ballot. Otherwise, rejected in step 1 or 2, it bids again or waits by the rank of the proposers, as every operation whose phase gets `rejected` (below), with these differences. A `sealed` answer that is no promise counts as a rejection, after which the operation looks before it bids, while one that is a promise and comes during step 2 changes nothing; it polls with a **look**, `freeze` with the zero ballot, instead of `query`; and of the polls that find the round unresolved it counts only those in which no replica shows another promise or another seal than in its answer before; it MUST bid after 3 of them in a row, whether the proposer it waits for still runs or not. A worker SHOULD run one growth of a key at a time, and let its other operations on the key wait for the set it gives.

**Only an install moves a replica to another set, and it clears everything that belongs to the old one**. That is the seal record, the moving set and the promise. A seal moves nothing, since the growth it belongs to may never be decided; and a `freeze` or `seal` of `S` that reaches a replica of `T` changes nothing and gets `pinned` with `from`, like any request of `S`.

A replica pinned to `S` with a seal record answers `query`, `prepare` and `store` with `moving` and the record's `to`, as the growth may be decided, and the new set in use. It answers every `freeze`, a look included, with `sealed` and its record, after raising its promise to the freeze's ballot if that is larger; and `seal` under the record's own ballot with `stored`, unless the record is adopted. A replica answers a `freeze` or `seal` whose `to` does not strictly hold its pin with `pinned`, and changes nothing, as no growth goes from a set to itself.

A replica answers `install` before the pin check. With an empty pin, a pin strictly inside the request's `set`, or while it awaits the install, it takes the value, tag, lineage and `adopted`, pins `set`, keeps the request's `from` with the pin, clears its seal record, its moving set and its promise, stops awaiting, and answers `stored`. With a pin equal to `set` or holding it, it answers `stored` and keeps what it holds; if its pin is equal and a first set, it keeps the request's `from` with it, and takes the value if its tag is larger. Otherwise it answers `pinned`. A replica that recovers (below) takes nothing, and answers `recovering`.

A replica of `T` that missed the install answers other requests for `T` with `pinned` and its old pin, or with `awaiting`. It has answered nothing on `T`, so it may start from any state that a replica of `T` held. An operation that has an answer with `from` from a replica of its set sends each of them `install`, under an `attempt` of 2^32 − 1 that no phase uses, with the largest tag such an answer reported, its value and lineage, and `adopted` true, again every round until it answers `stored`, and then asks it again.

**Replica rules.** A replica keeps its `epoch`, the largest ballot it **promised**, the `tag`, `value` and `lineage` it holds, `adopted` (below), its pin and `recovered`, for each replica that recovered from it, the latest incarnation it recovered in; all start at zero, empty or false, and the value at null. It also keeps **finished**, the largest ballot it was told is over, in memory only: zero at every start, and never stored. It never replies to `finished`. It raises its finished to at least `ballot` only if it is not recovering, it is pinned to the set the notice names (or the notice names none), and `ballot` is at most the larger of its promise and its tag; otherwise it ignores the notice. A notice from another view of the key, or of a ballot it never saw, would have waiting operations bid against a round that still runs, while a round that ends was promised by a read quorum, and so by a replica of every quorum a waiting operation polls. Every reply carries the request's `id`, the replica's incarnation, its `recovered` list, and `from` if its pin has one. Of `recovered` a replica keeps only the workers of the sets it may answer for, which are its pin, the set that one grew from, its moving set and its seal's. The worker keeps every loss it knows of once, stored, and a replica takes from there what concerns a set before it first answers for that set. A replica answers `recover` by first setting `recovered[sender]` to at least the request's incarnation, stored, then with `record`, whatever its pin is (below, recovery); but while its worker has not caught up, or the replica is not pinned and its worker has not heard enough of the request's set since it lost its state (below, unheard workers), it answers `recovering`, as it does every other request. A replica that awaits an install answers every other request but `install` with `awaiting`. It answers any other request whose `epoch` is below its own with `fenced` and its epoch, and otherwise takes the request's epoch, then:

1. `query`: answers with its tag, value, lineage, `adopted`, promise and finished.
2. `prepare`: if `ballot` is above its tag and not below its promise, promises it and answers `promise` with its tag, value, lineage and `adopted`; otherwise answers `rejected` with the larger of its promise and its tag. An equal ballot is the same operation's (a tag names one operation): a resent prepare is promised again.
3. `store`: if `tag` is below its promise, and is not the tag it holds or is that tag held `adopted`, answers `rejected` with its promise: a copy adopted in a recovery was not stored here before the promise, whose round may not have seen it. Otherwise it takes the tag, value and lineage if the tag is above its own, sets `adopted` to false if the tag is now its own, and answers `stored`. A store of the tag it holds changes nothing else: that tag names the write it holds, so the value is the same.

**Operations.** A read or a write runs as ABD ([replication.md](replication.md#register-leaderless-quorum)): a write picks a tag above every tag and promise its query quorum reported. A compare-and-set runs as a round of single-value Paxos with the tag as ballot: `prepare` to a read quorum, then `store`, under the ballot, of the new value with the ballot and the found lineage as its lineage, or of the value found, with its lineage, if it differs from the expected one. A write quorum **reported** a tag when a write quorum of answers carry it with `adopted` false; a write-back is awaited only if a write quorum did not report the tag found or the operation stored something before. A read that a write quorum answered after its query stores nothing. A round that a read quorum promised and that ends without storing under its ballot, because a write quorum reported the value found or in a conflict, sends `finished` with its ballot to the set, so that an operation waiting for the round sees it end. A client counts at most one answer per replica in each phase, drops an answer from a replica whose incarnation is below one that a reply of the same operation names for that replica in `recovered`, and counts `recovering` as no answer.

An operation whose phase gets `rejected` goes on as a round with a ballot above every tag and promise seen, unless the ballot that refused it belongs to a proposer ranked above it: then it waits for that round. Proposers are ranked by the order placement gives the key's replica set, then by `writer`, `incarnation` and `op`. A waiting operation sends `query` to the set once per tick of its client's loop. When a read quorum shows a promise above the ballot it waits for, and above every tag and finished ballot shown, of a proposer ranked above it, it waits for that round instead. Otherwise it prepares when a read quorum shows a tag or a finished ballot at or above the ballot it waits for, or a promise above it, or after 3 ticks that showed the round unresolved. When a round of an operation that stored its own value before is promised, the operation decides from the value found, `f`, and its lineage: if `f` is older than every value it stored, or the lineage reaches a tag older than all of them before meeting one, none took effect, and it decides afresh; if the lineage starts with one of its values, it stores that value again; if the lineage meets one further on, it took effect: it stores `f` again under its ballot and returns that it took effect; otherwise it fails with `failed`: it may or may not have taken effect. The vectors in `spec/vectors/register.json` give a replica's answers.

**Storage.** A worker with a data directory MUST store a replica's state above, and the state of the key's epoch counter replica (below), on stable storage before it sends a reply that follows from a change to them, and reads them back when it starts. One decision at a time per key: the replica decides on a copy of its state, stores the copy, and only then puts it in place and sends the reply. A replica that cannot store a change keeps its state as it was and sends no reply. A worker without one keeps its replicas in memory.

**Leaving with registers.** A key's quorums are majorities of its set, and the set keeps a worker that left, whose replica answers nothing any more. So a worker that leaves hands over its replica role first, as it hands over its maps, and both handovers run side by side:

1. From the moment it starts to leave it takes no operation of its own program. Its replicas still answer the requests of others.
2. It hands over each key whose set, as its operations would use it (rule 6), holds it, and whose replica is not recovering. If the set without the leaver holds fewer workers than `min([workers] replicas, workers in the set without it or in its view outside the set)`, the set first grows by the growth rule below, to the set and the workers in view that placement ranks first for the key, with the leaver counted out. The leaver waits for that growth until it ended, held up or not, since the newcomers must catch up.
3. Then it reads the key on its set, as an operation reads (below), but sends nothing to its own replica, which therefore counts in no quorum. The read takes a read quorum of the others and stores the value it found on a write quorum of the others, and installs it on those that still name a smaller set. Every write done before the leave reached a write quorum of the set, which shares a worker with every read quorum of the others, so the read finds it.
4. A key is handed over once that read completed. It cannot be once the members of the key's set other than the leaver that are in its view and in its reach (section 9.2) are no majority of the set, or once its growth failed. A growth it waits for ends for it the same way, once its old set has no majority in the leaver's view and reach, the leaver counted in. Such a key stays unavailable, as a set that has lost a majority for good does (section 13, item 27). A wait otherwise ends only on a reply, a change of the view or of the reach, or the worker's stop, and no time ends it.
5. The leave is **incomplete** if a key could not be handed over, as if a map could not. The program is told once, with the count of such keys for each register beside what the maps gave.
6. A start that a later one passed hands no key over, since its worker stays.

The keys go in parallel, up to 1,024 at a time in the reference implementation. The leaver sends its requests to each worker in batches, as `register-requests`, of at most 256 KiB unless one request is larger. The next batch to a worker takes everything queued for it meanwhile, once the link has written the batch before. The worker answers each request of a batch as it would answer it alone and sends the replies back as `register-replies`, again in frames of at most 256 KiB. A key whose set of `n` workers needs no growth costs at most one query and one store to each of the `n − 1` others, with their replies, and one install to each that names a smaller set. The store is left out when a write quorum of the others reported the tag as its own. Each request and reply takes 100 to 300 bytes besides the key and the value, as the vectors show, and each store, install and reply to a query also carries the value. So a key of 3 replicas whose value has `v` bytes costs at most 4 requests and 4 replies, about 2 KiB and `4v` bytes in all, and they share batch frames with other keys. A frame of 256 KiB thus carries the requests of several hundred such keys of small values to one worker. A growth adds its own requests (below), in the same batches.

**Lost state and joining.** A worker that starts without state, because it joins the group or because it lost its state, catches up before its register replicas answer. Until then it answers every `register-request` with `recovering`, and a worker with a data directory records there that it has not caught up. It keeps each request it answered so, for each key the last of each worker that asked, a `recover` and a look each apart from the others, and once its catch-up is stored it answers them once more, unasked; the client takes that answer as any other. Asking again only makes up for a frame that was lost. A worker has **lost its state** if its line of starts was passed (section 2.5), or if it has no data directory, or one that holds no state of an earlier start, while the `admitted` answer it joined with says that the group knew it before, by `earlier` or by listing it in `members`. It need not be in any view, as a worker that left, or that was declared dead, is known all the same. If the worker that admits it has never heard of it, and it has not either, nobody at the door can tell that state was lost; the newcomer then starts as a new worker. A worker in limbo that is admitted again (section 9.7) goes by the answer that admits it then, and that answer may know of its worker only from the admission before, of the same start. It then counts as one that lost its state and catches up, which costs that catch-up and replicas that recover, and nothing else. It waits for no answer that no event brings, and no write is lost. Telling that start from an earlier one would need every worker to keep, with each worker id it knows, the start it came from. A worker that lost its state and joins nobody asks every worker it has heard of (section 2.5).

To catch up, a worker asks the workers that its `admitted` answer listed, every worker that enters its view, and every worker in the view of one that answered in full. One question covers every register object and hold it declares, so a join costs one question and one answer per worker, and the pins cost O(n) questions for each join in a group of n, and O(n²) while a group of n forms one join at a time. A question goes as any frame to a worker does, over a link the asker holds, else over a direct link it dials, else through relays (section 9.8). One such open to a worker is under way at a time, and each question goes by a task of its own, so an open that hangs holds up the questions to that worker alone, and one that comes while it is under way is not sent. A question that nothing took is not sent. The worker stays asked and unanswered, and is asked again once a link to it opens, membership brings news of it, or the view or the reach changes, or once a relay that refused it with `busy` may have room again, as a stream of the asker through that relay ends or the connection to it closes (section 9.8, step 6). It only delays the catch-up, which ends once each worker asked has answered. The asker cannot ask fewer. That a worker that came since learns every pin from every worker it hears of before it answers or chooses, and the argument that two first sets never meet (crates/noxerve-runtime/src/machines/pins.rs), rest on this, that of any two workers that caught up one asked the other, so that a first set one of them pinned was named to the other, or was placed with it in view. A worker that asked only some workers could pin a first set of an object that another, which it never asked and which never asked it, pinned to another set. Narrowing the catch-up needs another such argument, and is not done. A worker whose answer was neither complete nor said `more` keeps the asker's last question over each link, a newer one over that link taking its place, as the questions of one asker over two links may come in another order than they went. It drops that question only once an answer over the link ends whole, or one that it cannot complete, or the link closes. A part that says `more` leaves it kept, so a part that comes late takes no push away. It answers each once more, unasked, as soon as its answer can be complete, which is once its first view is complete and no newcomer it waits for is missing from its view, and, if the answer said `lost`, once its own catch-up is stored. That **push** names what follows the last place of the answer before, or everything after `lost`. A complete answer to the asker over one link pushes the questions kept over its others at once. The asker does not ask such a worker again, and waits for the push. Questions and answers go over links that carry each frame or close, and a crash on either side closes them. A worker forgets the question it kept once the link the question came by closes, and a start keeps none; it keeps it when it learns that the asker lost its state in the start that asked, and forgets it only for an earlier start, which asks no more; the asker asks again once a link to the worker closes while another is open, the push then having no link to go by. Once the last one closed, it asks again at once while the worker stays in its view, over any way a question goes, so a relay may carry it; if nothing takes that question, it asks once a link to the worker opens, membership brings news of it, as of the relays it lists, or the view or the reach changes. One question to a worker is under way at a time, and each of these events asks once. One that comes while the question is on its way is kept for it, and if no link took that question, it is asked again at once. So no answer is waited for that no event brings, and rule 2 is untouched, as every worker is still asked, and a push answers a question asked. A worker that cannot read or store what it answers with says so, with an answer that is not complete and names nothing (below), and pushes nothing. The asker asks it again as a link to it opens or closes, as to its next start. Nothing is asked again on a timer, and no deadline ends the catch-up. It adds the universe of every answer that counts to its own, and, before an answer counts, the workers its `nearby` names to those it has seen on its node, if that node is its own, as a machine hold places over them (below, voter set). If the last link to a worker closes, it takes back that worker's answer and asks it again, unless its first view is complete (below, voter set) and the worker is not in its view. It has caught up on the pins once each worker asked has answered in full. A worker that has not caught up stores, with its mark of not having caught up and before its first question, the workers its `admitted` answer listed, and before it asks another worker, that one too. A later start that has not caught up either asks those workers as well, and waits for them as for the others, also if they are down and its own `admitted` answer lists them no more, as one of them may be the only one that knows a set. The list goes with the mark once the worker has caught up.

**A worker lost early.** A worker that goes down in its first stable round, before a worker that asked it has its complete answer, keeps that worker from catching up until it returns, or until it is replaced by a worker with its peer key and an empty data directory, whose answer says its state is lost. Until then that worker gets no hold, so a hold whose holder was the lost worker passes to no other, and its replicas take no register write that needs its catch-up. Its catch-up cannot take the answer from another worker instead. The lost worker may have stored, as a voter or a replica, a first set that no other member stored yet, and while the set's chooser and other members are down too, nothing the live workers say rules that out.

The frame `pins` carries these messages, each a map with one entry. `id` is the asker's number of its catch-up, and answers return it.

| Message | Fields | Answer |
|---|---|---|
| `{"query": {...}}` | `id`; `objects`: the digest of the objects the sender declares (below); `registers` and `holds`: their names, each array sorted, absent unless the receiver asked for them; `after`: the last place the receiver named, absent before the first; `all`: a bool, absent when false, with which the receiver leaves no pin out (below); `lost`: the incarnation the sender started in after it last lost its state, absent if it never did | `answer` or `objects-query` |
| `{"objects-query": {...}}` | `id`: the receiver of a `query` declares other objects than `objects` is the digest of, and the query has no names of which it is | `query` with the names |
| `{"answer": {...}}` | `id`; `after`, as in the query; `pins`: what follows that place (below), absent when empty; `knows`: three digests (below); `more`, `complete` and `lost`: bools, absent when false; `nearby`: a map of `node`, the sender's node, and `workers`, the workers it has seen on it (below, voter set), in ascending order, absent if its host named no node | none, `query` with a new `after`, or `workers-query` |
| `{"workers-query": {...}}` | `id`; `universe`, `view` and `losses`, each absent unless the sender asks about that list: a map of `of`, the digest of the list that an answer gave, and `ranges`, the ranges of the list it asks about (below) | `workers` |
| `{"workers": {...}}` | `id`; `universe`, `view` and `losses`, for each list asked about: a map of `of`, as asked; `now`, the digest of the list as it is by then, the view with the asker in it; and `parts`, what the list holds in each range asked about, in the order asked (below). An entry of the losses is a map of `worker` and `incarnation`, the one it started again in after its last loss of state that the sender knows of | none |

- **Places and pins.** A place is `{"register": {"name": n, "key": k}}` or `{"hold": {"name": n}}`. Registers come before holds, each kind by name, and the keys of a register in ascending order of their bytes. An element of `pins` is `{"register": {"name": n, "keys": [...]}}`, each key a map of `key`, `set`, `from` (the set that one grew from, absent for a first set) `sealed` (the set that a growth the sender sealed moves the key to, absent if none) and `unsure`; or `{"hold": {"name": n, "voters": set, "from": set, "pinned": bool, "unsure": [...]}}`, where `voters` is the set the sender's voter is pinned to, with `pinned` true, or else the set its candidate uses, unless it placed that one itself, and `from` is the set that one moved from, absent if there is none or the sender does not know it. `unsure` is there if and only if the sender lost its state, was told of this first set, and cannot tell yet whether it belonged to it. It lists the other first sets the sender was told of, and may be empty. A set is an array of worker ids in ascending order. An object for which the sender knows no pin is left out.
- **What a worker leaves out.** A worker names no pin of which it is in neither the set nor the sealed one, if so many of the set's members are in the view that `knows` gives, the asker apart, that one of them is in every quorum of the set, which is at least the set's size less half of it, rounded down. It always names a pin with `unsure`. The asker waits for each of those as well, so it misses nothing. Only a set of which more than half of the members are pinned, or not heard, can be in use, and if none of those asked names it, too few are left. So a key or a hold costs a join as many entries as it has replicas or voters, whatever the number of workers. An asker that does not wait for everyone in that view says `all`. Such askers are one that lost its state and was answered by another that did, and asks everyone again then, and one that has caught up already (below, unheard workers).
- **Parts.** An answer holds as many pins as fit in about 256 KiB, and at least one. If that is not all, it says `more`, and the asker asks for what follows the last place. An answer with neither `more` nor `complete` keeps its place as well. Its push names only what follows. The worker goes on from the last answer it gave, also when that one answered another copy of a question, which an event asked again while the first was on its way, and its view changed between, so that the copies name other pins. So the last answer to a place counts. The asker MUST take an answer whose `after` is a place it has the answer up to, none or at most the last place it has from that worker, in place of what it had after that place, and MUST ignore one whose `after` is past that last place, and ask that worker again for what follows the place it has, as the worker goes on from the answer ignored, and so would its push. Each answer so ignored causes at most one question. An answer of a start of the worker older than the one whose answer the asker holds is ignored, and asks nothing, as the newer start answers for itself. An answer without `after` so starts the pins over, while the views of the parts before it are still lists the answer waits for. Each place's pins come from one part, and the view of that part is a list the asker learns and asks the workers of, so no pin it holds was picked by a view it does not know. A view the worker no longer keeps when the asker fetches it costs one more question, as for any answer whose view is gone. The asker starts over without `after` once the worker's last link closed, or after an answer with `lost` true, as a worker that catches up itself learns older pins meanwhile. A link carries its frames in order (section 3), but the catch-up does not rely on it, nor on a worker posting its answers in the order it made them. A part that overtakes another leaves the question kept for a push, and an answer past the asker's place asks again, so the order only spares questions.
- **Digests.** `knows` has the digests `universe`, `view` and `losses` of the sender's lists. Each is the digest of the list's worker tree (below). The losses are the workers the sender knows to have lost their state, each with the incarnation it started again in after the last such loss, and their tree's entries are these pairs. The view is the one by which the sender picked what it left out, with the asker in it. An answer counts once the asker has taken in lists with these digests, those of the views of all its parts included, or its own have them (its universe, the workers it has asked and itself, the empty list). For each digest that it lacks it fetches the list, range by range (below), from one worker that gave it, and from another if the links of that one close. It records the losses that a reply names before it takes the reply in. A worker whose own first view is not complete (below) asks about no list until it is, as the workers it asks still grow until then. A reply ends the ask it answers, also once the answer that asked for it was let go, as when the asker asks everyone again. The lists it brings are taken in and count for every answer whose digests they have, so a later answer that needs the same list never waits on an ask that nothing will answer. A worker whose universe or losses have grown by then names the ones it has, and its `now` differs from `of`, so the asker fetches that list instead, which counts for the answer. A worker that answered keeps each view with the asker that its answer to that asker named, one for each part and push, and MUST answer a fetch of such a digest from it, also after its view changed. It keeps them for each asker that has a link to it, from the asker's last question that names no place. The answer to the next such question replaces them, and they are dropped as the asker's last link closes. The kept view is the digest tree of the view as it was, which shares every node with the view now but those that the changes since rebuilt, about log₂ n of them for each change, so it costs that much and no copy. The asker thus learns the very view its answer's pins were picked by, and asks and waits for the workers in it, the same workers it waited for when views did not change. A view that grew after the answer is no reason to ask again. A fetch whose view the worker no longer keeps, after the link it was answered over closed or once a later answer replaced it, finds a `now` that differs, so the asker asks that worker for its pins again, and fetches the view from another worker that gave its digest.
- **Worker trees.** The bytes of an entry of a list are a worker's id as 8 bytes, big-endian, or for a loss the worker's id and then the incarnation, each so. The **path** of an entry is the 32 bytes of BLAKE3 in key derivation mode, with the context `noxerve 2026 worker tree`, over the byte 3 and the entry's bytes; its first bit is the high bit of the first byte. The entries of a list form the crit-bit tree of their paths. An entry alone is a leaf, and two or more are a node at the first bit where their paths differ, whose **low** and **high** halves are those with that bit clear and set. So a list has one tree, whatever order its entries came in. Each digest of the tree is the first 16 bytes of BLAKE3 in key derivation mode with the same context. A leaf's is over the byte 0 and the entry's bytes. A node's is over the byte 1, its bit as 2 bytes, big-endian, the path above that bit in as many bytes as it needs, the bits past it clear, and then the digests of its low and its high half. The empty list's is over the byte 2. The digest of a list is that of its tree.
- **Ranges.** A range is a map of `bits` and `path`, which holds the first `bits` bits of a path, in as many bytes as they need, the bits past them clear. It holds every entry whose path begins with them, and `bits` 0 with an empty `path` holds them all. What a list holds in a range is the smallest subtree of its tree with every entry of the range. With at most 16 entries that part is `{"workers": {"range": r, "workers": [...]}}`, the entries in the order of their paths. With more it is `{"split": {"range": r, "common": c, "low": d0, "high": d1}}`, where `c` is the node's bit and the path above it as a range, which begins with `r`, and `d0` and `d1` are the digests of the node's halves. A fetch asks about the whole range first, and each part must check against the digest the asker has for its range, which is the one it fetches for the whole range, and the one a split named for each half. A part of entries checks if each entry is in the range and the tree of those entries has that digest; a split checks if the node of `c`, `d0` and `d1` has it. The asker then takes in the entries named, and asks about each half of a split whose digest differs from that of the same range in its own list. A part that does not check comes from a list that changed since, which the asker treats as a `now` that differs. A fetch of a list that differs from the asker's in `d` entries asks about `O(d)` ranges in each of about `log₂ n` exchanges, each part with at most 16 entries or three digests, so no frame names a whole list of any kind. A receiver MUST ignore a `workers-query` or `workers` with a range whose `path` is not as long as its `bits` need or has a bit set past them, or with a digest that is not 16 bytes.
- **Objects.** The digest `objects`, with the context `noxerve 2026 pinned objects`, is over the names of the register objects and then those of the holds, in ascending order. It covers, for each kind, how many there are, then the length of each name and its bytes, with both numbers as 8 bytes, big-endian. An asker that has caught up already (below, unheard workers) does not need the view. It stores `losses` before an answer counts.
- **Answers and losses.** An answer counts only while its sender keeps its state, as the next start has forgotten who asked, and may pin a set placed without the asker. If a catching-up worker stores a loss of state after which the worker's incarnation is larger than the one its answer came from, that answer no longer counts. It MUST ask that worker again, and MUST ignore answers from the earlier incarnation. Until the new one comes the worker counts as not heard; the sets it listed before stay listed.


A worker that receives `query` MUST, in this order, add the sender to its universe; store the sender's loss, if `lost` names one; finish storing every first pin that it accepted before; read its pins, its universe and its view, and answer. It answers for an object that it does not declare too, with the pins that its data directory holds of it, as workers with another version of the package may ask for it. If it cannot read them, or store the sender's loss or its universe, it answers with `complete` false and no pins, and pushes nothing (above). It answers with `complete` false, `lost` true and no pins while it lost its state and has not caught up, with `complete` false while its own first view is not complete (until every worker that its `admitted` answer listed is in its view or known to be dead or gone, and the view then stayed the same for a round of membership; at once for a worker that started the group), and with `complete` false while a **newcomer** other than the sender, a worker that asked it and has not entered its view since, still has a link to it. A worker started again knows no newcomer of the start before, nor whom the group holds until its first view is complete. An answer then could leave out a worker that settled meanwhile.

For each key listed, the catching-up worker takes, of the sets listed, those in `unsure` included, the largest one that grew from another; else the largest that a majority of its members listed without `unsure`; else the largest of which a majority are members that listed it, members that were not asked, members that listed any set of the key with `unsure`, or the worker itself if it lost its state, one without the worker itself before one with it; else none. For a key it takes a set for and holds no pin for, it stores a replica that knows that set and the one it grew from. If the worker lost its state, the replica is **recovering** if any set listed for the key, as `set` or `sealed`, holds the worker, or if the worker has not heard somebody yet (below); and the worker stores with it the other first sets listed. If neither is so, the worker was in no set of the key, since a set is installed only once a write quorum of the one before sealed it, and one of those lists it. If the set holds the worker otherwise, and grew, the replica **awaits** an install. Otherwise it holds nothing but the set. The worker has then caught up. Every key that was not listed starts at zero. A key that a worker that lost its state kept before is listed, since another replica of each quorum that counted it keeps the key, or is kept by a worker it has not heard. A worker that started with its state starts nothing at zero that it kept.

**Stem set (designed, not built yet).** This replaces the universe as what first sets are placed over, and the catch-up of a worker that joins (above). [foundations.md, section 8](foundations.md#8-replica-sets-and-quorum-systems) defines it, and [replication.md](replication.md#register-leaderless-quorum) gives its costs.

A **lifetime** is a worker id and an incarnation (section 2.5). For the stem, a lifetime is **over** once a certified change dropped it, or once a later start of its worker is known. That is for good. A worker that learns that a change dropped its lifetime while it still runs starts again as section 2.5 says, with the next count and with its state. The new start is a new lifetime, and its tags, request ids and hold rounds are the new incarnation's. A refutation raises only the membership incarnation (section 9.2), and brings no dropped lifetime back.

State. Every worker keeps, stored before it uses it, the **stem**, which is an epoch `e`, the set `T_e` of lifetimes, at most one per worker, the certificate of `e`, and the decree that completed each change it keeps (rule 7). At epoch 0, `T_0` is the founder's lifetime, with neither. It keeps the stems of earlier epochs too, as rules 11 and 13 say.

The **keepers** `K_e` are `place(salt, ids of T_e, "stem", t)`, spread over the hierarchy as a replica set is, with `t` the largest odd number at most `min(5, |T_e|)`. Keepers agree on two decrees per epoch, each in a **slot** of its own. `K_e` decide the change to `e + 1`, and `K_e+1` decide its completion. For each slot a keeper keeps, stored, the largest ballot it promised and the value it accepted with its ballot. A **certificate** of a slot is the `accepted` answers of a write quorum of its keepers. Each answer is signed with the keeper's peer key over the group's seed digest, the slot, and the digests of `T_e` and of the value.

**The decree of an object.** The first set of each object is the value of one single-decree Paxos, the object's **decree**, run as Vertical Paxos (Lamport, Malkhi and Zhou, "Vertical Paxos and Primary-Backup Replication", 2009). Vertical Paxos gives every ballot a configuration of its own, chosen by a master. The keepers are that master, and the configuration of every ballot of epoch `e` is `S_e`, the object's first set at `e` (rule 1), with its read and write quorums. The argument below cites four notions of the paper by name:

- **Safe at `b`.** A value is safe at ballot `b` if no other value is choosable in any ballot below `b`.
- **The fundamental invariant.** An acceptor votes in a ballot `b` only for a value safe at `b`, and two acceptors never vote for different values in the same ballot. Two values are then never chosen.
- **Complete.** A ballot is complete if a value was chosen in it, or every value is safe at it.
- **VFindSafe.** A value safe at `b` is found by reading the ballots below `b`, from the highest down. For each one it takes either a vote in it, or a read quorum of its configuration that promised above it and voted nothing in it. It stops at the first vote, whose value is safe at `b`, or at a complete ballot, where every value is safe at `b`.

The **acceptors** are lifetimes. Every replica and voter keeps, for each object it holds anything of, the state of its lifetime as an acceptor. That is its **promise**, the largest ballot it promised, and its **votes**, which hold for each epoch the largest ballot of that epoch it voted in, with that value. Vertical Paxos keeps every vote of every ballot. Within one epoch every ballot has one configuration, so, as in Paxos, the largest of them stands for the rest. Once it knows the value chosen, it keeps the **decision** instead (rule 9). A later lifetime whose worker kept its state is the same acceptor. One whose worker lost its state is a new acceptor, and a newcomer by rule 3.

**Ballots** are ordered by epoch, then as listed, lowest first:
- **`(e, 0)`**, the **first ballot** of `e`. The first uses at `e` vote in it, and so does the transfer of the change to `e` (rule 7).
- **`(e, 1, n, rank)`**, the **rounds** of `e` (rule 8). `rank` is the resolver's rank, and `n` counts its bids.

The frame `stem` carries these messages, each a map with one entry:

| Message | Fields | Answer |
|---|---|---|
| `{"query": {...}}` | `epoch`: the sender's; `heard`: the latest change it knows complete | `changes`: each certified change after `epoch`, in order, with its certificate, and its completion's if decided; and the completion of each change after `heard` up to `epoch`, in order, as far as decided |
| `{"prepare": {...}}` | `slot`; `ballot`; `base`: the certificate of the stem the slot follows | `promise`, with the value accepted and its ballot, if any; `rejected` with the keeper's promise; or `changes`, if the slot is decided |
| `{"accept": {...}}` | `slot`; `ballot`; `value`; `base` | `accepted`, signed; `rejected` with the keeper's promise; or `changes` |
| `{"changed": {...}}` | `epoch`; `change`; `certificate` | `done` with `epoch` and the lifetimes its pushes counted as taken without an answer, once the receiver did what rule 7 says |
| `{"push": {...}}` | `epoch`; for each object, the sender's reply (rule 7) | `taken` with `epoch` |
| `{"complete": {...}}` | `epoch`; the decree; its certificate | none |
| `{"resolve": {...}}` | the object; `ballot`; `epoch`: that of the configuration read; the decree that completed the change to `epoch` | `resolved`, with the decision if the receiver knows it, else its vote in a ballot of `epoch`; or `rejected` with its promise |
| `{"settle": {...}}` | the object; `ballot`; the value; the decree, as above | `settled`; or `rejected` with the receiver's promise, or with the decision it knows |
| `{"used": {...}}` | the object; `epoch` | none |

Rules:

1. **First sets.**
   - A key's first set at `e` is `place(salt, ids of T_e, service_id || "/state/" || name, key, min([workers] replicas, |T_e|))`.
   - A hold's first voters at `e` are placed the same way, with the hold's domain and the largest odd number at most `min(5, |T_e|)`.
   - Both are spread over the hierarchy as the keepers are, so that one cluster of it holds a write quorum of a first set only where `T_e` leaves no other choice.
   - These replace the placement over the universe in the register replica set and voter set rules above. Nothing is placed again because a universe grew.
   - Register rule 5 pins a first set once it is the object's decision, or once the replica votes for it.
   - A hold's voter set smaller than its count moves to itself plus the lifetimes of `T_e` that placement ranks first outside it. So a move still goes to a set that holds the one it leaves, whatever `T_e` dropped.
2. **Epochs.** Every request that names a first set names the epoch it was placed at.
   - A replica or voter with no pin whose stem is older asks the sender with `query` and takes the changes before it answers.
   - One whose stem is newer answers `pinned` with the first set at its own epoch, and `changes` from the request's epoch on.
   - A client that learns a later epoch places again.
3. **Triggers.** A keeper proposes a change when no change is open in its view (proposed and not certified), and its stem and view show one of these:
   - a lifetime of `T_e` is over, dead, leaving, or degraded (`health` `draining` or `degraded`, section 9.2). A worker that cannot store MUST announce `degraded`.
   - the members of the view that `T_e` does not hold, and whose metadata says `whole`, are at least `ceil(|T_e| / 2)`, or at least one while `|T_e| < 10`.

   A proposal does not wait for the change before it to complete. Changes follow one another, and only the votes that follow from them wait (rules 7 and 8).

   What the change does:
   - It adds those newcomers. A later lifetime whose worker lost its state is a newcomer.
   - It puts each later lifetime of a worker of `T_e` that kept its state, and is in the view, in place of the earlier one, which is no drop.
   - It drops leaving and degraded lifetimes, fewer than half of `T_e` at a time.
   - It drops dead lifetimes in any number. A keeper accepts a change that drops a lifetime as dead only if its own membership has declared that lifetime dead.

   One case remains. Keepers on a side of a partition that declared the other side dead can drop it. The decrees keep that safe (rule 8). The other side cannot change the stem until it rejoins, or a re-seed moves it (rule 12).

   A keeper learns all of this from membership, through the verdicts on lifetimes and two metadata entries (section 9.2). `stem` is the worker's epoch, and whether it knows the change to that epoch complete. `whole` is set once the worker's first view is complete.

   The first-ranked keeper in the view proposes. Another keeper proposes only while every keeper ranked above it is out of its view.

   A proposer that gets `rejected` bids again, above the promise shown, if that promise came from a keeper ranked below it or out of its view. Otherwise it waits until it learns the decision, or until that keeper leaves its view. No time ends a wait.
4. **Agreeing.** The keepers are Vertical Paxos's master, which the paper says is "implemented by a network of processors running a reliable state-machine implementation". A proposer runs one round of single-decree Paxos for a slot on its keepers:
   - `prepare` to all;
   - once a write quorum promised, `accept` to all, of the value accepted with the largest ballot among the promises, or its own value if there is none.

   Both carry the certificate of the stem the slot follows. A keeper whose stem is older takes it first, and one that knows the slot decided answers with `changes`.

   A keeper decides, stores, and only then answers, as a register replica does. Once a write quorum accepted, the proposer has the certificate.

   A keeper votes only in slots whose base stem lists its current lifetime. A later lifetime of a keeper whose worker kept its state holds the earlier lifetime's keeper state, and answers as that keeper in the slots whose base stem lists the earlier lifetime. Its promises and acceptances were stored before it answered, so they stand. One whose worker lost its state votes only once a change takes it in, since a keeper that forgot what it promised could break a round. Either way the earlier lifetime is over, so rule 3 proposes a change at once.

   A group of one or two lifetimes has one keeper. If that keeper loses its state, the group needs a re-seed (rule 12). A group whose workers keep no data directory has nothing to lose. Its worker that starts empty as the only keeper founds the group again.
5. **Telling.** The proposer sends `changed`, and later `complete`, to the lifetimes of `T_e` and `T_e+1` over the group's fan-out tree. A worker that sees a later `stem` in a member's metadata or in a request asks that member, not a keeper, with `query`. So does a worker that lacks the completion of a change up to its own epoch, once it sees a member's `stem` say that change is complete, or once a message needs that completion (rule 8). The answer then brings that completion too, so a worker that missed its `complete` learns it on its next event of either kind.
6. **Votes.** A lifetime votes at most once in a ballot, and only in a ballot whose configuration holds it. It votes in no ballot below its promise, and it stores its vote, and every promise, before it answers. No two values are voted in one ballot. At `(e, 0)` the value is fixed for every voter by rule 7. A round has one resolver, since `(n, rank)` names it. This is the fundamental invariant's second half. Rules 7 and 8 keep its first half, that every vote is for a value safe at its ballot.
7. **The first ballot.** The change to `e + 1` runs phase 1 of `(e + 1, 0)` for every object at once, as Paxos runs phase 1 for many instances at once. Like phase 1 in Vertical Paxos I, it reads every configuration down to a complete ballot, which are those of `e` and of every earlier epoch of the retained region (rule 11), in one batch per lifetime.
   - **The freeze.** A worker of `T_e` learns of `T_e+1` from `changed`, `changes` or a request. In the step in which it handles that message, it stores the new stem, and from then on it votes for no first use at `(e, 0)`.
   - **Phase 1.** Once it also knows the change to `e` complete (at once for `e` = 0), it first casts its own vote at `(e, 0)` if this rule gives it one. Then it stores a promise of `(e + 1, 0)` for every object.
     - For each object it holds anything of, it pushes its **reply** to each member of `S_e+1` but itself, batched per receiver. The reply holds the decision, if it knows it. Otherwise it holds, for each epoch `j` of the retained region up to `e` whose `S_j` holds it, its vote at `j`, if it has one.
     - Of an object it holds nothing of, it never voted, and its reply says so without a push.
     - A lifetime of an earlier stem of the region that is not in `T_e`, and runs with its state, does the same once it learns of the change. The proposer sends it `changed` too, if it is in the proposer's view.
   - A worker that is pushed to stores what it gets before it answers `taken`. A push to a lifetime that is over goes to the later start of its worker, if one that kept its state is known, and that start takes it for the lifetime. It counts as taken without an answer only once a certified change dropped the lifetime, or a later start of its worker lost its state. The pusher's `done` names each lifetime it counted so.
   - The worker answers `done` once each push was taken. After its promise it votes in no ballot below `(e + 1, 0)`, so its reply is final for every ballot below `(e + 1, 0)`. A later lifetime of a worker that kept its state answers `changed` for the earlier lifetime, from that state. One that lost its state does not answer. A worker that leaves on purpose announces it, answers `done` for each change open with it, and leaves once the change that drops it is complete.
   - **Completing.** The proposer keeps the `done` answers. The change is ready to complete once every lifetime of `T_e` answered `done`, itself or through a later lifetime, or was dropped by a certified change, or lost its state. While a later start of its worker that has not lost its state is in the proposer's view, the proposer waits for that start's answer, an event, before it counts the lifetime out. It waits likewise for a lifetime of the region that is not in `T_e`, runs with its state and is in its view, but only while a first set of the region that holds it has fewer than a read quorum of `done` answers, and only until that lifetime answers or membership declares it dead, both events. So a lifetime that is slow but alive holds no completion once every epoch of the region has a read quorum of answers. It only leaves the region unsettled for one more change, at which its answer counts. It then puts in the completion slot the decree that the change is complete, with two sets of lifetimes.
     - `R_e+1` holds the lifetimes that answered `done`, of `T_e` and of the region. Those of `T_e` that did not answer are its **out set** `O_e`.
     - `U_e` holds the lifetimes of `T_e+1` that the `done` answers name, those **not reached** by a push.

     Once the decree is decided, the proposer sends `complete` with the decree and its certificate to every lifetime of `T_e+1`. If the proposer is over first, the first-ranked keeper of `K_e+1` in the view takes over and sends `changed` again to every lifetime of `T_e` whose `done` it does not have. A worker that cannot store announces it and is dropped, and a dead one is dropped. So the decree waits for no worker that has stopped working, and for no object.
   - **The read sets.** For each epoch `j` it reads, the lifetimes of `S_j` in `R_e+1`, `P_j`, are those whose replies count. The decree fixes them for every receiver. A reply from any other lifetime counts for nothing, whenever it comes.
   - **The value of `(e + 1, 0)`.** A member `r` of `S_e+1` computes it once it knows the change complete, if `U_e` does not name it. It then holds the reply of every lifetime of `R_e+1`, its own counted. It runs VFindSafe on them, from `e` down to `j_0`, the latest epoch at or below `e` whose first ballot is settled for the object:
     - a decision in any reply gives that value;
     - else, at each epoch `j` from the top, if `P_j` is no read quorum of `S_j`, it gives none;
     - else, if `P_j` voted at `j`, it gives the value of the vote in the highest ballot;
     - else, at `j_0`, it gives **free**, since every value is safe at `(e + 1, 0)`;
     - else on to `j - 1`.
   - **The transfer vote.** If the value is a first set, `r` votes for it at `(e + 1, 0)` in the step in which it learns the decree, so before it answers anything in a higher ballot. If the value is free, `r` votes at `(e + 1, 0)` for the first use that asks it first, whose value is `S_e+1`. If it is none, `r` votes nothing there, and a round finds the decision (rule 8). A member that `U_e` names, or a later start that answers for it, computes nothing, and resolves what it needs.
   - **Settled.** `(0, 0)` is settled. `(e + 1, 0)` is **settled** for an object once `P_j` is a read quorum of `S_j` for every epoch `j` from `j_0` to `e`, and the members of `S_e+1` that `U_e` does not name hold a write quorum of it. A worker computes this from the stems and decrees it keeps (rule 11) and from placement. It does so for every object, also one that no worker holds anything of. A decree, once decided, never changes, so neither does what it settles.
8. **Rounds.** A worker that needs the decision of an object at its epoch `k`, and does not have it by rule 7 or 9, runs a round under `b = (k, 1, n, rank)` once it knows the change to `k` complete. Each `resolve` for the first set at an epoch `j` carries the decree that completed the change to `j`. A member that it reaches stores that decree first. A lifetime takes decrees in order of epoch. One that lacks a decree below `j` holds the message, asks with `query` for the completions it lacks, and takes each in order, with its transfer vote, before it handles the message, once the answer came. If rule 7 gives it a transfer vote at `(j, 0)`, it casts that vote before it answers. So a member that the decree counts as reached never promises above `(j, 0)` before its transfer vote, which settling counts on.
   - **Phase 1** is VFindSafe from `b` down, as in Vertical Paxos I. The resolver sends `resolve` for `S_k`, then for `S_k-1`, and down. Each lifetime answers with a promise of `b` and its decision, or else its vote in a ballot of that epoch. At each epoch it waits for a read quorum. Every lifetime answers, an out set's included; a later one answers from its stored state.
   - It stops at the first epoch from the top where an answer shows a decision or a vote, and takes the decision, or else the vote in the highest ballot. Where no answer at an epoch `j` shows either and `(j, 0)` is settled, it stops below `j` with every value safe. It stops at epoch 0 likewise.
   - **Phase 2.** It sends `settle` of the value found to `S_k` until a write quorum answered `settled`. If every value was safe, the value is `S_k`. That value is then the decision.
   - A member answers `settle` if the ballot is not below its promise and the value is not another than a decision it knows. It then votes, and raises its promise to the ballot. A member answers neither `resolve` nor `settle` for a lifetime of its worker that lost its state.
   - **What it reads.** A round reads down from its own epoch to the highest epoch where an answer shows a decision or a vote, or to the highest epoch whose first ballot is settled. It never reads below the object's latest settled first ballot. Each epoch it reads needs a read quorum of its first set up with its state.
   - **Batched.** Where a worker needs the decisions of many objects at once, it sends one `resolve` per lifetime of each epoch's stem set, covering every such object whose first set at that epoch holds the lifetime. Of an object it holds nothing of, the lifetime answers that it voted nothing there, without naming it.
   - A resolver that prepared drives its round to a decision. Refused, it bids again above the promise shown, unless a resolver ranked above it holds that promise. It then waits until it learns the decision, or that resolver leaves its view. Resolvers are ranked by placement of the object over the resolver's stem set, which ranks every worker, members of `S_k` or not, then by lifetime.
9. **Decisions.** A lifetime that learns the decision stores it, and from then on answers every phase 1 with it, pushes included. It may then drop its vote and promise for the object.
   - A client whose first use at `e` completed, on a write quorum of votes at `(e, 0)`, sends `used` to `S_e`, with its next request or alone. The members store `S_e` as the decision.
   - A resolver stores its decision and pushes it to `S_k`, to the object's first set at its own epoch, and to the workers that asked it.
   - A vote at `(e, 0)` of a first use that reached fewer than a write quorum before the freeze is a vote like any other. A phase 1 that finds it adopts it, and the members of `S_e` pin it. Its holders drop it once they store another decision.
10. **Joining.** A worker that joins takes the stem with its `admitted` answer (section 9.7), with the stems rule 11 keeps. It trusts them as it trusts the member list that the answer comes with, and checks each later change against the keepers of the stem it holds.

    `T_e` is marked on the member list as a bit per member, set if `T_e` holds the lifetime listed. After the list come the lifetimes of `T_e` that the list does not hold.

    A newcomer is a new lifetime, whatever its worker id. It catches up on nothing. It votes in no ballot until a change takes it in, and the replies of that change carry what it needs.
11. **Retained regions.** A worker keeps `(T_j, R_j, U_j-1)` of every epoch `j` whose first ballot is not settled for some object the group declares, down to the latest epoch whose first ballot is settled for every object, its **retained region**. Without it, nobody could tell which objects are settled there, since an object that nobody used has no state anywhere.
    - **The region catches up.** Every change reads the whole region (rule 7), so a lifetime that comes back with its state counts at the next change. Where no other change is due, a keeper proposes a **null change**, with nothing to add or drop, only when no change is open in its view, the retained region is not empty, and a lifetime of the region has come back with its state since the latest decree, is in its view, and is not in that decree's `R`. Every comeback known by then counts at that one change. This is activation in Vertical Paxos II, which activates a later ballot once its phase 1 found a complete one. Each change's first ballot is a new ballot above every one before, so no earlier decree is ever changed.
    - The region ends once its oldest unsettled first ballot is settled for every object.
    - **The audited action.** If the lifetimes never come back, one audited action, `free (j, R_j, U_j-1)`, gives up the epoch. It declares `(j, 0)` settled for every object, whatever was voted below it, and the region shrinks. This is not safe in general. It is the operator's choice, recorded as an effect record (section 9.11).
12. **Re-seeding.** No rule here moves the stem in two cases:
    - a quorum of `K_e` lost its state, or is over with no later lifetime;
    - the stem has to move on a side without a quorum of keepers.

    A component in kernel mode can then ask the service manager (section 9.10) to re-seed the group. The request names the epoch and the lifetimes to keep. The manager certifies the change with its own signature, decides its completion with every lifetime not kept in `O_e`, and records both as effect records (section 9.11). This never happens on its own.
13. **Upkeep.**
    - When a link to a worker opens again, each worker sends again what that worker has not answered of `changed`, `complete`, `push`, `prepare`, `accept`, `resolve` and `settle`. Every one of them is answered the same way twice.
    - A lifetime keeps its promise and its vote at an epoch until it stores the decision, or until a first ballot above that epoch is settled for the object. Until then a round may read it, wherever its worker went.
    - Of the stems that rule 11 does not keep, a worker keeps only the latest certificate and completion.
    - Per object, a worker keeps its acceptor state, or the decision, and nothing else. The latest settled epoch of an object follows from the retained region and placement. A worker that caches it keeps one epoch per object.

**Why this holds.** Safety is that of Vertical Paxos, whose argument needs the fundamental invariant at every vote. Rule 6 keeps its second half. Three kinds of vote keep its first half:
- A first use votes at `(e, 0)` for `S_e` only where rule 7 gave free. At `(0, 0)` every value is safe.
- A transfer vote is VFindSafe on the replies of the decreed read sets (argument A1).
- A round's vote is VFindSafe stopped at a vote, a decision, a settled first ballot or epoch 0 (argument A2).

Three arguments are this protocol's own:

- **A1. The transfer.** VFindSafe's result depends on the read quorums it reads. Where nothing was chosen below, two read quorums may show different votes, or one a vote and another none. So rule 7 fixes the read sets in the decree.
  - (a) The decree is one value, so every receiver uses the same `P_j` at each epoch `j`. A reply from outside `R_e+1` counts for nothing, also when it comes late.
  - (b) Each reply in `R_e+1` is final below `(e + 1, 0)`. Its lifetime cast its own transfer vote and then promised `(e + 1, 0)`, both before it pushed, and after that promise it votes in no ballot below it.
  - (c) A receiver computes the value only once it holds every reply of `R_e+1`. A completion means that every push of a pusher in `R_e+1` was taken, and `U_e` names exactly the receivers that a push may have missed. Those compute nothing.
  - (d) So every receiver that computes the value read the same replies, and ran the same VFindSafe. They all vote one value at `(e + 1, 0)`.
  - (e) That value is safe there. At each epoch `j` it passes, `P_j` is a read quorum of `S_j` that promised `(e + 1, 0)`. Each acceptor reports the largest ballot of epoch `j` it voted in, and every ballot of epoch `j` has the configuration `S_j`. So, as in Paxos within one configuration, the vote in the highest ballot among them is safe above it, and no vote among them means no value is choosable at epoch `j`. Where it stops at `j_0` with no vote there, every value is safe at `(j_0, 0)` (A2), and nothing is choosable in epoch `j_0` either.
  - Where some `P_j` is no read quorum, no receiver computes anything, and rounds find the decision by reading back (rule 8). Decrees never change. A lifetime that comes back counts at a later change, whose first ballot is a new ballot (rule 11).
- **A2. Settled first ballots.** Where `(j, 0)` is settled and a read quorum of `S_j` shows no vote at epoch `j`, every value is safe at `(j, 0)`, and a round or a transfer may stop there.
  - Settling `(j, 0)` needs a read quorum `P_i` at every epoch from the latest settled first ballot below up to `j - 1`. So VFindSafe at `(j, 0)` gives no "none", but a first set `v`, or free.
  - Say it gave `v`. Every member of `S_j` that `U_j-1` does not name computed `v` in the step in which it learned the decree, and voted for it there. Nothing it answered in a ballot above `(j, 0)` came before, since a lifetime takes decrees in order of epoch, each with its transfer vote, before anything that needs a later one (rule 8), a round's `resolve` carries the decree it reads, and a later change's phase 1 needs every decree up to it known (rule 7). Those members hold a write quorum of `S_j`, which meets every read quorum.
  - So a read quorum that shows no vote at `j` means the value was free, and every value is safe at `(j, 0)`.
  - This is completeness in Vertical Paxos, made a function of public facts, the decrees and placement, in place of a master's word per object.
- **A3. Objects that nobody holds.** A lifetime that holds nothing of an object never voted for it. So its reply "no vote" is true, and it is the same for every receiver, since the decree fixes who replied. Settled is a function of placement and of the decrees. So every worker computes the same answer, also for an object that no worker holds anything of, and the reports and rounds can be batched over every object at once.

From these:

- **At most one first set per object.** Two first sets would be two values chosen in the object's decree.
- **Strays.** A first use that reached fewer than a write quorum before the freeze is a vote at `(e, 0)`. A VFindSafe that finds it adopts it, and one that does not find it chose nothing there. A key is never stuck between a holder that waits for its set and members that refuse it.
- **Liveness.**
  - Changes need a quorum of `K_e` up with its state, and wait for no completion. A completion needs every lifetime of `T_e` to report, be dropped, or have lost its state. A dead worker is dropped, and one that cannot store says so and is dropped. A push to either counts as taken once it is dropped, so no single worker holds the stem.
  - A decision comes from the transfer without a question, or from one round. A round needs a read quorum of each first set it reads and a write quorum of its own, up with their state.
  - **Settling catches up.** Take an object whose latest settled first ballot is `(j_0, 0)`, and a change to `c + 1` after it. Its decree settles `(c + 1, 0)` for the object once a read quorum of each of `S_j0` to `S_c` reported to it and a write quorum of `S_c+1` was reached. Every lifetime of the region that is up with its state reports, and the proposer waits for those in its view, and one that comes back triggers a change (rule 11). So once a write quorum of each of those first sets is up with its state, and of `S_c+1`, the next change settles the object, an event, and no timer is involved.
  - **Null changes are bounded.** A null change needs a comeback since the latest decree, of a lifetime of the region that the decree lacks, and every comeback known when it is proposed counts at it. Comebacks while a change is open count at that change. So there is at most one null change per comeback, and a comeback is a verdict of membership that the worker is alive again after one that it was dead. A worker that flaps causes no more changes than it causes verdicts, and none once the region it belongs to is settled.
  - **What reaching back costs.** A change reads one batch per lifetime of the region, for every object at once, and a lifetime that holds nothing of an object sends nothing for it. A round reads one epoch per first set back to the object's latest settled first ballot. Both reach back only over epochs whose changes lost a read quorum of some first set or missed a write quorum of receivers, since the latest epoch settled for every object. That is bounded by the faults since then, not by the number of changes, and a change that finds the lifetimes back ends it.
  - **What is kept.** Per object, a lifetime keeps its promise and one vote per epoch of the region, or the decision. Per group, a worker keeps the region's stems and decrees. Its latest settled epoch per object follows from them and placement, so it is computed, not stored; a worker that caches it keeps one epoch per object.
  - An object waits where a first set it must read has fewer than a read quorum up with its state, as a register that lost a majority does, until those lifetimes come back or the audited action.

**What the model checks, and what it leaves out.** The model checker (`decree_model` in `noxerve-check`) explores every order of every message in small scenarios of at most three epochs, under these rules. It checks:
- the fundamental invariant at every vote, with "safe" computed from every vote of every lower ballot and exact quorums, a vote for a value already chosen counting as safe, since it brings no second value;
- one value per ballot;
- every transfer vote equal to VFindSafe on the decreed read sets;
- the settled predicate as computed equal to its definition, in every state, and every settled first ballot complete;
- at most one first set per object;
- that every certified change completes once nothing else is left to do, whatever is up;
- that no null change is certified without a comeback since the decree before, also where a worker flaps. At most one null change fits in three epochs, so the bound of one null change per comeback that follows from this is argued above, not searched;
- that the key stays usable while every first set keeps a write quorum up with its state, so every client that started ends, told the decision by the members it asked if their votes did not agree.

The scenarios that gate are small worlds that the search finishes, with one client, or no round, where that is enough, and each says in its doc what it covers and why a larger world adds nothing to that. The larger worlds, as the reviews wrote them, run in a deep check that searches each as far as 800 million states, at depths of about 40 to 70 steps. It fails on any counterexample, but it proves nothing past that bound, and it gates nothing. Each bug planted in these rules is found, in a world that finishes. The executions that reviews found against the earlier designs run in `outcome_model`, which still finds each of them under the design it broke. Here they run as replays, step by step, that end with one first set and the key usable. These combinations are not searched:

- Two faults of round messages in one run. One lost answer or one message handled twice is searched, each kind in a search of its own.
- Liveness after a lost answer. The link that opens again sends the message again (rule 13), which the model does not send.
- An unreached receiver beside an out set, in one finished search. No smaller form finishes. Its parts are searched apart, and the deep check and a replay run them together.
- Pushes and first uses lost or handled twice. A link that opens again sends them again, and each is handled the same way twice.
- A third round at one epoch, as a refused resolver would start, and liveness once a scenario's rounds are spent. A refused resolver bids again above the promise shown, which is plain Paxos.
- More objects than one. Batching over objects is argument A3, not searched.
- Changes beyond the scenario's chain of at most three epochs, the audited action, and re-seeding.
- Hold voter sets. The model has one register key.

Groups that formed apart keep two chains of stems; item 26 of section 13 stays open for them.

**Unheard workers.** A worker keeps the workers it has not **heard** again, and for each the keys it gates. A worker that lost its state, and has caught up, keeps the workers of its universe whose complete answer it never got since the loss, each gating every key, and stores them. A worker whose hold voter dropped its first pin keeps every other worker of its universe, and each that its universe takes in later, each gating that hold alone (voter set, rule 7). It stores nothing more for that, as the voter's stored state, pinned to nothing with a set it dropped, says that it dropped, and at each start the worker keeps them again. A set the voter only refused, pinned or not, is no drop. It asks each as it enters the view, with `query`, and stores the pins that it names of the keys it gates; that worker is heard then. One rule reads both causes. For a key, a first set of which the worker and those it has not heard for the key may be a quorum is refused. A register replica that holds no pin of the key answers a request for it with `recovering`, and a hold's voter that is not pinned answers as one that cannot vote yet (section 7.5). And a hold's voter that is not pinned grants no first set at all while a worker of the hold's scope in its view is not heard for the hold, as that one may be pinned to a set in use. A worker in its view that never answers keeps it so until relays carry the answer, or membership declares that worker dead or gone and it leaves the view; one that left the view stays not heard, and refuses only by the quorum. If the key was used before the loss, a quorum of its first set held it, so one of those was heard and named it, or the set is refused. Two workers that lost their state would wait for each other. To one of them, an answer with `lost` true counts as that of a worker that is down, and it asks again. What such an answer names is not taken, though its worker may hold a replica that it recovered since and that a later write quorum counted, and it may also leave out what it does not know yet. Its worker stays not heard instead. So every first set of which the asker and the workers it has not heard may be a quorum is refused, that key's included, and once that worker has caught up and answers in full, the pins it names are stored. What it holds is not lost, the key only waits for it. A key that no worker heard names, on a set of which the asker and those not heard cannot be a quorum, held a heard worker in every quorum that counted it, and that worker named it.

**Recovery.** A recovering replica answers every request with `recovering`, but for `recover`. It finds out which set it belongs to from the **records** of others. `recover` asks a replica for all it holds of the key, whatever set that replica is on. The replica asked records the sender's incarnation, stores that, and only then answers with a `record`; `resolved` is false if it recovers itself, and then only the set it names counts. Let `q` be `min(r, w)` of a set of `n`.

- **Decided sets.** A set that grew from another is decided. The replica takes the largest one that the catch-up, a record or a worker heard later names, `D`, also while it reads another set, and reads `n + 1 − q` others of it. If one of them was installed in `D`, the replica takes the largest tag of those installed, with its value and lineage, the largest promise, and the seal with the largest ballot, as adopted. If that seal names a larger set, it reads `n + 1 − q` others of that one too before it ends, and goes on from it if one of them was installed there. If nobody read was installed in `D`, a member of the set `S` that `D` grew from reads `n + 1 − q` others of `S` as well, and takes the tag, value and lineage that the seal with the largest ballot names; any other member awaits the install.
- **First sets.** If no set is decided, every first set that the catch-up or a record names is a **candidate**, and the replica reads `n + 1 − q` others of each. If only workers that lost their state too are missing for that, the candidate drops out if a worker outside it belongs to a larger first set. A candidate is the key's set if `q` others belong to it. It is **possible** if `q` workers may belong to it, counting the replica itself and those that have not answered. A possible candidate is the key's set as well if a replica that belongs to it holds a tag above zero or a seal, as both are stored only after a quorum of the set answered. If there is no such candidate, and one alone is possible, the replica takes it only if placement over the worker's universe and the members of every candidate gives that set, as it would for a first request; it does so once those that belong to it are `q` with the replica, or once nobody else can answer. It takes that one alone possible, whatever placement gives, also if it has more than one member and fewer than `q + 1`, and every other member belongs to it, as a set of two the key was first used on before the group grew. Every write quorum of it holds a member other than the replica, and all of those answered, so what a quorum completed on it one of them shows; and no other candidate is possible, so the replica's own vote completes no set beside it. A set of one is not taken so, as its member alone knew it (section 13, item 26). A replica belongs to a first set if it is pinned to that set as a first set, or its pin grew from it. If none is possible, the replica never belonged to the key's set. It takes none, and is one that was never pinned, whose counter recovers on the largest candidate that holds it. In every other case it waits, and keeps answering `recovering`. While it waits for others that recover themselves, the one with the smallest worker id ends first. Once everyone has answered and the replica still cannot tell, it MUST NOT take a candidate; it starts over after a request for the key, a change of the view, or another set named for the key. A worker SHOULD read the key itself then, as a client, which pins the key to one set if enough workers agree on it.

It stores what it took, `adopted` true unless the tag is zero, with the largest epoch and per replica the largest `recovered` incarnation read, and answers again. In a set that does not hold it, it keeps nothing but the set. Then the key's counter replica recovers on that set, as section 7.8 says. A replica that still waits asks again every 300 ms those that have not answered.

A replica that answers `recover` with `recovering` or with `unresolved` true, or a look with `recovering`, keeps who asked and what. For each key it keeps the last `recover` and the last look of each worker, apart, so that neither takes the other's place. It answers each once more, unasked, as soon as that may have changed, which is when its worker's catch-up is stored, when the key resolves, and whenever its worker hears a worker it had not heard since it lost its state. Asking again only makes up for a frame that was lost.

A recovery thus asks the members of the key's own sets and nobody else.

**A bound in rounds.** A worker that lost its state is restored (it has caught up, its first view is complete, nothing is unresolved and nobody unheard) within `k` ticks of its pacer once the group is **calm**. In a calm group every worker is up and past its admission, nobody starts, stops or leaves, each link opens on demand within `B` ticks and carries each frame within `d`. In the reference implementation a tick is 10 ms, `B` is 50 ticks, a membership round `P` is 100 ticks, a resend `R` is 30 ticks for a register recovery and a voter's recovery alike (3 rounds of the hold of 10 ticks), and 16 keys recover at once. With a group of up to `n` workers, `K` keys that lost their state and a key's or a hold's set grown by at most `n − 1` moves:

```text
k = (P + B + 2d)                      the membership join, sent again every round
  + 3P                                the first view: its member set stays one full round
  + (B + 2d)                          the catch-up: a question and its answer or push
  + ceil(K / 16) · (n + 1) · (R + 2d)  each key: one read per set of its lineage, and its epoch counter
  + (n + 1) · (R + 2d)                each hold: one read per set of its lineage
```

Each read ends within one resend and an answer, since every member it asks is up and linked; and a search reads each set of the key's lineage once, its first set and each set a move made, so it reads at most `n + 1` sets with the counter. A key with one first set always ends its search (first sets, above); one with two possible first sets is the case of section 13, item 26, and has no bound until the agreed stem set closes that case ([section 13](#13-open-questions), item 26). The admission itself has none either. A link that carried `joining` counts no attempt, however long it stays open (section 9.7), and that no cycle of such waits forms is what the join machine's checks show, not a count of rounds.

**Register epochs.** Each key also has an epoch counter (section 7.8), kept by the key's replica set with majority quorums and carried by `epoch-request` and `epoch-reply` frames. The epoch a register operation carries is an epoch **number** of that counter:

1. A client keeps, per key, the replica set its last operation on the key completed on, empty at first, and the largest epoch number it knows for the key, which starts at 0 and takes in every epoch it is fenced with and every epoch its operations carried.
2. When the replica set it sends an operation or a growth to neither holds that set nor lies in it, the client first increments the key's counter on the new set, and takes the number of the epoch it made. A growth needs no increment, as the grown set holds the old one and the sealed value.
3. A replica raises its register's epoch to the number of its counter's `accepted` whenever that changes. So once an increment completes, a write quorum of the new set fences every operation that carries an older number.

A worker that lost its state (above) recovers its counter replicas before they answer, as section 7.8 says.

A client's loop ticks every 300 ms in the reference implementation: an operation sends its current phase again to the replicas that have not answered, and a waiting operation polls. An operation ends after 5 seconds, increment included, though not while it waits for a growth (below). It ends with `timeout` if a majority of its set answered its current phase, since others' operations kept it from ending; otherwise with `unavailable`, and a message that names the set and its members that did not answer, as down (out of the worker's view), silent (catching up or recovering) or pinned to another set, and says that a worker gone for good is replaced by a worker with its peer key and an empty data directory. A worker that has not caught up names the workers whose answers it waits for instead. A growth runs on its own, apart from the operations that wait for it, and no time ends it, nor an operation's wait for it. Its increment ends once a majority of the set answered, or once the worker's view holds fewer than a majority of the set, the worker counted in. The growth then ends with `unavailable` and a message that names the set and its members out of the view, and so does every operation that waits for it. After its increment, a growth runs until it ended, whatever the view. Once it sealed, it alone installs the new set at once, and a worker that catches up may wait for that. An operation that waits for it stops waiting once the worker's view holds fewer than a majority of the set the growth's current phase asks, the old set or, as it installs, the new one, and ends with `unavailable` and the same message; the growth goes on.

`request` and `reply` of the epoch frames carry the messages of section 7.8. An epoch is a map of `number`, `maker`, `incarnation` and `op`; `id` is as above. A replica's `recovered` names the recoveries of the members of the key's set alone, as a quorum of a set counts its members' answers alone, so a reply never names a list as long as the group. A replica that does not know the key's set names the losses of state its worker knows of the members of the request's `set`. It takes that set for nothing else. It never adopts it as the key's set nor stores it, so a request that names a wrong set changes no replica. An asker that names a set other than the one it sends to only misleads itself, and the quorum rule covers that as it covers any answer from outside the set.

| Message | Fields |
|---|---|
| request `{"query": {...}}` | `id` |
| request `{"recover": {...}}` | `id` |
| request `{"prepare": {...}}` | `id`, `ballot`: an epoch; `since`, `bids` |
| request `{"store": {...}}` | `id`, `epoch`, `ballot`: epochs |
| reply | a map of `id`; `incarnation`: the replica's; `recovered`: an array of maps of `worker` and `incarnation`, absent when empty; `answer` |
| answer `{"query": {...}}` | `epoch`, `accepted`, `promised`: epochs; `adopted`: a bool, absent when false; `claim`: a map of `since` and `bids`, absent when there is none |
| answer `{"promise": {...}}` | `epoch`, `accepted`; `adopted`: a bool, absent when false |
| answer `{"rejected": {...}}` | `above`: an epoch; `claim`: as in `query` |
| answer `{"stored": {}}`, `{"recovering": {}}` | |

**Hold.** A declared hold (section 7.5) named `name` is carried by `hold` frames: `{"hold": {"name": name, "message": message}}`, between workers of the group. A `key` field, bytes, names the instance of a hold declared per key; it is absent otherwise, and a worker ignores a frame with a `key` for a hold it does not declare per key. Every worker in the instance's scope runs a voter, and a candidate while its program contends for the hold.

| `message` | Fields | Sent by | Answer |
|---|---|---|---|
| `{"request": {...}}` | `voters`: the candidate's voter set, an array of worker ids in ascending order; `request` | a candidate, to each voter of its set | `reply` or `voters` |
| `{"reply": {...}}` | `reply`: a voter's reply; `seal`: its signature (below); `recovered`: the recoveries the voter recorded, an array of maps of `worker` and `incarnation`, absent when empty | a voter | none |
| `{"voters": {"set": [id, ...], "asked": [id, ...], "placed": [id, ...]}}` | `set`: the voter set the voter is pinned to, a first set; empty from a voter not pinned yet that does not place the request's set, or that refused or dropped it (rule 7). `asked`: the request's `voters`. `placed`: from a voter not pinned that does not place the request's set, the set it places with it; absent otherwise. The candidate adds its members to its universe. | a voter whose pin differs from the request's set | none |
| `{"withdraw": {"round": round}}` | the round as of which the candidate withdraws | a candidate, to a voter at which a pre-vote of it may wait or which may have named it | none |
| `{"peer": {...}}` | `voters`; `from`: the set that this one grew from, absent for a first set; `message` | a candidate, to another | none |
| `{"holder": {...}}` | `token`: the holder's epoch, which orders holders; `holding`: a boolean; `certificate`: the certificate of its grant, absent when it stops; `voters`: the voter set that granted it, absent when it stops (voter set, rule 4) | the holder, to every other worker in scope, when it acquires or stops, and to a worker in scope that is back after its link was down | none |
| `{"proof": {...}}` | `first`, `second`: two votes; `certificate`, optional: a certificate that counts `first`, where the two are of two incarnations of the voter | a worker that found a proof against a voter (section 7.5), to the other workers in scope | none |
| `{"move": request}` | a move request (below) | a mover, to each voter of the old set, and for an install of the new set | `move-reply` |
| `{"move-reply": {...}}` | `reply`: a move reply (below); `recovered`, as in `reply` | a voter | none |
| `{"recover": {...}}` | `voters`: the voter set the sender recovers on, in ascending order | a voter that lost its state, to the other voters of that set; it recovers in the incarnation of the link's `hello` | `recovery` |
| `{"recovery": {...}}` | `asked`: the `voters` of the request; `lost`: whether the voter lost its state and recovers itself, absent when false, and then the rest says nothing; its state: `highest`, `holder` (absent if none), `released`, `open`: its open tenures, newest first, absent when empty, `version`, `moving` (absent if none: its promised ballot, its sealed move and the moves into its set), `voters`: the set it is pinned to or awaits the moves to, empty if none, `awaits`: if it awaits them, the set that one grew from, absent otherwise, and `recovered`, as in `reply` | a voter that stored the recovery | none |
| `{"moved": [move, ...]}` | the moves that led to the set the voter is pinned to, oldest first | a voter pinned to a set that a move made, to a request that names another | none |

The messages of section 7.5 are encoded as follows. An epoch, in a `token` field, is a map of `epoch` and `sequence`; a round is a map of `incarnation` and `seq`; a lifetime, in a `holder` or `successor` field, is a map of `worker` and `incarnation`.

| Message | Encoding |
|---|---|
| request | `{"pre-vote": {round, version, probe}}`, with `probe` absent when false; `{"grant": {round, token, version}}`, `{"confirm": {round, token, version, certificate}}`, `{"release": {round, token, successor, version, waits}}`, with `certificate` and `successor` absent when there is none and `waits` absent when false |
| reply | `{"pre-vote": {round, refusal, highest}}`, with `refusal` absent when the voter would grant; `{"granted": {round, token, holder}}`; `{"confirmed": {round, token, holder}}`; `{"released": {round}}`; `{"refused": {round, refusal, highest}}` |
| refusal | `"recovering"`, `{"behind": {"version": v}}`, `{"held": {"holder": id}}`, `"stale"`, `"superseded"`, `"no-path"`, `{"named": {"holder": id}}`, `"dead"`, `"moving"`, `"unproven"` |
| seal | a map of `key` (the voter's 32-byte public key), `trust` (an unsigned integer, absent when 0), `incarnation` (the voter's incarnation, which the vote's bytes sign and the answer's do not) and `signature` (64 bytes): over the vote's bytes for `granted`, over the answer's bytes otherwise (section 7.5) |
| vote | a map of `token`, `holder` and `seal` |
| certificate | a map of `token`, `holder`, `votes`, an array of seals in ascending order of key, and `moves`, the moves from the hold's first voter set to the set whose voters signed the votes, oldest first, absent when empty |
| tenure | a map of `token` and `holder` |
| ballot | a map of `round` and `mover` |
| move seal | a map of `key`, `trust` (absent when 0), `highest`: the voter's newest epoch, `holder`: the lifetime it granted it to, absent if none, `released`: whether that one released it, absent when false, `open`: its open tenures, newest first, absent when empty, and `signature` (64 bytes) over the move's bytes (below) |
| move | a map of `ballot`, `from` and `to`, arrays of worker ids in ascending order, and `seals`, the move seals of a majority of `from` |
| move request | `{"look": {from}}`, `{"freeze": {ballot, from}}`, `{"seal": {ballot, from, to}}`, `{"install": {chain}}` with `chain` an array of moves, oldest first; an empty one asks which moves the voter knows |
| move reply | `"ready"`; `{"promised": {ballot, sealed, moves}}` with `sealed` a map of `ballot` and `to` absent if the voter sealed no move, `moves` absent when empty; `{"sealed": {ballot, seal}}`; `"installed"`; `{"refused": {"promised": ballot}}`; `{"moved": {chain}}` |
| peer message | `{"back": {rank, version, incarnation, token, claims}}`, `{"take-over": {token, certificate, version, back, failed}}`, `{"unreleased": {token, voter}}`, with `certificate` absent for a take-over without one, and `claims`, `back` and `failed` absent when false |

Answers go back over the link the request came in on. A worker ignores a `request` whose `voters` does not contain it, and a `reply` whose seal's key is not the key of the link it came on. A `holder` frame without a valid certificate for the receiver's voter set changes nothing.

**Voter set.** A hold's voter set is pinned by the rules that pin a register key's set (above). It is placed over the universe, chosen only once the worker is settled, and voted for by a voter with no pin only when placement gives it. The voters a worker **places** with extra members `m` are the first `k` workers of the hold's succession order (section 7.5) over its universe and `m`, restricted to the hold's scope (section 7.5; for a machine hold, the workers it has seen on its node, below, and `m`), sorted. `k` is a parameter of the hold; by default it is `min(5, n)` for `n` such workers, minus one if that is even; with fewer than `k` workers there is none. A worker is **settled** once its first view is complete and, if it started without state, it has caught up. Its first view is complete once its membership join finished (the member it joined through answered with its member list; at once for a worker that starts a group), every worker the `admitted` frame it joined with listed is in its view or membership declared it dead or gone, and its view's members then stayed the same for one round of membership (section 9.2). Each is an event; a worker MUST NOT stand a count of rounds in for one. The set is **pinned**: it does not follow later views.

The workers a worker has **seen on its node** are itself and those that were in its view with its own `node` metadata, also after they left it, and those that a worker of its node named in `nearby` as it caught up (above, "Lost state and joining"); a worker whose host named no node has seen only itself there. Like the universe, they only grow, and a worker with a data directory stores them, with its node, whenever they grow, before it uses them; while it cannot, it places over those it stored. So in every scope a voter places among workers that only grow. Placement ranks each worker the same way whatever else is among them, and `k` does not fall as they grow, so a set that is not the first among some workers is not the first among more of them. A voter that is not pinned and does not place a set never places it later, also after a restart. Without that, a machine hold would place a set again once a worker on the node left the view, after a voter answered for it with an empty set, which rule 7 counts as refusing it for good.

1. A voter that has not pinned a set answers a request only if its `voters` is the set it places with the request's `voters` as `m`, and only once its worker has caught up; before that it cannot vote yet and answers nothing (section 7.5), and after it, to a request for another set, `voters` with an empty set. It pins the request's `voters` when it first grants, and stores the pin with its durable state, before the reply leaves. A pinned voter votes whether its worker catches up or not. A voter that has not pinned a set, whose worker held the hold on a set, was shown a certificate of one or knows one first set in use (rule 3) in this start, stands on that set as on a pin, as a register key's replica on the set an operation of its worker completed on. A majority granted it, so the voter grants it, unless it refused it (rule 7), and to a request for another first set answers by rule 2 and refuses that set by rule 7. It keeps that set in memory alone, so a later start answers by placement again (section 13, item 26).
2. A voter pinned to a set answers a request that names another set with `voters` and its own set, and changes nothing; if a move made its set, it answers with `moved` and the moves instead. A candidate goes on without the vote of a voter that answers `voters` with another set than the one it asks, and only if the answer was to that set, as it names: an answer to a set the candidate asked before, that comes late, says nothing of the vote the voter gives the set it asks now.
3. A first set is **in use** once more than half of its members are known to be pinned to it, each counted once whatever told of it, or once it is certified, unless a move from it is known, since such a set is never dropped (rule 7), and a majority may have granted it. A worker knows the first sets in use from its own voter's pin, the sets voters answer with, the voters that answer its own request for a first set, what its catch-up learned (rule 5), the advertisements of others (rule 4), and a certificate it held or was shown. A voter grants a set, or refuses it for an epoch it promised, a version or a holder, only once it is pinned to it, since one not pinned answers nothing yet, `voters`, or yes to a pre-vote. So a grant or any such refusal counts the voter as pinned to the first set asked, as `voters` with that set does. A voter pinned by moves answers a request for the set they made the same way, and a candidate that does not know the moves counts that set as a first set in use beside the one it grew from; and a voter that dropped its first pin by rule 7 keeps its promise, and may refuse a set its placement gives for an epoch before it pins it. Either costs the candidate at most a set counted in use too early, so that it holds neither of two, never a second holder. A candidate that uses no set a move made, and awaits no moves (rule 6), uses, in this order, the one first set it knows in use, whatever other first set brought it there: its own voter's pin, a set its voter dropped, or one a voter named; the set its own voter is pinned to; a set a voter answered with; the set its worker learned as it caught up, unless its own voter refused that set since; a set that another worker advertises in its metadata (section 9.2), the one most workers name if they differ; or, if it contends and is settled, the set it places with no `m`. It takes no first set that its own voter refused, nor, until its program's call ends, one that so many of its voters refused for good that the rest are no majority (rule 7), from any of these, as a worker that caught up while the voters of a set were down can learn a set they refuse when they come back. A worker that has not caught up may take a set from these too, from a voter's answer or an advertisement, and ask it. Only choosing a set of its own waits until it is settled (pins, rule 4), since a set it places could be a second first set, while a set it takes is one others use. An advertised set is certified (rule 4), so a majority of its voters granted on it; a voter's answer names its own pin. Neither makes a set that was not in use before, and what keeps two holders apart is the voters, each of which grants only on its own pin, not which set a candidate asks. What its catch-up learns later, a second set in use among them, it handles as any worker does that learns of a second, and holds neither. Until a voter names its set, by `voters`, a grant or such a refusal, it places it again, between attempts, whenever its universe grows. A voter that refused an early epoch of the set is pinned to it, and a set placed again would be a second first set beside it. A voter whose worker knows one first set in use stands on it. Not pinned, it does so by rule 1; pinned to another first set, it answers a request for its own set with `voters` and the set in use, and changes nothing. A worker that knows two first sets in use holds neither. It gives up a hold it has through the usual release, and every attempt of its program fails with `unavailable`, naming the two sets, until a person forces one (rule 7). It does so whenever it learns of the second, also after it took the first from a voter's answer as it caught up. A worker never knowingly extends one side of a split. What it learns of the sets in use from others it keeps in memory alone (section 13, item 26).
4. A worker advertises the set its voter is pinned to once that set is certified, that is, once the worker held the hold on it, a holder showed it a certificate that the holder names as granted by that set and that checks against it, or a move made the set. A vote names no set, so a quorum of one set may also be a quorum of another that shares those voters, and a certificate that merely checks against the worker's own set certifies nothing of it. Taken as certified, the worker's own set would be a second first set in use beside the holder's, and the worker would hold neither while its voter still pins the set. A pin alone does not show that a majority granted it, and a set that one voter alone pinned and advertised would draw every candidate to a set whose other voters refuse it. The advertisement is the set's ids in decimal, separated by spaces, followed, if a move made it, by ` < ` and those of the set it grew from. It is the rule of a register key's used set (register replica set, rule 4), by which a set is told to others only once a majority served it.
5. A worker that catches up asks for the voter set of each hold (above, "Lost state and joining"). Of the sets that the workers in the hold's scope named, it takes one as for a register key, where only a member that named it with `pinned` true counts as one that listed the set, and one that named any set with `unsure` as one that may have. Before its voter answers anything, the worker pins the voter to that set, if there is one and it is a first set, and stores the pin, also when the set does not hold it. If a move made the set, the voter **awaits** the moves to it (rule 6), and stores that.
6. A worker that knows a set made by a move by name alone, from a catch-up, an advertisement or a `peer` message, does not use it before it has the moves, as they say which epochs were granted before, and a sink takes a certificate of the set only with them. Its voter cannot vote yet and answers no request (section 7.5), a `look` with nothing and a `recover` with `awaits`, and its candidate sends nothing. While a worker knows no set, or awaits the moves to the one it knows, and its catch-up waits for workers that are down or out of reach, its program is told it cannot make an attempt, and for whom it waits. The worker sends `install` with an empty `chain` to the voters of the set, those of the set it grew from and the workers that named it, each once, and again to one only once its link to it closed, or, if no way took it, once that one is back. A voter answers `moved` with the moves it knows, which the worker then installs on its own voter, also if the set does not hold it. A voter keeps such an `install`, at most one of each asker, and answers it again each time the set it is pinned to or the number of moves it knows changes. A voter that is pinned to nothing, or awaits the moves itself, answers it only once it is pinned, as an answer with no moves would say that it is pinned to a first set. It drops the kept `install` of an asker once a link to the asker closes or membership declares the asker dead or gone; the asker, still awaiting, sends it again then. If one of the set before answers with no moves, the move was not completed, so the candidate uses that set, is refused with `moving`, and completes the move.
7. A voter pinned to a first set that answers a request for another first set with `voters` stores, with its durable state and before the answer leaves, that it **refused** the request's set, and never pins a set it refused unless a holder showed its worker a certificate of that set. Rule 1 does not grant one, and the voter answers `voters` with an empty set. It keeps the sets it refused while its pin is a first set. A voter **refuses `S` for good** when it answers a request for `S` with `voters` and another set; with `voters` and an empty set, since it is not pinned and refused `S` or does not place it, and placement over workers that only grow, the universe or, for a machine hold, those seen on the node (above), never gives `S` again; or with `moved` and moves that neither start from `S` nor pass through it. A voter pinned to a first set `S` **drops** its pin when more than half of the voters of `S` refused `S` for good in answers to a request of its own worker's candidate for `S`. It stores, before anything else, that it is pinned to nothing, that it refused and dropped `S`, and that it holds no epoch for anyone; it keeps the highest epoch it granted. It answers by rule 1 from then on, and its candidate takes a set by rule 3. First, though, before it stores the drop, its worker hears every other worker of its universe again for the hold, and each that its universe takes in later, as a worker that lost its state does for every key (above, unheard workers), and asks those in its view with `query`. Until each worker of the hold's scope in its view has answered, the voter, not pinned, grants no first set (unheard workers), and it decides each request in its turn, after the drop is stored, so no request read before the drop is granted after it. The wait ends on those answers, or for a worker on membership declaring it dead or gone, and no count of rounds stands in for either. A start after a crash hears them again the same way, as the drop's stored state says that the voter dropped, the workers it learns of as it starts included. Of the sets they name, the worker knows the first set in use by rule 3, and its voter stands on it (rule 1), granting it unless it refused it, and refusing every other first set. If they name none, it answers by rule 1. Without this rule, a voter that pinned a first set before it heard of a newcomer, and whose other voters pinned a larger one, stays on its set, and its worker never gets the hold. The rule loses no holder and makes no second one:
   - A set that was granted and then grew is never dropped. A voter whose pin a move made from `S` answers `moved` with moves that start from `S`, which do not count, and its voters that missed the move learn the moves instead (rule 6).
   - Each voter counted against `S` never grants `S` from then on. One pinned to another first set stored that it refused `S` before it answered. One pinned by moves keeps sets made by moves, which never lead to `S`. Its pin is no first set, and is never dropped. One not pinned refused `S` and keeps that, or does not place `S` over the workers it places among and `S`, and those only grow, in every scope. Before that answer it never granted `S` either, as it would have pinned `S`, and a voter's pin changes only by a move, which leads from `S` only to a set that holds `S` and answers `moved` with moves from `S`, or by a drop. A voter that dropped `S` itself did so on the same grounds, earlier. By induction on the time of the drops, no voter counted against `S` ever grants an epoch on `S`. They are more than half of `S`, so no majority of `S` ever granted an epoch, nor ever will. What the dropping voter granted on `S` is in no certificate, and nobody holds on `S`.
   - A drop makes no second set with a majority. Let `T` be a first set that more than half of its members are pinned to when the dropping voter's worker has heard again each worker of the scope in its view, all of them in its view. Each of those members named `T` when it answered, as a pin changes only by a move, which answers with moves from `T`, or by a drop, after which that member hears the others the same way. So the worker knows `T` in use, and its voter stands on `T` and grants no other first set. If no such `T` was named, the voter answers by rule 1 as a voter that never pinned does, and what keeps two first sets apart then is what keeps them apart for any voter that is not pinned, which is placement over workers that only grow (above), with the cases of item 26. So a drop's votes give no set a majority beside another. What is left is item 26 of section 13: a set whose pinned majority includes a worker that membership declared dead or gone before it answered, sets that workers pinned in its gap, and what a worker learns of the sets in use, which it keeps in memory alone. The agreed stem set closes these.
   - Drops may follow each other. A voter counted against `S` may later drop its own first set and place again, and placing may give `S`. It refused `S`, so it does not pin it. Voters of `S` that never refused it may still pin `S`, but they are fewer than half of it, so drops in a row make no second set with a majority.
   - A certificate of a set shows that a majority of it granted an epoch. Then no majority of it ever refused it, since a voter that refused it grants it only after such a certificate, and no voter ever dropped it. A voter that refused the set may pin it then. Without that, a voter that refused the set that the others went on to use would stay out of it for good.
   - A worker that asks a first set cannot get the hold once so many of its voters refused it for good that the rest are no majority. If its own voter is pinned to the set, the voter drops it on those same answers, since a voter set has an odd size, and the candidate takes a set by rule 3. If its voter refused the set itself, or the worker is no voter of the set and placing again gives that set once more, over a universe that holds every set the refusers placed (`placed`), the set is dead. If the worker knows a first set in use, it asks that set (rule 3); else its program is told so, and an attempt fails with `unavailable`, naming the set and the one others hold on or named, if any. A worker that has not yet heard again for the hold each worker of the hold's scope in its view, after a loss or its voter's drop (above, unheard workers), tells its program so only once it has, as one of them may name a set in use. Until then the attempt waits, and it judges the set again as each answer comes, or as membership declares one dead or gone. Only answers that come while the worker uses the set count toward a dead set, whichever request of its candidate for the set they answer, as a voter that refused the set for good never grants it. Requests, announcements and the certificate a holder keeps name the set its candidate asks or holds on, which stays the same while it holds, whatever set the worker learns meanwhile. A worker that is no voter of the set and was told so on its own placement places again once its universe grows, whether it contends or not; if that gives another set, the set it was told of is no longer the one it asks, and it no longer names it. Otherwise the set is one a voter named, or one the worker placed over a universe that has grown since. It places again, and asks that set if it is another. A person forces a dead set. The workers pinned to it, or, if no other set is named, those that refused it, are replaced one at a time by workers with their peer keys and empty data directories, which catch up and take the other set or place again. The agreed stem set removes the case (section 13, item 26).
   - A voter that lost its state forgets the sets it refused. It answers nothing but `recovering` until it has recovered (above, "Lost state and joining"); the cases this leaves open are those of item 26 in section 13.

**Moves.** A set `V` smaller than the set placement gives moves to `T ⊋ V` in one round of Paxos on `V`, under a ballot `(round, mover)`, ordered by round, then mover. The mover first sends `look` to the voters of `T` and goes on once a majority of `T` answered `ready`. A voter answers so if it knows its state, unless it is pinned to a set that `V` does not contain, by no moves through `V`. Sets only grow along a lineage, so such a set is of another lineage, and no floor of the move reaches the epochs its voters granted, so a move into a set of its members would grant an epoch twice. A voter pinned to such a first set answers `voters` with it instead, which the mover counts as a pin of that set (rule 3). Once it knows that set in use beside its own, it holds neither. A voter pinned to such a set by moves answers `moved` with them. Valid, and from another first set than the one the mover's own moves start from, they show that lineage in use beside the mover's, and the mover holds neither. Until then nothing is asked of `V` that stops it, and a move given up there leaves nothing behind. Then:

1. **Freeze.** A voter pinned to `V` that gets `freeze` with a ballot larger than every one it promised promises it, stores the promise, and answers `promised` with the move it sealed, if any, and the moves into `V`. A `freeze` with the ballot it promised is answered so again, as the mover sends it again when the promise is lost. Otherwise it answers `refused` with the ballot it promised. Once it promised a move, it refuses every `pre-vote`, `grant`, `confirm` and `release` with `moving`.
2. **Seal.** With `promised` from a majority of `V`, the mover sends `seal` with the `to` of the sealed move with the largest ballot among them, or its own `T` if none. A voter that promised no larger ballot stores the sealed move and answers `sealed` with its move seal, signed over:

   ```text
   move = "noxerve hold move" || 0x00 || lp(instance) || trust || ballot.round || ballot.mover
          || |from| || from... || |to| || to... || highest.epoch || highest.sequence
          || kept || holder.worker || holder.incarnation
          || |open| || (token.epoch || token.sequence || holder.worker || holder.incarnation)...
   ```

   with every integer 64-bit big-endian, and `kept` one byte, which is 0 with zero holder fields if the voter granted `highest` to nobody, 1 if it keeps it for the holder, 2 if the holder released it. The move seals of a majority of `V` with one ballot and one `to` are the move. Its **floor** is the largest `highest` among its seals.
3. **Install.** The mover sends `install` with the moves from the hold's first set to `T` to every voter of `V` and `T`. A voter checks each move from its own set on (from the last move, if it is not pinned), each of which must be from the set the one before ends at, with valid seals of distinct keys of a majority of its `from`. It pins `T`, stores the moves, clears its promise and sealed move, and, if it is in `T`, takes as open tenures those that may be held (section 7.5) by what the seals say while the rest of `V` says nothing. It signs one whose epoch is above its own newest, or which is its own newest vote. If its newest epoch is below the floor, it takes the floor, with no holder. Then it answers `installed`. A voter pinned to a set the moves do not start from answers `moved` with its own moves. The move is complete once a majority of `T` answered `installed`.

A move ends only on a refusal, when a link to a voter of `V` or `T` closes, or when membership takes such a voter for dead or gone, and never by its age. A mover whose move ended so moves again under a larger ballot after a number of its rounds set by its rank; one that gets `moved` installs those moves. A worker that holds the hold on a set smaller than the one placement gives it moves it, to `V` and the first workers of the succession order over its universe that are not in `V`, up to `k`; a worker refused with `moving` completes the move under way. A set never moves to itself.

A candidate that learns moves ending at another set than its own uses the set they end at and sends its current round there under a new round id. A release sent so is still its last release, under the new id, so a voter of the new set that it finds no way to is sent it again once that voter is back, as after any last release. It makes way at no voter of the old set from then on. The `pre-vote` it made way with waits on the old set's word, which counts no more, and an answer to it that came during the grant round is gone with that round; an idle candidate that wants the hold starts an attempt on the new set at the heartbeat, as one that made way nowhere. What it knows a voter stored of it stays, as a move changes none of it. A release still goes past a voter where its `pre-vote` was to stay, which would otherwise void there the grant of the worker that voter named. A voter that refused its last release with `moving` keeps that epoch for it; once the candidate learns the moves, it sends that voter the release again if the new set keeps the voter, and not if the move retired it, as a retired copy grants nothing. A candidate refused so completes the move under way, as above, also when the refusal answers its last release after a quorum took it. Its certificates carry the moves from then on. A holder keeps its epoch and its certificate, which the voters that did not vote for it ask for; once `q` voters of the new set voted for the epoch, in one confirm round or in several, those votes are its certificate. A candidate that gets `voters` with a set its moves start from, or an empty set from a voter of its own set, sends that voter `install` with its moves.

A fence that pinned a voter set takes a certificate's `moves` before the certificate, from the move whose `from` is its set on, each valid as above. It keeps them, and takes certificates of the set they end at, and of a set before that only for an epoch up to the floor of the move from there, as a majority of that set sealed the move, and granted no newer one. The moves raise no epoch, since the floor may be one that nobody holds, and the holder of an older one goes on. Any other certificate is refused.

**Voter state.** A voter MUST keep its durable state (section 7.5) and its pin on stable storage, and store a change before the reply that follows from it leaves; a voter whose write fails keeps its old state and answers `recovering`. A voter MUST answer every request, on the link that it came on, as a holder waits for the answer or for the end of that link and for nothing else. It MAY leave a copy unanswered while the request it copies still waits for its answer, if both came on one link. A copy on another link has its own answer: the first link may have closed, and its answer is lost with it. A worker that cannot store state MUST answer every request with `recovering`: with a `pre-vote` reply or a `refused` reply whose refusal is `recovering` and whose `highest` is `(0, 0)`. A worker that starts with stored state votes at once. A voter also keeps its promised ballot, its sealed move and the moves into its set, or the set it awaits the moves to with the one that grew from. A voter has **lost its state** if its worker lost its state (above), or if the worker's data directory says that the voter stored a state and does not hold it; the reference implementation writes the file `holds/<name in hex>.voted` before a voter's first state. Such a voter MUST answer every request with `recovering`, and every move request with nothing, until it has recovered (section 7.5); it stores that it lost its state before its worker ends its catch-up, so that a later start does the same. It recovers once its worker has caught up, also if no set holds it. It finds the set it belongs to as a recovering register replica does (above, recovery), from the sets its worker was told of for the hold and from the answers. It sends `recover` to the voters of a set, and reads `n + 1 − q` others of it, where `q` is the quorum of `n` voters. A set that a move made is decided; a voter asked that is on one answers with the moves into it, and the recovering voter takes them only if the chain is valid. Of first sets it takes one by the same rules, where only a sealed move proves that a quorum belonged to a set. A vote does not, since a candidate's first one pins its voter. If it belongs to none, it keeps the newest epoch read and has no pin. While it cannot tell, it starts over when a candidate asks for its vote, or the view changes. It takes the newest epoch read, with the open tenures (section 7.5) by what the voters installed in its set say, the newest version and every recovery recorded; and of the voters installed in its set, the largest promised ballot, the sealed move with the largest ballot and the longest valid chain of moves. From a voter that is on another set it takes none of these three. A voter that has not recovered itself answers `recover` with `lost` true, keeps who asked, and answers once more as soon as it has recovered; it answers a `look` then too. A mover drops replies as a candidate does (section 7.5). A stored state that does not say whether its holder released counts as released; a stored `highest` may carry a sequence, and the next grant takes the next epoch all the same.

**Verdicts.** A voter takes its verdicts from membership (section 9.2): a worker that joined or came back is alive, a suspected one is alive, one that died or left is dead, and, once the worker has run long enough to have heard the group, a worker that membership does not know is dead. It learns a worker's incarnation from the `hello` of each link the worker opens (section 9.1), and takes each verdict as one on the start that membership's record of the worker names, the `start` of its metadata, whatever start a `hello` named since (section 7.5, lifetimes). So a worker that died and started again is alive in its new start for a voter that took its old one for dead, also when news of the old one's death comes after the new one's `hello`. A verdict on a record that names no start, which no worker sends, the voter does not take. A voter that holds a grant also reads membership's record of the holder's worker, so that one that restarted learns of deaths that happened before it. A dead or left record is a verdict on the holder's lifetime only if it names the holder's start or one that comes after it (section 2.5). Membership never lets a record of an earlier start win over one of a later start (section 9.2), and a dead or left record takes the `start` of the news it was taken on, so that it names the start that ended. This assumes the crash-recovery model of section 11, in which every start a record names is one the worker itself took. A faulty member that sent one `Dead` record naming start 2⁶⁴ − 1 would win over every record of the worker for good, and every voter would refuse each later start of the worker as `dead`. Against Byzantine workers, a verdict's start must be one the worker itself announced and signed (section 11). A holder that membership tells it was suspected, and that refuted the suspicion, asks the voters at once whether it still has the hold (section 7.5, candidate rule 4).

**Rounds.** No rule of a hold counts rounds (section 7.5), but two of a move are still counts of the mover's own rounds, a known debt that events are to replace. A mover sends what is unanswered again after a few of its rounds, and one whose move ended without moving waits a number of its rounds set by its rank before it moves again. The reference implementation takes in changes of the view at a pace of its own, every 100 ms unless the program sets another, and starts an attempt there when the rules allow one. Workers of a group MAY run with different paces; they MUST use the same `k`.

A `holder` frame lets the others know who has the hold, until the holder announces that it stopped or a newer epoch is announced. The holder sends it when it gets the hold, and later to each worker that comes into the view, comes back or opens a link, as that one may have missed it. A worker that holds an older epoch than the one announced stops (section 7.5, candidate rule 4). Neither the frame nor its loss can break the properties of section 7.5.

What a worker knows of the holder is learned, not agreed: the frames arrive after the grant, in any order, and some are lost with a link that closes, until the holder tells that worker again once it is back. Right after a grant, a worker other than the holder may still name the former holder, or none, and a holder that paused may not yet know that it was superseded. A worker MUST NOT take the holder it heard of for the holder now, or as a permission: the epoch is the authority, and a fence (section 7.5) is what refuses a former holder. A reader that needs the current holder's effects sends or reads them through a fence, or asks the holder, which answers under its epoch; what it heard of the holder is a hint for where to ask. A worker keeps the certificates it hears of for its newest epochs, and two for one epoch with two holders give it the proofs of section 7.5.

**Evidence.** A worker that finds a proof, or receives a valid `proof` frame, keeps it on stable storage when it has a data directory, stops counting the liar's replies and votes, and sends the proof on to the other workers in scope once. A worker that restarts reads its proofs back. Proofs are kept for good: the signatures in them stay valid.

**Blob.** A declared `blob` object `name` (section 7.7) is carried by `blob` frames: `{"blob": {"name": name, "message": message}}`, between workers of the group. A blob's replica set is

```text
replicas = place(salt, view, service_id || "/state/" || name, blob_id, k)
k = min(state.<name>.replicas, or else [workers] replicas, number of workers in the view)
```

| `message` | Fields | Answer |
|---|---|---|
| `{"pin": {...}}` | `blob`: the blob id; `manifest`: the chunk list's bytes, absent if the sender leaves it out; `holder`: bytes; `number`: a map of `incarnation` and `count`, unsigned integers; `sources`: an array of worker ids | `pinned` or `unpinned` |
| `{"unpin": {...}}` | `blob`, `holder`, `number` | `unpinned` or `pinned` |
| `{"pinned": {...}}` | `blob`, `holder`, `number` | none |
| `{"unpinned": {...}}` | `blob`, `holder`, `number` | none |
| `{"get": {...}}` | `hash`; `request`: an unsigned integer, at least 1 | `item` pieces, or `missing` |
| `{"item": {...}}` | `hash`; `request`: the number of the `get` it answers; `offset`, `size`: unsigned integers; `data`: the piece's bytes | none |
| `{"missing": {...}}` | `hash`; `request`: the number of the `get` it answers, or 0 for a `pin`; `sources`: an array of at most 16 worker ids, the workers that may have the item (section 7.7) | none |

Blob ids and hashes are 32-byte byte strings; a message with another length is ignored. Answers go back over the link the request came in on.

1. A writer stores every chunk and the chunk list, then pins the blob for its pinner on itself and on every worker of the replica set, with `sources` the replica set and itself. It SHOULD include the chunk list when it is at most 256 KiB; a replica fetches a chunk list left out with `get`, under the blob id. The write ends once each other worker of the set has answered `pinned` for the pin's number, answered the pin with `missing` because it declares no such `blob` object, been lost (section 7.7), or left the replica set as the view changed, and tells the program whether any answered: a blob that no other worker confirmed, because each member it waited for was lost, declares no such object or left the set, is held by the writer only. Since a replica stores a pin before it answers (rule 3), a replica that a read asks after the write ended names the writer in `missing`. A write whose blob is not whole when it ends, because a chunk was found damaged meanwhile, fails, and unpins only if no other write or pin of the same pinner relies on the pin: the worker decides both in one step.
2. A worker that pins a blob for a pinner keeps the pin on the current replica set: it sends `pin` to each worker of the set that has not answered `pinned` with the pin's number since the view last changed, when the view changes and every 10 ticks of its blob store in the reference implementation (a tick every 100 ms). When the pinner unpins, it sends `unpin`, with the last number it sent there, to every worker it sent the pin to, until each answers `unpinned` with that number. A pinner that pins the blob again takes a new number, and answers about an earlier one count for nothing. A worker that receives `pinned` for a pin it does not know, such as one it ended, answers with one `unpin` with that number, and keeps nothing about it.
3. A worker with a data directory MUST store a blob's pinners and their numbers before it answers `pinned` or `unpinned`, and every item it stores, and reads them back when it starts.
4. A worker SHOULD send `item` pieces only when no other frame waits to go out on the link, so that a large item does not hold up calls and other messages. The reference implementation queues the pieces of items apart from other frames and sends one piece at a time between them; it answers `missing` rather than queue more than 32 MiB of pieces on one link, and on a relayed link (section 9.8) it holds pieces back while its direct link to the first relay has more than 256 KiB queued.
5. A worker adds the workers of each blob's current replica set to the blob's sources. A worker that reads a blob it does not keep pins it on itself for the length of the read, with the first `k + 2` workers of the same ranking as sources, adds the workers each `missing` names, and keeps what it fetched for the grace period after. The read fails with `not-found` once the item it waits for is unavailable (section 7.7). A read that begins to wait for an item that was unavailable before asks each of its sources once more.

The reference implementation uses the counts of section 7.7, and keeps 16 requests in flight, 4 per source.

**Reconciliation (planned).** Maps and the member list will compare their copies by [reconciliation](foundations.md#r14-reconciliation). Its messages are CBOR maps, defined in [`reconcile/wire.rs`](../crates/noxerve-replication/src/reconcile/wire.rs). The protocol bounds what a copy reads, the same for every copy: a question names at most 64 ranges, an answer cuts a range into at most 64 parts, a comparison names at most 64 ranges in doubt, and no more than fit in 64 KiB beside the range and its digest, and a gift checks at most 64 ranges: a copy that would check more joins neighbours into their span, and checks the span, but never across a name that it still asks about, and a copy that reads checks that differ compares each of those ranges, not their span. After an answer, a copy compares apart no more checks of the first gift with checks from the asker than that answer had answers by rank, each of which lends one, and it lends no more than the ranges it keeps for one asker less those it waits to compare or compares with the asker. A gift without checks, such as one for an answer the copy kept, takes nothing that was lent, and a closed link or a leave ends what was lent. Checks beyond what was lent, such as those of a gift that a second link between the two brought late, or one sent before the giver left the view and came back, are not read. One range that covers them waits to be compared, not known to differ, and all that waits for that copy becomes one range if it and what is compared with that copy would be more than the ranges it keeps for one asker. So what waits for one copy stays bounded in any order of delivery, and a copy that sends more checks than it was lent only slows itself. A gift that comes while its giver is outside the view is dropped, and the program's next comparison after it enters again finds those ranges. This is a trade. A covering range may hold names the giver still asks about, so off the normal path, where gifts come late or unlent, an item may cross twice there; in exchange the memory a copy gives to one other copy stays bounded, also against a copy that sends checks it was never lent. Gifts that come in order never fold. A copy reads nothing beyond these bounds. Its own limits, the parts it cuts a range into, the weight below which it claims items by their ranks or sends them at once, the size of its messages, the sources it asks at once and the questions it keeps, are at most these, and bound only what it asks and sends, so copies whose limits differ read each other. These bounds count; they do not weigh. How many replies an answer holds, how many items a reply or a gift carries, are bounded only by the frame, of at most `M` bytes (section 3.2), so the frame is what bounds the memory that one message takes. Decoded, a message takes more than its bytes: each small entry, a name and an item of a few bytes on the wire, becomes a value of its own of some tens of bytes, so a frame of only such entries may take up to about 20 times its size once read, about 20 MiB at the default `M`.

Each message has exactly one encoding, the deterministic encoding of RFC 8949, section 4.2.1, and a worker closes the link on which bytes arrive that are not the deterministic encoding of the message they decode to:

- every integer, length and tag in its shortest form, and every length definite;
- the keys of each map in the order of their encodings, compared byte by byte: for the text keys used here, shorter keys first, then by their bytes. The fields of a comparison are `range`, `digest`, `doubts`; of a question, `claim`, `cover`, `range`; of a reply, `holds`, `range`, `covers`; of a gift, `checks`, `entries`; and of a record of the member list, `id`, `addr`, `meta`, `status`, `incarnation`, with the keys of `meta` in the same order;
- a field that is empty or false is absent: `doubts`, `cover`, `checks`;
- a name and a rank are unsigned integers; a rank above 2⁶⁴ − 1 is a bignum (tag 2) whose byte string has no leading zero byte;
- a range is an array of its two bounds, each a name or null; a digest is one byte string of 32 bytes: the count, the length and the hash, each big-endian, in 8, 8 and 16 bytes;
- a variant is a map of one key, its name in kebab case, to its fields, except one without fields, which is its name as text.

**Values.** The value of a map entry or a register is the CBOR encoding of a stored value: a map of `data` (bytes: the NoxDataType data of section 5.1) and `callables` (an array of `[owner, local-id]` pairs, absent when empty). In a register, null stands for a removed value.

#### 9.5.1 Holds lent to local clients (version 0, provisional)

A worker MAY **lend** a machine hold it declares (section 7.5, instances) to the clients on its own node, so that a program that is not a worker can have the hold through it. Only a machine hold is lent: its voters are the workers on the node, so a client depends on no other node to have it. A client is **local** when its link is a Unix-socket link (section 4.3) and the worker learned the client's process from the operating system (section 9.7, local identity). The worker answers a request from any other peer, workers of its group included, with the failure `denied`, and a request about a hold it does not lend with `not-found`.

In NoXerve's design, where workers are components that a host runs, a hold is lent through the host's local socket. The client's link is a Unix-socket link to the program that embeds the host, and NoXerve answers for the worker that declares the hold (planned, step 7 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library)). The frames below do not change with it. Today's Rust code lends the hold from a worker process.

The worker is the hold's candidate (section 7.5); the voters see only the worker, never the client. The worker has the hold for one client at a time, the **lessee**. Whether the client has the hold is what the worker last answered; neither side reads a clock to decide it.

**Frames.** A client sends `local-hold` requests; the worker answers each with one `local-hold-reply` that carries the same `id`. The client chooses `id`, unique among its requests still open on the connection, calls and invocations included.

| Frame | Fields |
|---|---|
| `local-hold` | `id`: unsigned integer; `name`: the hold's name; `op`: the operation |
| `local-hold-reply` | `id`; `result`: `{"Ok": answer}` or `{"Err": failure}`, with `failure` as in section 9.1 |
| `local-hold-event` | `id`: the id of the client's `watch` request; `name`; `event` |

| `op` | The client asks | Answers |
|---|---|---|
| `"acquire"` | have the hold for this client; the worker contends until it has the hold for it, the client sends `release`, or its connection closes | `held`; `"not-held"` if the client sent `release` meanwhile |
| `"try"` | make one attempt for this client, which gets the hold if it is free; no holder gives way to it | `held`; `refused`; `"gives-way"`; `"not-held"` if another client holds it or waits first |
| `"held"` | whether this client has the hold | `held`; `"not-held"` |
| `"confirm"` | whether this client has the hold, after a confirm round of the worker (section 7.5, candidate rule 4) | `held`; `"not-held"` |
| `"release"` | this client has stopped acting under the hold, or stops waiting for it; release it | `"done"`; `"not-held"` |
| `"handover"` | this client has stopped acting; hand the hold over to the worker NoXerve places next for it, the first other candidate of its succession order whose lifetime the worker knows (section 7.5, candidate rule 7), or release it if it knows none | `"done"`; `"not-held"`; the failure `unavailable` |
| `"holder"` | who has the hold, as the worker knows it | `holder` |
| `"watch"` | send this connection the hold's news | `"done"`, then `local-hold-event` frames until the connection closes |
| `"voters"` | the voters a sink pins to check certificates | `voters`; the failure `unavailable` while the worker does not know every voter's key |

| Answer | Meaning |
|---|---|
| `{"held": {"token": t, "certificate": c}}` | this client has the hold under epoch `t` (a map of `epoch` and `sequence`, section 9.5), which `c` certifies (section 9.5): the votes name the worker as holder |
| `{"voters": {"instance": i, "keys": [k, ...]}}` | `i`: the instance's bytes (section 7.5); `k`: the voters' public keys, 32 bytes each, in ascending order |
| `"not-held"` | this client does not have the hold |
| `"gives-way"` | the attempt is over, as the voters refused it `named` (section 7.5, voter rule 3): they grant only a worker ranked before this one, which wants the hold; the answer names no worker |
| `{"refused": refusal}` | the voters refused the attempt; `refusal` is encoded as in section 9.5, the most telling of those that counted in the attempt's own rounds (section 7.5); of those that name a holder, the one with the newest `highest` |
| `"done"` | the request was carried out |
| `{"holder": h}` | `h` is null, or a map of `worker` (the holder's worker id), `token` and `yours` (a boolean: the worker has the hold for the client that asked) |

| `event` | Meaning |
|---|---|
| `{"held": {"token": t, "certificate": c}}` | the client that watches now has the hold under `t`, certified by `c` |
| `{"lost": t}` | the client that watches no longer has the hold it held under `t` |
| `{"holder": {"worker": id, "token": t}}` | worker `id` has the hold under `t`, for itself or for one of its clients |

**Worker rules.**

1. The worker lends the hold to one client at a time. It takes requests to acquire in the order they arrive. A `release` from a client still waiting ends its wait: its `acquire` is answered `"not-held"`, and the `release` `"done"`.
2. Every lending is a grant of its own. When a lending ends, the worker MUST release the hold to the voters (section 7.5, candidate rule 7) before it acquires the hold for the next client, so that each lessee holds a newer epoch than every lessee before it. It MUST NOT pass a token from one client to another.
3. The worker answers `held` while it has the hold for the client under the epoch it lent, and `"not-held"` once it stopped holding it.
4. A client that stays connected keeps the hold, also one that asks nothing: no count of rounds ends a lending. `held` and `confirm` change nothing about it.
5. When the lessee's connection closes, because the client closed it or because its process ended and the operating system closed the socket, the worker MUST end the lending and release the hold at once.
6. When the worker stops having the hold (section 7.5, candidate rule 4), the lending ends: the worker answers `"not-held"` from then on, and sends `{"lost": t}` to the lessee's watches. It does not acquire the hold again for that client.
7. A hold the worker holds while it lends it to no client, such as one handed over to it while no client waits, it releases, unless a client is waiting; then that client becomes the lessee.
8. While a lending runs, the worker does not hand the hold over on `back` (section 7.5, candidate rule 8): the lending ends only as rules 4 to 6 say.

**Client rules.** The client MUST stop acting under the hold at once when an answer is `"not-held"` or an event is `lost`, and sends `t` and its certificate with every effect, for the sink fence (section 7.5). A sink that checks certificates pins what `voters` answers, through a channel it trusts. It SHOULD ask the worker before every action. Before an effect on a sink that cannot check tokens, it MAY ask `confirm`, which narrows the time in which a newer holder may exist unknown to the worker; it cannot close it. A client that waits only so long sends `release` when it gives up.

```mermaid
sequenceDiagram
    participant P as client process
    participant W as worker
    participant V as voters
    P->>W: local-hold acquire
    W->>V: pre-vote, grant (5, 0) (section 7.5)
    V-->>W: votes for (5, 0)
    W-->>P: held, epoch (5, 0), certificate
    P->>W: local-hold held
    W-->>P: held, epoch (5, 0)
    P->>W: local-hold confirm
    W->>V: confirm (5, 0)
    V-->>W: granted
    W-->>P: held, epoch (5, 0)
    Note over P: the process dies; the system closes its socket
    W->>V: release (5, 0) (section 7.5, candidate rule 7)
    Note over W: the next client's turn: a new grant, a newer epoch
```

### 9.6 The shared-memory link (to be specified)

This section will define the link between two worker processes on the same node that share memory: how the two processes set up the shared region and authenticate each other (with a handshake like section 4.3.1), the layout of the region and its rings, how frames are written, signalled and released, the frame limits, how either side detects that the other has gone, and when a worker falls back to the Unix-socket link. In NoXerve's design a node runs its workers across many processes, as the host groups them, and two workers on the same node in different processes may use this link between them ([architecture.md](architecture.md#parallelism-on-a-node)).

### 9.7 Admission and joining

**Admission.** When a peer's hello arrives, the receiver decides whether the peer may talk to it, from the peer ID the link proved, the hello's `credential`, `proof` and `detail`, and whether the peer is a worker, whose hello names its `service`, or a client, whose hello names none. The decision is the program's. A worker that holds a trust set (section 14.5) checks a non-empty `credential` as an admission credential first (section 14.8), for one action of its own service, `admit` when the hello names that service, to join its group, and `connect` for every other hello, a client's or a worker's of another service, listening or not. Neither action stands in for the other. It gives the result to the decision; a program may admit exactly the peers whose admission credential passed, and the reference implementation offers that decision (`admit_credentials`). The side that accepted the link sends its own hello only once it has admitted the peer's (section 9.1).

Admission is by role, whichever side opened the link. A peer may call a worker, ask to join its group, or ask anything else of it only if the worker admits it as a caller, by the rule above. On a link a worker opened toward a worker of a service it names, it refuses an answer whose hello names any other service, whatever the answer proves or presents. On a link a worker opened, the decision is asked first whether the answer comes from the callee the worker dialed, and the link is refused if not, then whether that callee is also a caller. A callee that is no caller sends replies to the worker's calls and invokes the callables the worker lent it on the link, and the worker answers each of its calls with a failure of kind `denied` and ignores its other requests. The reference implementation gives the decision what it is asked (`Presented::asked`).

**Shared secret.** A group may admit the holders of shared secrets instead, or as well. Each secret a worker admits by grants `admit`, `connect` or both, the two actions of an admission credential, and a hello is let in by a secret only if the secret it proves grants the action that the hello asks by the rule above, which is `admit` when the hello names the receiver's service and `connect` for every other hello. Neither action stands in for the other. At most one secret grants `admit`, the group's, which its workers hold. Whoever holds it may join the group, so a deployment whose clients, or the workers of other services that call the group, hold a secret gives them another, which grants `connect` alone. A secret never crosses a link. A side that holds one proves it in its hello:

```text
E     = export("EXPORTER-noxerve hello proof")      (sections 4.2.3, 4.3.6, 4.4.2)
R     = "dial" (4 bytes) from the side that opened the link, "accept" (6 bytes) from the other
proof = HMAC-SHA256(secret, E || R || P)             (32 bytes)
```

where `P` is the sender's own 32-byte peer ID. The receiver computes the proof it expects from the same `E`, the peer's side and the peer ID the link proved, and compares the two in constant time; an absent or other `proof` proves nothing. `E` binds the proof to the connection, so a proof taken from one link is worth nothing on another, even from the same peer key; `R` and `P` bind it to its sender, so a side cannot send the other's proof back as its own, even if both hold one peer key. Whoever receives a proof can test guesses of the secret against it, offline, so the secret MUST be drawn at random, at least 16 bytes (the reference implementation refuses a shorter one). One rule holds on both sides of a link. The side that opens it proves the secret set for the service it opens it toward, and the answer proves that same secret. A worker that opens a link toward its own group proves the group's secret. Toward a worker of another service it proves the secret that service gave it, which grants `connect` there and admits nobody here, and none if it was given none. On a link it accepted, a proof answers a proof. The worker tries the hello's proof against each secret it admits by, gives the decision whether the peer proved one that grants the action its hello asks (a secret that grants only the other action proves nothing for it), and in its own hello proves the secret the peer proved. It sends no proof to a peer that proved none of its secrets, which could check nothing and could only test guesses of a secret against it. On a link it opened, it gives the decision, asked about the callee, whether the answer proves the secret it proved there and names the service it opened the link toward, and none if it proved no secret there, so that a callee admitted by its credential is still decided by it. Asked whether that callee is also a caller, it gives whether the answer proves one of its own secrets that grants the action the answer's hello asks, by the rule for a link it accepted. So a worker of another service that proved the secret a worker dialed it by is its callee only. A client that holds a secret likewise goes on only if the worker proves that secret in turn, and one that names the service it expects goes on only if the worker's hello names it.

A secret that grants `connect` proves only that its holder holds it. Every holder can pose as the service to the other holders, and a client that names no service checks no name. Where it matters which worker answers, the opening side names the peer ID it expects (section 4.2.3), or the deployment admits by admission credentials. The reference implementation offers the decision that admits exactly the peers that prove a secret by this rule (`admit_shared_secret`), and the program adds each secret it admits by with what it grants (`shared_secret`) and each secret it proves toward another service (`connect_secret`). A secret serves one service, so a deployment of many services that call each other, where each pair would need a secret of its own, admits by admission credentials (section 14.8). The opening side's hello goes to whoever answers at the address before that side knows who it is: a client or a newcomer that names the expected peer ID (section 4.2.3) sends it to that worker only.

Example (vector `state.json`, `proof`): the secret of 32 bytes `5a`, `E` of 32 bytes `11`, `R` = `"dial"` and the prover of 32 bytes `22` give the proof in the vector; the hello frame that carries it is among the frames there.

A refused peer gets

```text
{"refused": {"id": 0, "reason": "denied", "message": <why>}}
```

and closes the link once it has read it; its open requests on it fail. A refusal of reason `superseded`, to a start of the receiver's group, leaves the link open until that peer closes it: closing it first could discard the refusal before the peer reads it. Once membership declares the peer's worker gone, the receiver cuts every link of that worker, this one included. A refused link from a passed start whose worker still runs ends when that start's process, or its transport, ends it: nothing on the receiver's side drives it, and it carries no requests, so it costs one idle link until then. A refusal of any other reason goes to a peer outside the group, or to a member on a link it opened to ask the one question refused (section 9.1). Either way the link holds nothing else on the receiver's side: the receiver closes it once the peer has the refusal, or cuts it after a round in which the link took no frame (section 4.2.5). A `join` or `watch-start` on a link not opened to ask it is the exception: its refusal leaves the link as it was. Such a refusal can be lost when the peer writes before it reads it; the peer then sees a closed link with no reason. Nothing a peer learns from it drives its state, so losing it costs only the reason. A peer may still be sending when the refusal comes, so the link can close under a send of its own. Every peer, whatever its language, MUST then read what is left on the link before it gives up on it: the refusal arrived before the close, and a `refused` frame there is the answer to its hello and its requests, not the closed link. Each side decides about the other, on every link, so admission is mutual and needs no agreement between workers. A worker MUST have an admission decision: the reference implementation does not start a worker whose program gives none. A program that means to admit every peer says so explicitly (`admit_any` in the reference implementation), which fits tests, examples and closed networks where reaching a worker is the permission, and nothing else.

**Local identity.** On a Unix-socket link (section 4.3), the side that accepted the connection asks the operating system who the process at the other end is, when the connection is set up: its effective user id, its effective group id and, where the system reports it, its process id. Linux answers with `SO_PEERCRED`; macOS with `getpeereid` for the user and group and `LOCAL_PEEREPID` for the process. The admission decision sees this identity next to the credential and the detail, and a worker MUST take a local client's identity only from there, never from anything the client sends. A call from that connection carries the identity to the worker's program when the worker runs it itself; a call the worker forwards to another worker does not carry it, since only the operating system of the node can vouch for it. A process id names a process only while it runs, so a worker ties what it grants a local client to the connection, not to the process id. Links of other kinds have no local identity. The reference implementation offers local identity on Linux, macOS and the other systems with Unix sockets; on Windows, which would need named pipes, it has none, and a worker there cannot lend a hold (section 9.5.1).

**Joining.** A newcomer listens first, so that its hello can carry its `listen` address, and answers those that ask it from then on. It asks the workers at the addresses it was given, at most 64, several at once (up to 8 that have not answered yet, in the reference implementation) and in a random order, so that newcomers spread over the workers. The first admission wins. To ask, it opens a link, sends its hello, with `asks` `join` (section 9.1), and

```text
{"join": {"id": <id>}}
```

and waits for the first answer for a count of its own ticks (section 9.2), 500 in the reference implementation, the opening of the link included. A request made before a raise (below) is not given up at that count. The worker answers with one of:

| Answer | Fields | Meaning |
|---|---|---|
| `admitted` | `id`; `worker`: the newcomer's worker id; `epoch` and `members`: the worker's view; `seed`: the group's placement seed, a byte string (section 6.2); `earlier`: if the worker knew the newcomer's worker id before this start, the last earlier incarnation it has taken in (section 2.5), 0 if it only saw the worker id in a view or a replica set; left out otherwise | the newcomer may join |
| `joining` | `id`; `reports`: an array of reports, below | the worker is joining itself: it will send `admitted` or close the link once its own join has ended, and another `joining` whenever the reports change |
| `refused` | `id`; `reason`; `message`: text for people; `incarnation`: with the reason `superseded`, the newest incarnation of the newcomer that the sender knows, absent otherwise | the newcomer may not join through this worker; `denied` ends its join, `superseded` has it start over as a later start, below, and any other reason settles this address |

The worker sends its own hello before `admitted` or `joining`, once it has admitted the newcomer's (section 9.1). The newcomer takes `admitted`, `joining`, a `refused` with `superseded` and `start-gone` only from a worker whose hello it has admitted in turn; from any other they count as no answer, so that whoever answers at an address it joins through can neither move its state aside nor teach it a later start. Once it runs, a worker answers a `join` or a `watch-start` only on a link whose hello asks it. On any other link it refuses the request with `denied` and the request's `id`, and the link stays as it was, so one that serves its worker goes on serving. On a link it asks on, the newcomer cannot take any other frame: it refuses it with `not-announced`, and the worker asked closes that link, as on any refusal, rather than send it more that nobody reads.

The reasons:

| `reason` | When |
|---|---|
| `denied` | every member of the group would refuse the newcomer: the worker's admission decision refused it, it runs another service or package, its envelope version is another (section 9.1), or the group's list of members is too large for a frame (section 3.2), so that no member could give it to the newcomer |
| `not-announced` | the worker cannot tell the group: it has left its group |
| `superseded` | the worker has heard of a later start of the newcomer's worker id (section 2.5). A worker refuses the hello of a worker that runs for the same reason |
| `unknown` | any other reason |

A reader MUST treat a reason it does not know as `unknown`. A newcomer refuses those that ask it in the same way while its own join lasts, and its refusal arrives if the peer that asked is live before that join ends. Once the join ends, the newcomer cuts each link on which a refusal has not arrived, and the peer that asked learns only that the link closed: an attempt without an answer (below). A `denied` refusal ends the join, whatever the newcomer does when nobody can admit it: every worker of the group runs the same service and package in the same envelope version, the same decision applies and the list is the same, and the answer shows that the group exists, so the newcomer starts none. Any other refusal is about that worker, not about the newcomer.

An address is **settled** once its worker refused, or once a count of attempts in a row got no answer (3 in the reference implementation). A link that closes before `admitted` or `refused` came is an attempt without an answer. A link that carried `joining` counts no attempt while it is open, however long that is, and its address is not settled. As long as the join lasts, the newcomer asks every address again that did not admit it, settled or not, after a pause (50 ticks in the reference implementation), those that are not settled first. Any answer but a refusal makes a settled address open again.

**Reports.** A worker that is joining tells those that ask it what its own join depends on, so that each can tell when nobody can admit it ([foundations.md, section 13](foundations.md#13-links-admission-and-permissions)). A report is a map:

| Field | Type | Meaning |
|---|---|---|
| `of` | start | the start the report is of |
| `number` | unsigned integer | grows with each change of the report; of two reports of one start, the one with the larger number holds |
| `founds` | boolean, optional | whether the worker may still start a group when nobody can admit it: true for a worker set to `found` until it gives way to another (below), and false from then on, for good; absent means false |
| `on` | array of starts, optional | the starts behind its addresses that are not settled; absent while one of those addresses has not answered `joining` |

A start is a map of `worker` (a worker id) and `incarnation` (section 2.5), which a worker takes for the sender of a frame from the link's peer ID and the hello. The first `joining` on a link holds the sender's own report and those of the starts it depends on, followed through their reports, as far as it knows them; each later one holds the reports with a larger number than the link has carried, and is sent only if there are some. After each frame, both ends forget the reports, of those the link carried, that the sender's own does not lead to. A worker merges the reports of all its open links, and drops those of a link that closes.

A frame MUST NOT carry more than 256 reports, a report MUST NOT name more than 64 starts, and no more than 256 reports may be left on a link after a frame. The receiver closes a link that breaks these bounds, or that does not carry the sender's own report, and takes the attempt for one without an answer, but does not settle the address by it alone. A sender that depends on more starts than that leaves `on` out of its own report: whoever depends on it then takes it for one that anybody may still admit, and does not found.

A worker believes a report only once it has admitted the sender's hello, as a worker of its own service and package; `joining` from any other is no answer.

**A start that was passed.** A newcomer that is refused with `superseded` takes a later incarnation (section 2.5), and from then on it is that start. It asks the worker that refused again at once, with a new hello. Its other requests that are under way stay open: their workers may know a still later start, and a refusal with `superseded` among their answers raises the start again, as the first did, if the start it names passes the newcomer's. A refusal that denies the newcomer counts as it would have. Any other answer to the start before admits nothing: the newcomer closes that request and asks the address again with the new hello, as it does with the addresses that answered `joining` or are asked later. An admission of the new start counts only once every request made before the raise has been answered or its link has closed. No count of ticks ends that wait: a worker that stops answering, as a frozen process does, holds the admission until the transport ends the link at its idle timeout (section 4.2.1: 30 seconds in the reference implementation, which sets it in its QUIC driver); a worker that answers does so at once, whatever its state. Until then, and for as long as it has an admission in hand, the newcomer's report says that it may still be admitted, and it neither fails nor founds a group, whatever the state of its other addresses. So a start that joins passes every start that a worker it asked named in a refusal. A worker it did not ask, or whose link never opens, may still know a later start, and refuses the start once they meet (section 2.5). To each newcomer that waits for it, it sends a new `hello` on the same link, and then a `joining` with the report of its new start. A worker that gets a second hello while it waits takes the reports that follow for those of the new start, and keeps none that the link carried before. Only a worker that is joining sends a second hello on a link.

**When nobody can admit a worker.** Once every address of a worker is settled or answered `joining`, and the same holds for every start it depends on, followed all the way through, no admission can reach any of them. What the worker does then is its program's setting:

| Setting | The worker |
|---|---|
| `fail` (the default) | fails, with the last refusal, or, if none refused, with every address's failure; it waits instead while one of the starts it depends on may found |
| `wait` | keeps asking until it is admitted or denied, or the program drops the start |
| `found` | starts a group, with the listeners it has, and answers `admitted` to those that wait for it, once it gave way to nobody and no other start of its set says that it founds; otherwise its founding waits (below) |

**Several workers set to found.** Of the workers set to `found` whose sets meet, at most one starts a group. A worker set to `found` **gives way** to the smallest start of its set, as far as it knows the reports, whose report says that it founds, if that start is smaller than its own (worker id, then incarnation); it leaves out its own earlier starts and any start that a later start of the same worker passes. From then on its own report says `founds` false, and it never says true again: another may have founded by that word. It starts a group only once its set is closed, it gave way to nobody, and no other start of its set says that it founds. A start gives way only to a smaller one, so no start gives way to itself through others, and the smallest of a set gives way to none. A start can found by an earlier report than another's, as when a crash leaves an address silent and the crashed worker's next start answers there later, but only after every other founding start of its set gave way: the second founder waits for the first, which admits it. The only exception is forcing, below. If none of their addresses leads to another, each starts a group of its own, and the groups do not merge.

**A founding that waits.** A worker set to `found` that does not start a group while its set is closed, or has given way, waits on a start: the one it gave way to, else the smallest other start of its set that says it founds, else one of its set whose report it lacks. It tells its program which (in the reference implementation, `Event::FoundingWaits` and `Founder::waits`), and again whenever that changes. The wait ends only when that start answers again, with an admission or a report, or when the program forces the founding (`Founder::force`); no count of time ends it. A start that is down for good leaves the founding unavailable until it is forced. Forcing starts a group whatever the founding waits on, so forcing while the start it waits on founded a group that this worker cannot reach forms a second group, on purpose: groups that formed apart do not merge until a merge of such groups reconciles them ([roadmap.md](roadmap.md#later)). A worker of an earlier envelope version founds by the rule before giving way, and its hello is refused (section 9.1).

A worker set to `wait` or `fail` is admitted only by workers its own addresses lead to: it learns no address from those that ask it. A worker given no address starts a group. These rules decide which group a worker is in, and nothing about the first set of a key or a hold, which follows from the views of the workers that use it first (section 13, item 26).

A worker that was admitted, but has not received its group's list of workers yet, is **in limbo**. Only a worker in its group gives a newcomer the list: in its answer to the newcomer's membership `join` (section 9.2), or in an exchange of whole lists. A worker in limbo answers no membership `join` and sends no list, so that a list that no worker of the group gave puts nobody in a group, and a worker that takes its list from one in limbo is in limbo too. A worker in limbo admits nobody. It answers a `join` after the same checks as a member (the newcomer's hello passed its admission decision and credential checks, section 14.8, and the newcomer runs the same service and package) with `joining` and the reports of its own join, whose report has no `on` while the start that admitted it runs; once it has the list, it answers `admitted`. That start may be gone before the list comes, and the worker in limbo knows it is once a later start of that worker is known, as from the hello of a link to it, or once a member of the group says so. A link to it that closes, or a membership `join` to its address that cannot be sent, says no such thing: the worker goes on asking it for the list, however long that start is away. To hear a member's word, the worker in limbo sends `watch-start` to the addresses it was given, each on its own link whose hello has `asks` `watch`, the address of the start that admitted it among them while no link to that worker is open, with `start`, the start that admitted it as that start's hello named it (`worker`, `incarnation`), and an `id` of its choice. The worker asked answers `start-gone` with the same `id` and `start` once that start leaves its view: membership holds its worker as dead or left, or not at all, or a later start of it is known, given in `later` (absent otherwise). A later start of the worker watched answers for itself: a start whose count is larger than that of `start` (section 2.5), joining or in its group, answers at once, once the asker has passed the admission a newcomer passes, with its hello and `start-gone` naming itself in `later`. The start watched refuses the watch with `unknown` once it runs, and a start with the same count or a smaller one shows nothing and answers as any other worker. A joining start that a watch names another start of its own worker with the same count first goes on as the start after it, as section 2.5 says, and then answers so. Any other worker asked answers at once if that is so already, and otherwise when its view or the starts it knows change; until it is in its group itself, it keeps the request, and once it is, it answers by its view then. It keeps one request per worker and start, a later one replacing the earlier, drops a request when its link closes, refuses one with `not-announced` once it has left its group, and with `denied` from a peer not of its group. It keeps at most 8 watches under way, the join's limit of requests at once, and takes the addresses in turn on its membership rounds (section 9.2), the only rhythm it keeps: a watch that ended without `start-gone`, as when its link closed or the worker asked restarted, is sent again on a later round, and while more addresses wait than there is room for, a watch that has had a whole round gives way to the next address. A word lost so costs a round, since the worker asked answers at once a start that has left its view. Admitted again, it watches the start that admitted it then. Once the start is gone, the worker in limbo joins again, as the same start, through the addresses it was given and with the same join: it asks them as a starting worker does, and goes on telling those that asked it what it depends on, with reports numbered past those it sent before. If a member's word told it that the start is gone, no number of attempts without an answer settles the address of that start: only an answer does, so the worker neither founds nor fails by that start's silence. Once a worker of the group admits it, it joins the gossip membership through that worker; if its set closes, it does as its founding setting says, so a group that only workers in limbo and later starts of its members still reach starts again only from a start set to found; if no worker admits it and its setting is to fail, or a member refuses it, its start ends, and the program hears why. The join machine's checks, over every order of events in the settings they sweep, show that no worker takes its list from one not in the group, and that where no event is left no worker is in limbo: each ends joined, failed, or waiting as its setting says, because none of its addresses leads to a worker in a group or to one set to found. Two workers set to wait, each knowing only the other, wait. A start that fails closes its links and releases the addresses it listens on before it reports the failure.

**A new start replaces the earlier one.** A worker joins once, when it starts, so a `join` comes from a start that is starting now. If it has heard of a later start of the newcomer since the newcomer's hello, it refuses the request with `superseded`, as it would that hello, and closes no other link. Before it admits the newcomer, the worker that answers closes every other link it holds from a worker of its group with the same worker id whose hello names another incarnation (section 2.5): those lead to an earlier start of the same worker, which is gone. Links whose hello names the same incarnation lead to the newcomer itself and stay open. No answer is waited for. If that process still runs, it learns that it was passed, and ends (section 2.5).

An admitted newcomer derives the salt from `seed`, closes the link, and joins the group's gossip membership (section 9.2) through the worker that admitted it. The other workers learn about it from gossip, and each runs its own admission when the newcomer first opens a link to it. The newcomer's view fills in from membership. The `members` of the answer say which workers the group held: the newcomer's first view is complete once it holds those still alive, the newcomer asks them as it catches up (section 9.5), and a worker in limbo that joins again takes the answer that admits it then as the one it joined with: its `members`, and its `earlier` and `members` for whether it lost its state (section 9.5). An answer with another `seed` comes from another group than the one that admitted it first: the worker takes it as a refusal from that address, which settles it, and goes on with its other addresses.

A worker announces new addresses or a new detail by setting new membership metadata (section 9.2), and leaves by announcing that it leaves. Both reach the other workers by gossip, which report them to their programs as events.

### 9.8 Relayed streams

A worker that cannot open a link to another worker of its group reaches it through workers that link to both. The frames below set up a **relayed stream** between the two, hop by hop over direct links; the two ends then run the relayed link of section 4.4 inside it, and on that link the frames of this section, hello and admission first, as on any link. A relayed link is pooled for the worker it reaches, and carries calls, invocations, callables, sessions, state and membership as a direct link does. Which path a link takes is invisible to services: they name a function, a key or a worker of their group, never a relay.

**Frames.**

| Frame | Fields |
|---|---|
| `relay-open` | `stream`: unsigned integer, chosen by the sender, unique among the streams it opened on this connection; `to`: the peer ID of the accepting end (32 bytes); `from`: the peer ID of the opening end (32 bytes); `hops`: unsigned integer, how many more relays the stream may pass through |
| `relay-opened` | `stream`: the stream is open from here to the accepting end; `credit`: unsigned integer, the first credit for the bytes the receiver sends on the stream |
| `relay-refused` | `stream`; `reason`; `message`: text for people |
| `relay-data` | `stream`; `opener`: boolean, default false, whether the sender opened the stream on this connection; `data`: byte string, bytes of the stream |
| `relay-credit` | `stream`; `opener`, as in `relay-data`; `bytes`: unsigned integer, more credit for the bytes the receiver sends on the stream |
| `relay-close` | `stream`; `opener`, as in `relay-data` |
| `relay-held` | `stream`: the receiver's `relay-open`, which a hop holds until its view holds both ends, or until it has room for the stream |

Both sides of a connection open streams, so a stream on a connection is named by its `stream` id and by which side opened it: a receiver looks up `relay-data`, `relay-credit` and `relay-close` by `stream` and the opposite of `opener`. `relay-opened` and `relay-refused` answer the receiver's own `relay-open`, and `relay-held` tells of it before the answer.

**Credit.** On each connection a stream crosses, each side grants the other **credit**: how many bytes of `data` it may send there. The side that answers `relay-open` grants the first credit for the opener's bytes in `relay-opened`; the opener grants the first credit for the answerer's bytes with a `relay-credit` once it has the answer. Each `relay-credit` adds to what was granted before. A sender MUST NOT send more bytes of `data` on a stream than it has been granted and not yet used, and MAY cut its bytes into `relay-data` frames of any size to fit; a receiver that gets more MUST close the stream, on both sides if it passes it on. A side grants only what it can hold:

- An end grants at most its **window** of bytes it has received and not yet read, and grants again as its session reads them.
- A relay grants, for each direction of each stream it passes on, at most its window minus the bytes of that direction it holds: granted and not yet received, received and waiting for the next hop's credit, or passed to the next connection and not yet written to it. It grants again as those bytes leave, once they add up to at least half a window. It reserves both windows of a stream when it accepts the stream (step 6 below), so what it holds for every stream it passes on stays within its **total**.

Credit is counted in bytes per stream, so a stream never waits for another stream's credit, and a sender behind a slow hop waits for credit rather than filling the relays' memory. The reference implementation uses a window of 128 KiB and a total of 64 MiB, which the program may change.

| `reason` | When |
|---|---|
| `hop-limit` | `hops` is 0 at a relay |
| `unreachable` | the receiver found no path to `to`, or is leaving its group |
| `denied` | the sender is not an admitted worker of the receiver's group, or membership holds the worker named by `from` dead or gone |
| `busy` | the receiver passes on, or holds, as many streams of that connection as it allows |
| `invalid` | `to` or `from` is not 32 bytes |

**Reachability.** A worker learns that it cannot link to a worker when opening a direct link to it opens no connection (section 9.2). A worker that answered and turned the link down is not one it cannot link to. That worker is then **unlinked** until the worker's next membership round (section 9.2), until membership brings news of it (it joins, recovers from a suspicion, or announces new metadata), or until a direct link with it opens, whichever side opens it: meanwhile the worker reaches it through relays, and does not dial it as a relay. No count of rounds or of time keeps it unlinked longer. Each worker lists in its membership metadata, under `via`, up to three workers that hold a direct link to it, chosen from its pooled direct links by `place(salt, links, service_id || "/via", u64be(own worker id), n)` with `n` the smaller of 3 and the number of those links; a worker that opened every one of those links itself uses 8 for 3, since every path to a worker that accepts no links runs through a link it holds, and announces a change at most once a second. Such a worker, which accepted none of the direct links it holds, also sets the metadata key `via-dialled` to `1`, and drops it in the same announcement that lists a link it accepted: the flag says that only the workers it dialled can reach it, a fact only it knows. Its list then names as many of them as fit, at most 8. Another worker never infers the flag from the length of a list, and reads a worker that sends none as one that accepted a link; workers of earlier versions send none, so a last relay orders the candidates to them as it would without the flag: less precisely, never wrongly. This is the only reachability state that travels: a few worker ids per worker, whatever the size of the group, and no routing tables. A `via` list only orders candidates; it grants nothing. A worker whose `relay-open` for `d` with `hops` set to `h` a relay refused with `unreachable` marks that relay for `d` over `h` relays: it tries it after every candidate that is not marked, so the next attempt moves on to the next candidates first, and never leaves it out. The mark holds until `d`'s `via` differs from what it was when the mark was made, a link to the relay or to `d` opens, or membership gives its verdict on either; no count of rounds ends it. No other refusal marks a relay, nor does a link that closed or a `relay-open` that was given up.

**Links to a hold's voters.** A worker that contends for a hold opens a direct link to each of the hold's voters that no open direct link serves and no dial is under way to, also to one that is unlinked, in the background: what it sends meanwhile goes through relays, and nothing waits for the dial. A dial ends on events only: a link that opens, a connection that fails, membership suspecting the voter, or its verdict; each dial has a number, and one that suspicion or the verdict ended runs on, as the dials to one address take turns, but its outcome counts no more. A voter is dialed at most twice in a round: after a dial that ended without a link, or a direct link that closed, it is dialed again when the hold's voters change or its link closes, until it was dialed twice, and otherwise at the next membership round, however often its links open and close. A direct link that opens takes the place of a relayed one to the same worker in the pool. A contender so holds at most as many of these links as the hold has voters; its frames to them take one hop, and each voter sees a path from it, as a handover to it needs (section 7.5, voter rule 5). Where no direct link can open, a voter may see no path, refuse the handover with `no-path`, and the handover falls back to a plain release.

**Path choice.** The opening end orders candidate relays for the worker `d` it wants to reach in five classes, leaving out itself, `d` and unlinked workers that it would have to dial ([placement.md, "Relays"](placement.md#relays), which also defines a listed path):

1. the workers that `d` lists in `via` that it holds an open direct link to;
2. the workers it holds an open direct link to that a listed link joins to a worker `d` lists: one lists the other in `via`;
3. the other workers it holds an open direct link to;
4. the other workers that `d` lists;
5. the rest of its view.

Classes 1 to 3 need no dial and come before every class that does; among them the listed paths come first. Classes 2 and 3 come apart only while the stream may still pass through two relays. For the last relay, the candidates are only the workers it holds a link to and the workers `d` lists, never the rest of its view: class 1; then the workers it holds a link to whose own `via` lists `d`; then its other links; then class 4. If `d` sets `via-dialled`, class 4 comes right after the held workers that list `d` instead, before the relay's other links: by `d`'s word, only the workers it dialled lead to it. A `via` list and its flag are hints, never filters: no worker the relay holds a link to is left out for not being on the list, so a flag that went stale only makes a path come later. Each class is ranked by

```text
place(salt, class, service_id || "/relay", u64be(s) || u64be(d), len(class))
```

where `s` is the worker that orders them, so that the workers that need a relay to one worker spread over the relays it lists. Marked relays then go last, in the same order. It tries the candidates in that order, each over its own direct link, opening at most three streams and dialing at most six candidates in one attempt, and sends `relay-open` with `to` and `from` set to the two ends' peer IDs (`to` from `d`'s `peer` metadata, which MUST hash to `d`'s worker id, section 2.4), and `hops` set to its hop limit (2 by default). With current records, whenever a listed path to `d` exists, the first stream goes along one.

**Giving up.** No deadline bounds an attempt, nor any of its steps but its dials, which stay bounded by their count of ticks (section 9.2). A worker waits on each candidate until it answers, and gives it up, to try the next, only on an event: the link to it, or the stream, closes; or membership suspects it, declares it dead or sees it leave. A candidate that answers `relay-held` is not given up, as a hop on its path holds the stream until membership brings an end there, or until it or the next hop has room for the stream (below), and the worker tries its next candidate meanwhile, while the held stream stays open and may still answer. It takes the first stream that opens, and gives up every other with `relay-close`. A held stream counts within the three streams and six dials of the attempt, so holds never add streams to it. It gives up the whole attempt when membership suspects `d`, declares it dead or sees it leave, and sends no `relay-open` for it afterwards. The relayed link's TLS handshake and hello (section 4.4) end the same way, on the stream closing or that verdict on the relay or `d`. A worker that gives up a `relay-open` that has not been answered sends `relay-close` for it, so that the hop gives up too; an answer that comes afterwards is ignored.

**At a relay.** A worker that receives `relay-open` for another worker:

1. refuses with `denied` unless the sender is an admitted worker of its group;
2. holds the stream while `from` or `to` names a worker it has not heard of yet, one the opener's view holds that its own view does not, and on which membership gave no verdict. Membership brings that worker (section 9.2), and the hold is the event that ends the wait, as no other event would come to the opener. Its own view holds both already, and it may have no way to this relay but back along the stream. It answers `relay-held` once, takes one of the places of its connection as in step 6, and no windows, and waits until its view holds both ends, or until membership holds one of them dead or gone, or until its sender gives up (`relay-close`, or the connection closes), or until membership suspects the sender, declares it dead or sees it leave after the `relay-open` came. When its sender gives up it answers nothing; when membership doubts the sender it refuses with `unreachable`. Otherwise it frees the place and goes on with step 3. A `from` that is never admitted holds the place only while the sender's connection holds the stream, and the sender is an admitted member that gives up as its own opener does. The hold grants nothing. The stream is served only once the view holds both ends, and the accepting end still checks, in the TLS session, that the other end is `from`;
3. refuses with `denied` when `from` names no worker of its view, as membership holds it dead or gone;
4. refuses with `unreachable` while it is leaving its group, and when `to` names no worker of its view;
5. refuses with `hop-limit` if `hops` is 0;
6. refuses with `busy` when it already passes on or holds as many streams that came in on that connection as it allows (32 in the reference implementation). That refusal is final for the `relay-open`. A place of the connection comes free only as a stream of the sender on it ends, which the sender sees, as the stream's opener or as a relay that passes it on, and a sender that waits for a place asks again then (step 8, and section 9.5 for the catch-up). A stream of the sender on that connection that ended after the refused `relay-open` went frees a place as well, as the receiver refused it before it heard of that end. Past its total, when it already passes on its maximum of streams (256), or the two windows of a new stream would not fit, it holds the stream instead. It answers `relay-held` once, unless it did in step 2, takes one of the places of the connection and no windows, and waits until a stream it passes on ends and the stream's turn comes, or until its sender gives up or membership doubts the sender, as in step 2. The streams that wait are served one connection at a time, in turn by connection id after the connection served last, and the oldest stream of each connection first, so the streams of one connection never keep another's waiting, however many it sends. Then it reserves the two windows, as for a stream that came while there was room, 256 KiB with the reference window. A held stream holds no bytes and no windows, only its turn and the task that waits, under 4 KiB in the reference implementation. One connection holds at most 32 streams in all, held or passed on, so the held streams of one connection take at most 128 KiB, those of a relay with `c` connections at most `c` times that, and its windows stay within its total. The streams of one connection never take another's places;
7. otherwise opens a stream to the worker `to`, with `hops - 1`: over a direct link it holds to `to` that may serve it (section 9.2); else, while `hops - 1` is at least 1, through its own candidate relays for `to` (as above, for a path of `hops - 1` relays, without the sender and `from`), those it holds links to before any it would dial; else over a direct link it dials to `to`, unless `to` is unlinked for it. The end comes last: the stream came because its sender could not link to `to`, which may accept no links;
8. passes a `relay-held` of the next hop back to its sender, once per stream, and not at all if it held the stream itself (step 2 or 6), as it said so then; and tries its next candidate meanwhile, as an opener does. When every candidate it tried answered and one of them refused with `busy`, it holds the stream too, answering `relay-held` if it has not yet, since that hop has no place for one more stream of this relay's connection, and one comes free as a stream of this relay through it ends. Then it tries its candidates again, within the same limits each time, until a stream opens, none refuses with `busy`, or the sender gives up or the doubts above end it;
9. answers `relay-opened` with its first credit once the next hop did, grants the next hop its first credit, and then passes the bytes of every `relay-data` of either stream on to the other as the other's credit allows, and every `relay-close`; or answers `relay-refused` with the last reason it got. The next hop may close the stream right after it answered `relay-opened`, before the relay passed the stream on. That `relay-close` still ends the stream, and the relay answers `relay-refused` with `unreachable`. An opening end does the same, so a `relay-close` that comes before it uses the stream ends it, and it tries its next candidate.

A stream therefore passes through at most as many relays as the opening end's hop limit. A relay reads only these routing fields and the credit: `data` is the TLS session of section 4.4, which a relay passes on unchanged, though not necessarily cut into the same frames.

A relay gives up as an opener does, on the same events for its own candidates, for `from` and for `to`; for `from`, only on what membership says of it after the `relay-open` came. The `relay-open` shows that `from` is alive: membership suspects, from time to time, a worker that some members cannot probe directly, until it refutes that, and a suspicion that stood before the stream came is older than the stream. It also gives up the whole attempt, and answers nothing, when its sender gives up: when `relay-close` comes for the stream before it answered, or the connection it came on closes. A relay MUST treat a `relay-close`, or the end of that connection, as the sender giving up, whatever version the sender speaks, so that it never waits for a sender that went away. A `deadline-ms` field that a sender of an earlier version adds is ignored.

**At the accepting end.** A worker that receives `relay-open` with its own peer ID as `to` refuses with `denied` unless the sender is an admitted worker; holds the stream while `from` names a worker it has not heard of yet, as a relay does (step 2 above), answering `relay-held` once and taking one of the places of the sender's connection meanwhile; then refuses with `denied` unless `from` names a worker of its view, and with `unreachable` while it is leaving its group; otherwise it answers `relay-opened` with its window as credit and runs the TLS server of section 4.4 on the stream, expecting `from`, until the handshake ends, the stream closes, or membership suspects `from` or the sender, declares it dead or sees it leave, after the `relay-open` came: as at a relay, a suspicion that stood before is older than the stream.

**Ends and failures.** When a connection closes, every stream on it ends: a relay sends `relay-close` on the other side of each stream it passed on, and an end's relayed link ends, failing the requests open on it with `unavailable` (section 9.1). Relay frames travel on direct links only; a worker ignores them on a relayed link. A worker that receives `relay-data` from a member of its group for a stream it does not hold answers `relay-close` for it, so that a hop that still passes the stream on hears that it ended. It answers once per stream for as many such streams of each connection as it remembers (32 in the reference implementation), and once it forgets one to remember the next, at most once for each frame. It answers no such frame from a peer that is not a member. Nothing answers a `relay-close`, so the answers cannot feed one another. An honest hop sends no more than its credit before it hears, and a hop that sends past its credit gets no more than one close for each frame it sends. A relayed link stays in use until it ends; the next link to that worker is tried directly first, unless it is still unlinked.

**One path per pair.** Two workers may each open a relayed link to the other at once. Both then pool the link opened by the worker with the smaller peer ID (compared as 32-byte strings), so that both use the same path; the other carries only what was already sent on it.

**Beside a dial.** A worker that dials a member directly does not make a frame for it wait on the dial alone. Once it knows a relay path to the member and the dial is due a relayed open, it opens a relayed link alongside, and the first link to open carries the frame and those after it. A dial to a member out of the worker's reach (section 9.2, reach) is due one at once, at the call or as the member leaves the reach during the dial. A dial to a member in reach is due one once a round of membership has ended since the call, so a dial that opens within a round, as nearly every dial does while a group forms, never races and costs no relay stream, and one that hangs gives way one round later. A dial that never ends then holds a frame up for at most a round while a relay can carry it, and no timer but membership's rounds decides between the two. Each runs to its own end. The dial reports to the links machine as any dial does, and a relayed open that fails leaves the frame to the dial, after which a relayed open follows a failed dial as before. Every caller meanwhile shares the dial to an address and the relayed open to a member, so at most one of each is under way per member. A relayed link that a worker opens never takes the place of an open direct link to the same start. If a direct link opens first, the relayed open closes its stream before it says hello, so that the peer never pools it either, and the frame goes on the direct link. If the direct link opens between the relayed link's hello and its pooling, the opening end closes the relayed link rather than pool it. A direct link that opens after a relayed one replaces it as any newer link does (section 9.2). The rule binds the worker that opened the relayed link and not its peer, as only the opener knows that its own direct link is open. A peer's relayed link that comes while the peer's direct link here looks open may be the peer's way around a half-open link, and takes the place with the direct link asked to echo (section 9.2).

**Failover.** A call over a relayed link whose relay fails is sent again through the next relay only when the function's law allows it (section 9.3).

### 9.9 Service descriptions and calls between services

A component in kernel mode (section 8.4) reaches the other services of its root cluster through `dynamic`: it lists them, reads what each exports, and calls any of their functions by name. This section specifies what it reads and how its calls travel.

**Directory.** The program that embeds the host says where the root cluster's services are when it grants kernel mode: either the root cluster's service manager, whose `manage.status` (section 9.10) lists the services and the worker addresses of their running workers, or a list the program that embeds the host keeps itself. `dynamic.services` reads that source again on every call. A call to a service reads it once and keeps it; it reads it again, once, when the list has no such service, or when no listed worker of the service could be reached and nothing was sent.

**Descriptions.** A **service description** is a NoxDataType map that says what a service exports, with the types and laws of its functions. It comes from the service's installed package, when the host has it, or else from the `describe` call (section 9.3) to one of the service's workers. A hosted worker describes its component and manifest; a worker of a program's own functions describes their names and laws only.

| Key | Value |
|---|---|
| `service` | text: the service id (section 8.4) |
| `version` | text: the service's version; absent when it has none |
| `digest` | text: the package digest, hex (section 8.3) |
| `mode` | text: `user` or `kernel` for a package (section 8.4), `program` for a program's own functions |
| `interfaces` | list of interfaces, in the component's order |
| `types` | map from `interface#name` to a named type |

An **interface** is a map of `name` (the full interface name; for a program's own functions, the part of their names before the first `.`), `docs` (text, absent when empty), `wit` (the interface's WIT text, absent for a program's own functions) and `functions`, a list of functions. A **function** is a map of `name` (as the Component Model names it: `echo`, `[constructor]session`, `[method]session.greet`, `[static]session.find`), `docs`, `params` (a list of maps of `name` and `type`), `result` (a type, or null when it returns nothing), `law` (text, section 8.4) and `effect-key` (text). `docs`, `law` and `effect-key` are absent when there is none; `params` and `result` are absent when the types are unknown, as for a program's own functions.

A **type** is text for a primitive type (`bool`, `s8` to `s64`, `u8` to `u64`, `f32`, `f64`, `char`, `string`), for `callable` (the platform's untyped callable) and for `error-context`, and otherwise a map with one entry: `{"list": type}`, `{"fixed-list": {"type": type, "length": n}}`, `{"map": {"key": type, "value": type}}`, `{"tuple": [type, ..]}`, `{"option": type}`, `{"result": {"ok": type or null, "err": type or null}}`, `{"own": name}` and `{"borrow": name}` for a resource handle, `{"future": type or null}`, `{"stream": type or null}`, and `{"type": name}` for a named type. A **name** is `interface#name`, with the full name of the interface that defines the type; a type that another interface brings in with `use` is named where it is defined. A **named type** is a map of `docs`, `kind` and the kind's own key: `record` with `fields`, a list of maps of `name` and `type`; `variant` with `cases`, a list of maps of `name` and `type` (null for a case without payload); `enum` with `cases` and `flags` with `flags`, lists of text; `resource`, with nothing else; and `alias` with `type`.

**Calls.** A component in kernel mode calls `dynamic.call(service-id, function, args)` with the function named as in section 9.3, and the arguments as a payload whose value is a list, one value per parameter. Its host:

1. refuses a call to the component's own service with `invalid`: those are calls within the group (section 9.3);
2. finds the service (above) and its description, and refuses a function the description does not have with `not-found`;
3. sends a `call` with `any` set (section 9.3) to one of the service's listed workers, in an order drawn for the call (step 4), over a link that its own worker opens to that worker. The receiving worker runs it or forwards it once, by load, within its group. Callables in the arguments are lent on that link, and those in the result are borrowed from it (section 9.4), so they work across services as within one;
4. moves on to the next listed worker when a link does not open, since nothing was sent; sends the call on to the next worker when it was refused, since nothing of it ran, whatever the function's law, and this counts as no send; and sends the call again, to the next worker, only when it failed with `unavailable` and the function may repeat by the description: its law is `read-only` or `idempotent`, or it is `once` and names an effect key (section 9.11). A call that a worker answered with `timeout` when the caller's own deadline was at most 2 ticks of its pacer away is not sent again: every attempt shares the deadline that the worker saw pass, though its clock may run a little ahead of the caller's. An earlier `timeout` is the callee's own, as the function or a call it made may give, and the call is sent again as for `unavailable`. The call fails with `refused` only if no send of it may have run, as in section 9.3. Every send of the call carries one request id, and the listed worker it starts from is drawn at that id (label `retry-order`, section 6.10), so that every send keeps one order. A function without a law is `once`. A call is sent at most three times in all, besides the sends refused, to six of the listed workers at most, those that refused it or opened no link among them, and every attempt shares one deadline, 10 seconds in the reference implementation;
5. returns the result's value, its callables as handles, and its sessions as `dynamic.session` handles (below).

**On whose behalf.** A component in kernel mode acts as its caller, never as itself. While it runs a call that presented a credential (section 14.9), each call its host sends for it, through `dynamic`, a session or `manage`, presents that caller's credential, attenuated by one block (section 14.4). For `dynamic` and a session, the block restricts it to the action `call`, to the service called, and to the peer ID of the component's own worker. For `manage`, it restricts it to the actions `call` and `manage` and to that peer ID, and names no target, because the service manager decides which services its caller manages (request `manage <service>`, section 14.6). The callee checks the copy as any caller's, and the copy is good for nothing else. A call the component makes while it runs no call for a caller, or for a caller without a credential, presents no credential. A credential that cannot take one more block within the limits of section 14.1 is not presented, and the call fails with `denied`: without the block, whoever received it could act as the caller.

**Sessions between services.** The worker that runs a call returns each session as `session:<n>` (section 9.3). The host finds them where the function's result type, from the description, holds a resource handle, replaces each by `session:<i>`, its position in the list of sessions the host returns with the value, and keeps each with the link it came on. `dynamic.session.open(service-id, resource, args)` calls the resource's constructor, `<interface>.[constructor]<resource>`, and returns its session, or the constructor's `err` as `remote`. `session.call(method, args)` sends `<interface>.[method]<resource>.<method>` with the session's text as the first argument, on that link only and once, whatever the law: the session exists on that worker alone. Dropping the handle sends `drop-session` on the link.

### 9.10 The service management contract

The service management interface, `noxerve:platform/manage`, is a contract between two services: the root cluster's **service manager**, which implements it, and components in kernel mode, which call it. NoXerve defines the contract and implements no manager. A manager's workers answer calls named `manage.<function>`, with the arguments and results of the WIT converted to NoxDataType values as for any call (section 9.3): a record is a map by field name, an `option` is null or the value, an `enum` is its case as text, and a `u64` generation is an integer. A function's `error` is the call's failure, whose kind is the error's case.

| Function | Arguments | Result | Law |
|---|---|---|---|
| `manage.status` | none | `deployment` | `read-only` |
| `manage.start` | service id (text), `bounds` | epoch | `idempotent` |
| `manage.stop` | service id (text) | epoch | `idempotent` |
| `manage.apply` | a list of `wanted` | epoch | `idempotent` |
| `manage.rollback` | none | epoch | `once` |
| `manage.logs` | service id (text), cursor (text) | `output` | `read-only` |

| Record | Fields |
|---|---|
| `bounds` | `min`, `max`: integer or null |
| `deployment` | `generation`: integer; `services`: list of `service-status`; `workers`: list of `worker-status`; `unreachable`: list of node names (text) |
| `service-status` | `id`, `version`, `digest`: text; `exports`: list of text; `kernel`: boolean; `bounds`; `running`: integer |
| `worker-status` | `service`, `digest`, `node`: text; `worker`: integer or null; `state`: `starting`, `waiting`, `running`, `restarting` or `stopping`; `addrs`: list of text, the worker address first; `restarts`: integer |
| `wanted` | `digest`: text; `bounds` |
| `output` | `parts`: list of `log-part`; `cursor`: text |
| `log-part` | `service`, `node`: text; `worker`: integer or null; `text`: text |

The laws are part of the contract: a manager registers each function with the law above, and a caller's host repeats a call by that law (section 9.9). `start`, `stop` and `apply` are idempotent because a change that leaves the deployment as it is makes no new epoch: the manager answers it with the current one. The deployment's **epoch** numbers its successive sets of services (the WIT field `generation`, planned to be named `epoch`); `rollback` applies the set of the previous epoch under a new epoch. A **cursor** is opaque to the caller: `logs` returns the output written since it, and the cursor to pass next; the empty text starts with the latest output.

**Many users** (planned, [users.md](users.md#deployments-one-per-user)). Each user has a deployment of their own, and the administrators keep the cluster record, so there is no one deployment and no one sequence of epochs. Every `manage` function acts on the deployment of the call's calling account, and its epochs are that deployment's, so two users' calls never contend; `status` shows only that account's installations and the shared services it may call. An administrator's call acts on the cluster record's entries, with the epochs of each entry. NoXerve's release and the service manager itself are installed as the cluster record's platform entry, not in any user's deployment.

A host finds the manager as the program that embeds it says when it grants kernel mode (section 9.9): at the addresses it names, or as the service its list shows exporting `noxerve:platform/manage`. With no manager, every `manage` function fails with `unavailable`.

### 9.11 Effect records

A `once` function whose law names an `effect-key` (section 8.4) runs at most once for each value of that parameter, across all the workers of its service, their crashes, and every retry and copy of its calls: the callee's NoXerve keeps an **effect record** for each key it has taken, in the service's register named `noxerve:effects` (keyed state with `linearizable` consistency, section 9.5; a name that no service can declare, since a declared name has no `:`). This makes such a function one that may repeat (section 9.3).

**Hashes and slots.** For a call of `function`, by its full name `interface.function` with the interface's full name, whose key parameter holds the value `v` and whose arguments are `args`:

```text
key   = BLAKE3-derive-key("noxerve 2026 effect key",
            u64be(len(function)) || function || cbor(v) || account)
args  = BLAKE3-derive-key("noxerve 2026 effect arguments", cbor(args))
slot  = (u64be-decode(key[0..8]) × 1024) >> 64       128-bit; 0 to 1023
register key = u64be(len(function)) || function || u64be(slot)
```

where `cbor` is the encoding of section 5 (of `args`, the array of the arguments), and `account` is the calling account, for a call that presents a credential (section 9.3) the 32-byte key of its issuer, `u64be(len(subject))` and its subject, and empty for a call without one, so that two accounts never share a key. Callers without a credential therefore share one key space for each function. One that guesses the value another named reads that call's recorded outcome, or claims the key first and so blocks it. A service whose keys must stay apart between such callers asks for credentials (section 14) or names keys by values its callers cannot guess. The keys that NoXerve is to name itself for every call that changes something (exactly once by default, planned) are unguessable. A root's key is to take in 128 bits that its rooting start draws at random when it opens, a secret its caller presents with every copy and that the start's register keeps, and a child's key derives from its parent's, so a key not seen takes about 2^127 guesses. Request ids carry their root's coordinates in clear, which never yield the salt, and a copy whose salt is not its start's is to be refused with `denied` before it claims. The check reads the start's register, the read a claim of an empty key makes anyway for the start's floor, so it adds no message. A client start is to count against its account's quota of open starts. A new start that finds the quota full closes the account's oldest client start that has no open root, whose copies then answer with a settled failure, or is refused if every one has an open root, a definite refusal of the failure kind `busy` that the multi-user design is to add. The start of a caller without a credential is to close with its connection. A slot holds the records of every key that falls in it, and one **floor** per worker whose roots used it.

**Slot value.** The register holds the slot as a NoxDataType byte string whose bytes are:

```text
slot   = u8(1) || u32be(n) || record × n || u32be(m) || floor × m
record = key[32] || args[32] || u32be(u) || root × u || state
root   = u64be(worker) || u64be(incarnation) || u64be(number)
state  = u8(0) || u64be(worker) || u64be(incarnation) || u64be(run)    running, under this claim
       | u8(1) || u32be(len) || outcome                                done
floor  = u64be(worker) || u64be(incarnation) || u64be(number)
```

Records are in ascending order of key, roots in ascending order of (worker, incarnation, number), floors in ascending order of worker, with no repeats; every record has at least one root, and nothing follows the last floor. A reader refuses any other bytes. A slot with no records and no floors is written as no value. The **outcome** is the CBOR of a map with one entry: `{"value": v}` for the function's result, or `{"failure": f}` with the failure map of section 9.1. A result that holds callables is recorded as a `failed` failure, since a replay cannot give them again; a failure of the run with `unavailable` or `timeout` is recorded as `failed`, since the function ran.

A **claim** names the worker that runs an attempt, its incarnation and a run number unique within that start. A floor `(w, i, n)` closes every root of worker `w` with an incarnation below `i`, and every root of incarnation `i` with a number below `n`.

**Collection.** Before it decides, a worker **collects** the slot it read, by what it knows of marks and starts (section 9.3), with `RETAIN = 1024`:

1. For each root of each record whose incarnation is above its worker's floor's (or whose worker has none), the floor becomes `(worker, incarnation, 0)`.
2. For each floor `(w, i, n)`: if the start `(w, i)` is over, `n` becomes 2⁶⁴ − 1; otherwise, if the worker knows a mark `μ` for `(w, i)`, `n` becomes `max(n, μ − RETAIN)` (0 if `μ < RETAIN`).
3. A record goes if its floors close every one of its roots, and it is done or its claim has stopped. A claim has stopped when its start is over, or, on its own worker, when no attempt of it still runs there.

Floors only rise, so a root closed once stays closed. A record outlives its roots by `RETAIN` roots of their caller's start: a call that repeats one of the caller's last 1024 calls still finds it. Nothing in collection reads a clock.

**An attempt.** A worker first admits the call, past every limit that could refuse it, and holds it unstarted. A refusal comes before the attempt, so it leaves the slot as it was, and the call goes to another worker (section 9.3). An admitted attempt holds what the run needs, a task slot and the room for its arguments and callables, only while it may run. When it comes to wait for another attempt (step 8), it lets them go and waits with nothing but its place among the worker's **waiters**. An account's waiters on a worker are bounded by its share of them, by the same rule as its share of staged callables, so one caller's copies never keep another's calls out. Once an attempt has read the slot, no failure of it is `refused`, since another copy of the call may run, so a copy past its share fails with `unavailable`. A copy that finds the attempt it waited for done answers with the recorded outcome and never takes a slot. One that comes to claim admits the call again first, before it writes, so that a failure there still leaves the slot as it was. An attempt decides before it claims: past the call's deadline it answers `timeout` and leaves the key unclaimed, so that a later copy runs. Once it claimed, it runs. A worker runs an attempt of a call of such a function, whose root is `r`, under a claim `c` of its own, by reading the slot, collecting it, and taking the first step that applies:

1. The record of `key` is running under `c`: **run** the function (an earlier compare-and-set of the attempt took effect after all, perhaps after `r` closed).
2. `r` is closed, by a floor of the collected slot, by a mark the worker knows, or because its start is over: refuse with `unavailable`, settled, since the key's first run may have taken effect and the copy's outcome is unknown.
3. No record of `key`: **claim**. Write the collected slot with a record of `key`, `args`, the root `r` and the state running under `c`, by compare-and-set from the value read; if it took effect, run the function, and otherwise read again.
4. The record's `args` differ: refuse with `invalid`.
5. `r` is not among the record's roots: **adopt**. Write the collected slot with `r` added, by compare-and-set, and read again.
6. The record is done: answer with its outcome.
7. The record runs under a claim that has stopped: write the record done, with the outcome `{"failure": {"kind": "unavailable", ...}}` saying that its effect may or may not have taken place, by compare-and-set, and read again. A caller reads `unavailable` as an unknown outcome, never as the function's own failure. The failure is `settled`, so no one sends the call again, and so is the refusal of step 2. A record written by an earlier release keeps `failed` there, and answers so, and `failed` is never sent again either. A worker of an earlier release ignores `settled` and may send such a call again after `unavailable`, if its law lets it repeat. The copy meets the same record or the same floor and answers the same, so it costs a round trip and runs nothing.
8. Otherwise another attempt runs, under claim `c'`: wait for it to end (below), then read again, until the call's deadline.

**Waiting for another attempt.** An attempt that waits for an attempt of its own worker reads again when that attempt ends. One that waits for an attempt of another worker sends that worker, `c'`'s worker, an `effect-wait` frame, and reads again when an `effect-done` for `c'` arrives, when the view changes or a member's status does (`c'`'s start may be over), or when its link to that worker closes (the frames on it may be lost; reading again sends a new `effect-wait`). A waiting attempt reads nothing on a timer. A worker that receives an `effect-wait` for a claim of its own start whose run still runs keeps the sender, and sends it an `effect-done` for the claim once the run ends, whether it wrote the outcome or the record no longer runs under the claim; for any other claim it answers with an `effect-done` at once. Both frames are accepted only between workers of the same group:

| Field | Type | Meaning |
|---|---|---|
| `key` | byte string | the effect key's 32-byte hash, `key` above |
| `claim` | map | the claim: `worker`, `incarnation` and `run`, unsigned integers |

A read or a write of the slot that fails with `unavailable`, `timeout` or `refused` is tried again at the worker's own pace (2 ticks of its pacer in the reference implementation), until the call's deadline.

After the function runs, the attempt reads, collects and writes the record done with its outcome by compare-and-set, as long as the record runs under `c`; then it answers with the outcome. If the call's deadline passes first, it answers and goes on recording in the background, its claim still running, until the outcome is written or the record no longer runs under `c`. Every few of its membership rounds (10 in the reference implementation), a worker also collects each slot it has written, and writes any record that runs under a claim of its own start that stopped done as above.

Each of these writes is one compare-and-set on one register key (section 7.4): no lock, no leader, and no order among keys. A run takes effect only after its claim did, so a crash leaves a claim without an effect, never an effect without a claim, and a claim is never run twice. [`spec/vectors/effects.json`](../spec/vectors/effects.json) lists key hashes with their slots and register keys, argument hashes, root and child request ids, and slot values with their bytes.

## 10. Versioning and extension

This document is version 0 of the protocol, a draft. The wire identifiers below each carry their own number and change only when their bytes change:

| Identifier | Value | Versions |
|---|---|---|
| QUIC ALPN | `"noxerve-link/1"` | the QUIC profile (section 4.2) |
| QUIC stream header | `"NXL1"` | the frame stream (sections 3, 4.2.4) |
| Unix header | `"NXU1"` | the Unix handshake and frames (sections 3, 4.3) |
| Relay ALPN | `"noxerve-relay/1"` | the session of a relayed link (section 4.4) |
| Relay stream header | `"NXR1"` | the frames inside that session (sections 3, 4.4.3) |
| Unix labels | `"noxerve unix link v1: ..."` | the signed transcripts (section 4.3.2) and the exporter (section 4.3.6) |
| Proof labels | `"EXPORTER-noxerve hello proof"`, `"dial"`, `"accept"` | the proof of a shared secret in a hello (section 9.7) |
| Salt context | `"noxerve 2026 cluster salt"` | the salt and every placement result (section 6) |
| Platform WIT | `noxerve:platform@0.1.0` | the contract between a hosted service and its host (sections 8.4, 8.5) |
| Signature file | `"NXS1"` and the label `"noxerve package v1: signature"` | package signatures (section 8.7) |
| Revocation list | `"NXV1"` and the label `"noxerve package v1: revocations"` | revocation lists (section 8.9) |
| Threshold keys | `"NXK1"`, `"NXH1"`, `"NXN1"`, `"NXC1"`, `"NXQ1"`, `"NXZ1"`, `"NXD1"`, `"NXE1"`, the label `"noxerve key record check"` | key records, shares and the values of key generation and signing (section 8.10) |
| Unsigned credential | `"NXI1"` | a credential for a threshold issuer key to sign (section 8.10) |
| Envelope | `version` in the hello (section 9.1) | the frames of section 9 |
| Credentials | Biscuit version 3, with the root key id of section 14.1 | caller credentials (section 14) |

Rules:

1. A change to the bytes of a link's handshake, header or framing MUST come with a new ALPN ID or header, and for the Unix link new labels. A side MUST refuse an ALPN ID or header it does not know; it MUST NOT guess.
2. A link MAY offer several ALPN IDs to let peers of different versions meet; the connection then follows the version TLS negotiated.
3. A frame names its kind by the single key of its CBOR map (section 9.1). A frame that does not decode ends the connection, and so does a hello with another version. A change to a frame's fields, or to what an answer lets its receiver do, MUST raise the envelope version. (Planned, step 1 of the [roadmap](roadmap.md#the-move-to-the-webassembly-library): a hello carries a range of envelope versions, and only a hello whose range shares no version with the receiver's ends the connection; see section 9.1.)
4. Any change to the salt or score functions of section 6 changes almost every placement, so it MUST come with a new salt context string, and all workers that place work together MUST use the same one.
5. NoxDataType receivers refuse unknown kind names (section 5.4), so a new kind MUST NOT be sent to a peer that has not shown it understands it. Peers will show it with a higher envelope version in their hello (section 9.1).
6. Manifest readers refuse unknown keys (section 8.4), so a manifest that uses a new key is readable only by implementations that know it. New keys MUST be optional, with defaults that behave as an implementation that does not know the key.
7. Values in this document marked as the reference implementation's local choices (timeouts, keep-alive intervals) MAY differ between implementations.

## 11. Security considerations

The threat model is the one in [security.md](security.md): processes fail by crash or crash-recovery, and a Byzantine worker is detected and evicted, not masked (planned); quorums are majorities of each replica set; services are untrusted code; links are untrusted.

- The QUIC link authenticates both sides by their peer keys and encrypts every frame. The expected peer ID and the admission hook apply only once TLS has verified the peer's `CertificateVerify` (section 4.2.3), so neither ever acts on a peer ID that was not proven. A peer can open no stream besides the link's own (section 4.2.1).
- Every worker has an admission decision on the hello of every link (section 9.7); admitting every peer is an explicit choice of the program, never a default.
- The side that accepts a link tells a peer nothing of itself before it has admitted the peer's hello (section 9.1): a peer it refuses gets only the refusal. The side that opens a link sends its hello to whoever answers at the address; naming the expected peer ID limits it to that peer.
- No hello carries a shared secret. A secret is proven with an HMAC bound to the connection and to the sender (section 9.7), which another connection, or the other side, cannot reuse. A receiver of a proof can test guesses of the secret offline, so the secret is drawn at random. A secret lets its holder in only for what it grants, and one that grants `connect` never lets it join the group and so hold the group's state. An admission credential in a hello is bound to the sender's peer ID (section 14.8): whoever receives it reads its claims, but cannot present it from another peer.
- A relayed link (section 4.4) authenticates both ends to each other and encrypts every frame end to end, whatever links its stream crosses: the relays in between see the routing fields of section 9.8, the sizes and timing of the stream, and ciphertext. A relay can delay or drop a stream, which ends the link; a byte it changes fails the receiver's record check and ends it too. Admission stays with the ends. A worker relays only for admitted workers of its group, towards workers of its view, within a cap on streams.
- A relay holds at most a window of bytes for each direction of each stream it passes on, and a total for all of them (section 9.8): senders wait for credit, and a sender that sends more than its credit loses the stream. An end likewise holds at most a window it has not read.
- The Unix-socket link authenticates both sides but does not encrypt. Any process that can reach the socket can attempt a handshake, and a process that can bind the socket path can relay one; both are processes on the node, which the threat model trusts.
- A local client's identity (section 9.7) comes from the operating system, which the client cannot forge. It is as trustworthy as the node's kernel and its accounts: any process of the same user is the same identity.
- Placement is predictable by anyone who knows the salt. It is not a secret, and placement is not a defence against an adversary.
- The frame limit of section 3.2 bounds what a peer can make a receiver buffer. The decoder of section 5.4 bounds nesting.
- Kernel mode (section 8.5) lets a component describe and call every service of its root cluster and manage its services. The package only asks for it; the program that embeds the host grants it, and the host links the kernel interfaces into no other component. A component in kernel mode calls other services as a peer that is not a worker of their group, so their admission and their own checks still apply to it.
- A package's signature (section 8.7) says which publisher vouched for its contents. It does not make the package safe to run; the sandbox and the manifest's declarations limit what it can do. A host with a package trust set refuses unsigned packages and packages of publishers it does not trust (section 8.8). Revocation (section 8.9) takes effect at a host when the host receives the list; a host that receives no newer list keeps the protection of the newest list it has, and never less. A publisher in the trust set can sign a package with any service id (section 13).
- A threshold key (section 8.10) signs only what `k` of its `n` holders agree to: up to `k - 1` holders that leak their shares or sign anything cannot sign alone, and up to `n - k` lost holders do not lose the key. A key made by a dealer depends on the dealer until it has erased the secret; distributed key generation has no such moment. A holder that signs two requests with the same nonces gives its share away, so nonces are used once. A coordinator can withhold a signature but cannot forge one, and aggregation names each holder whose share is wrong. A holder signs what its tool shows it, so the tool shows the message before it signs.
- Evolution (section 8.11) is checked by the tools that pack a service, against the previous package its author gives them; a host does not check it. It protects callers from accidents, not from a publisher that means to break them.
- A credential (section 14) is a bearer credential: whoever holds it can present it. Credentials travel only over authenticated and, between nodes, encrypted links, and can be bound to a peer ID. Revocation, of one credential or of every credential below an epoch, takes effect at an implementation when its copy of the trust set changes; no clock is involved, so a stolen credential stays valid until its owner's issuer revokes it.
- A worker checks a call's credential where the call enters the group (section 14.9). Workers trust each other for who may call a function, and check only that a forwarded credential is valid; a worker of the group could pass a credential on for a call its caller never made, as it can run any function itself.
- A verdict names a start, and the record of the start that comes after wins (sections 2.5, 7.5 and 9.2). In the crash-recovery model every start a record names was taken by the worker itself. A Byzantine member could send a `Dead` record naming start 2⁶⁴ − 1, which would win over every record of the worker for good and have every voter refuse the worker as `dead` forever. So once records are signed (planned), a verdict's start MUST be one that the worker itself announced and signed, in a `hello` or in an `Alive` record of its own, and a list or a voter refuses a verdict that names any other start.

## 12. Test vectors

[`spec/vectors/`](../spec/vectors/README.md) holds JSON test vectors generated from the reference implementation, with bytes in hex:

| File | Covers |
|---|---|
| `net.json` | peer IDs from fixed public keys, peer ID text forms, frame encodings and limits, QUIC parameters, the parameters of the relayed link's session, the Unix handshake byte by byte and what it exports, link addresses (sections 2 to 4) |
| `datatype.json` | payload encodings, including nested callables, and how the reference decoder treats other inputs (section 5) |
| `placement.json` | salts, scores, `h`, `L` and weighted scores, `place`, `place_on`, needs and `prefer_cluster` results, the last under the key `prefer_site` (section 6) |
| `relays.json` | the order of candidate relays, for the first relay and the last, with and without `via-dialled`, with a marked relay, and with a list that names members outside the view (section 9.8) |
| `draw.json` | draw keys, draws at every kind of pedigree and label with their indices, two-choices candidates by attempt (sections 6.9 and 6.10) |
| `select.json` | distances, balls, heights and covers of a declared and a measured cost table; selections at every kind of scope, order and count; sampled decisions; exact sizes (sections 6.11 and 6.12) |
| `fencing.json` | tag order, stamped writes, freshest reads, quorum validity (section 7) |
| `effects.json` | effect key and argument hashes, with and without a calling account, slots and their register keys, root and child request ids, slot values byte for byte (sections 9.3 and 9.11) |
| `blob.json` | chunk hashes, manifests and blob ids of fixed blobs, refused manifests, `blob` frames byte for byte, how an item is cut into pieces (sections 7.7 and 9.5) |
| `epoch.json` | epoch order, an epoch counter replica's answers and the claims they name, recoveries recorded and answers while recovering (section 7.8) |
| `state.json` | `hello` frames with an incarnation, with the proof of a shared secret and with `asks`, the proof for a fixed exporter (section 9.7), `map` entries with their digests, `register`, `pins`, `epoch`, `effect-wait`, `effect-done`, `invoke`, `watch-start`, `start-gone`, `echo`, `echoed`, `drain` and `relay-held` frames byte for byte, a client's `call`, `local-hold` and `local-hold-reply` frames, a `reply` that fails with `refused` and one that fails with a settled `unavailable`, the `local-hold-event` news and a `refused` byte for byte, and a `hello` whose `asks` this version does not know, which a worker reads and refuses (sections 2.5, 9.1, 9.2, 9.3, 9.4, 9.5, 9.5.1, 9.7, 9.8 and 9.11) |
| `map.json` | `map` entries that name a premise, with their buckets and hashes and the digest of a map that holds them; which of two entries of one key a merge keeps; and the outcomes of writes that name a premise or none, written or superseded (section 9.5) |
| `pkg.json` | a tiny package: inputs, the tar stream's size and first header, the digest, its service description byte for byte; manifest acceptance, including the mode; packages that must be refused, such as one that imports a kernel interface without kernel mode (sections 8 and 9.9) |
| `signing.json` | publisher and revocation keys, the tiny package's signature file, revocation lists byte for byte, the install check with each result, and the lists a host accepts or refuses, one for every refusal reason (sections 8.7 to 8.9) |
| `threshold.json` | a dealt key, a split key and a key from distributed key generation with every package of both rounds; key records with the reason each refused one is refused; signings of a package, a revocation list and a credential with each holder's nonces, the commitments, the request, the signature shares and the signature; the refusals of the signing steps; and the trust checks of a host that trusts the three keys (section 8.10) |
| `credentials.json` | issuer keys and key ids, issued, attenuated and crafted credentials byte for byte, checks with their results, target patterns (section 14) |

The tests in `crates/*/tests/vectors.rs`, `crates/noxerve-pkg/tests/signing_vectors.rs`, `crates/noxerve-pkg/tests/threshold_vectors.rs`, `crates/noxerve-placement/tests/draw_vectors.rs`, `crates/noxerve-placement/tests/select_vectors.rs`, `crates/noxerve-replication/tests/effect_vectors.rs`, `crates/noxerve-replication/tests/fencing_vectors.rs`, `crates/noxerve-replication/tests/epoch_vectors.rs`, `crates/noxerve-replication/tests/map_vectors.rs`, `crates/noxerve-runtime/tests/blob_vectors.rs` and `crates/noxerve-runtime/tests/state_vectors.rs` check the code against these files. The placement tests include a second implementation of section 6, the draw, select and effect vector tests one of sections 6.10, 6.11 and 6.12, and 9.11, and the map vector tests one of the entry hash of section 9.5, each written from this text.

## 13. Open questions

The points below describe what the code does today where its behaviour looks accidental or is not pinned down. They are candidates for change before version 1.

1. **Frame size negotiation.** `M` is local and not negotiated (section 3.2). A sender with a larger `M` than its peer breaks the connection by sending a frame the peer refuses.
2. **Unix link errors.** After an oversized frame, the Unix link stops reading but does not shut the socket down or tell the peer (section 4.3.5). A failed signature check closes the socket without a status byte, so the peer cannot tell why. On refusal the connecting side's error names its own peer ID.
3. **No ALPN offered.** The behaviour when a client offers no ALPN at all is left to the TLS library.
4. **NoxDataType form.** The payload is the externally tagged encoding of the reference implementation's value type rather than CBOR's own types. Null is the text `"Null"`, every other value is a one-entry map naming its kind, and map keys follow string order instead of RFC 8949's deterministic order (section 5.2).
5. **Lenient decoding.** The reference decoder ignores bytes after the data item, skips tags, accepts duplicate map keys (last wins) and non-canonical encodings (section 5.4). Two receivers that differ here can read the same payload differently.
6. **Nesting asymmetry.** The encoder accepts any nesting depth, the decoder refuses 128 nested lists, so a value can encode and then fail to decode.
7. **NaN.** Floats are kept bit for bit; NaNs with other payloads or signs encode as binary32 or binary64, and no canonical NaN is required.
8. **Score ties.** Equal scores are broken by the larger identifier first (sections 6.4, 6.7). Ties are practically impossible, but the direction is arbitrary.
9. **`L(h)` at the top.** `h` drops the lowest bit of the score, and `L` truncates; `L(h) = 1` for the largest `h`, where the exact value is near 0. This only affects the ordering among the very highest scores and is exact as specified.
10. **Placement seed.** The seed is any byte string; there is no text form that is decoded as hex, so two programs that mean the same seed must give the same bytes.
11. **Retries after a newer write.** A replica keeps only the write it holds, not the answers it gave (section 7.2). A retried write is accepted again while the replica still holds it, but once a newer write has replaced it, the retry is refused as stale although its first attempt took effect. Answering every retry as its first attempt was answered needs the replica to remember answers by request id. A function that writes through a `once` law with an effect key does not meet this: every copy of its call after the first answers from the record (section 9.11).
12. **Unlimited publishers.** A publisher in the package trust set is trusted for every package (section 8.8): nothing limits the service ids it signs, so a trusted publisher can sign a package that claims another publisher's service id.
13. **Tar details.** Entries use the GNU magic and the type flag `0x00` rather than POSIX ustar with `'0'`. Packing follows symbolic links (a linked folder that loops would not end), converts non-UTF-8 file names lossily and drops empty folders. Unpacking accepts folder entries within the destination, and refuses link, device and every other kind of entry.
14. **Manifest versions.** The manifest has no format version. `service.version` is checked as a semantic version only when a package is checked against its previous version (section 8.11), and an interface's version only by the WIT reader.
15. **Version numbers.** This document is version 0, while the wire identifiers say 1 (section 10), and payloads carry no version marker.
16. **DNS in QUIC addresses.** `quic://` accepts DNS names and resolves them with the operating system's resolver, while services themselves are found without DNS.
17. **Envelope.** The frames of section 9 have one version number, in the hello, no negotiation, and no way to skip an unknown frame kind or field. A membership message is the serde form of the reference crate's own types (section 9.2) rather than a form this document defines field by field.
18. **Local admission.** Each worker decides admission on its own (section 9.7). Workers whose decisions differ about one peer cannot all reach it: a worker that refuses it suspects it, and the others may see it suspected and refuted in turn. Nothing checks that the workers of a group decide alike.
19. **Sessions across workers.** Sessions are returned only to the peer whose connection opened them (section 9.3), a client or a component in kernel mode; a session cannot be passed on to another worker.
20. **Callables in state.** A callable stored in replicated state is kept by name and pins the callable on its owner for the owner's lifetime (section 9.4).
21. **Copies of maps.** Every worker keeps a full copy of every declared map, and anti-entropy compares whole maps (section 9.5), so a map's size is bounded by one worker's memory.
22. **Trust set distribution.** How the trust set and the policy reach each implementation is not specified (section 14.5). The program that embeds the host gives them to NoXerve. Two workers of a group that hold different epochs or floors disagree about a credential until both have the newer trust set (section 14.10). A trust set carries no sequence number, so a stale one of the same epoch that differs only in an issuer key removed without being revoked is not refused (section 14.5).
23. **Issuer keys.** A key is trusted or revoked as a whole, so rotating keys is adding the new key, issuing new credentials, then revoking the old key or raising the epoch past the old credentials. Key ids are 32 bits of the key, so two issuer keys can share one; the check then tries each.
24. **Datalog versions and limits.** The check accepts any block that Biscuit version 3 accepts, including third-party blocks. A service that wants only plain blocks asks the reference crate's `Credential::block_features` whether a block has trust scopes, public keys or an external signature, and refuses it itself, and one that wants a credential narrowed to some restrictions asks `Credential::narrowed_to` (section 14.4). The bounds on evaluation are the reference library's, so a credential near the bounds can pass on one runtime and fail on another.
25. **Peer-bound credentials through kernel mode.** A credential restricted to its holder's peer ID cannot be passed on by a component in kernel mode (section 9.9): the copy is presented by the component's worker, whose peer ID the restriction does not name.
26. **Two sets for one key or one hold.** A first set is agreed only among workers that are up and in one group (section 9.5). Three cases stay open. A set pinned only by workers that are down or cut off, as a set of one is when its member is down or started again and not yet back in the view of the worker that admits another, is named to no worker that joins meanwhile, or that was still catching up, which can then pin a second set. That includes a worker that was caught up all along and asked that set while its member did not answer. No voter named the set to it, so once the newcomer grows its universe it places a larger set, which it and the newcomer pin (seed 208127638 of the growth runs, with the member of the set of one down from the first request on). A member that answers names its set, by a grant or a refusal (voter-set rule 3), so only one that stays silent leaves this case open; a worker that gives up an attempt no member granted or refused is where it was before it placed, and adds no other. Every order of the smallest such world, three workers with one down at any step, attempts given up, and that worker starting again with its pin and promise kept, splits only so (the first-set model, `a_set_one_voter_pinned_is_left_only_as_item_26_has_it`); larger worlds are walked, not searched. And two groups that formed apart and then merged can each have pinned a set. The majorities of the two sets need not meet. And a **stray** first set, which fewer than a quorum pinned, is dropped by those that join, and never made void. A voter that drops its pin hears the others again as a worker that lost its state does (voter set, rule 7), so a drop makes no second majority out of a stray, unless the pinned majority of the set in use includes a worker that membership declared dead or gone before it answered; strays stay harmless otherwise. A member that lost its state, and cannot tell whether it belonged to it, stays unresolved until the key has a quorum on one set without it; and a replica pinned to it counts in no quorum of the key's set until one names that set to it. Neither loses a write, but the key may stop. A replica or voter that recovers with two first sets in use, both of which a quorum may hold, does not choose, and stays unresolved until the object is dropped. A worker that learns of two first sets of a hold in use, from any source, holds neither, and its program is told so (voter-set rule 3). The remedy is an agreed stem set that placement ranks, started as the founding worker alone and changed by its keepers (section 9.5, designed, not built yet); it also ends the rule on unheard workers, and decides every stray, as the outcome of an object at each epoch is agreed, `used` or `void`, so a stray first use is either taken in by its set or dropped. It does not merge two groups that formed apart, so that case stays open. Until then, whatever the size of the group, an operator adds a worker only while every other one is up, caught up and in the view of all the others, and stops none of them until the newcomer is restored, that is, until it has caught up, has recovered every key and hold, and has heard everyone. A crash meanwhile breaks nothing, but for two narrow cases, since a worker chooses a set and answers in full only once its first view is complete, the newcomer waits for every worker it asked, also one that is down, a later start of a newcomer that had not caught up asks whom the earlier start was listed or asked (section 9.5), and a worker that completed an operation on a set grants no other first set of the key, nor one that held the hold on a set, was shown a certificate of it, or knew a first set in use, another first set of the hold. The two cases are a newcomer that crashes after its admission and before it stored the list, and comes back while the only workers that know a key's set are down; and a set known only to workers that are down and to workers that used the key without a replica of it, or held the hold without being a voter of it, which keep that set in memory alone, if two of the three members that placement gives are such workers and started again since; or a set that a worker knew a first set in use beside, in memory alone, and started again before its voter answered on that knowledge. The agreed stem set closes both, and removes the dead first sets that voter-set rule 7 cannot drop, of which the worker's program is told (section 9.5). A dead first set needs no worker down or without its state. Voters pinned to a first set refuse a larger one, then drop their own by rule 7 and refuse it too, and when those are most of each set, every first set that placement gives is refused for good, while every worker is up. Only a person forces it until the stem set makes it impossible. A group of three or more needs it too. If two of three are cut off and out of the third's view, a newcomer that joins through the third is told of neither, and both sides can each pin a set with a majority of its own. A voter that lost its state leaves one more case open, beside the sets. It recovers from `n - q + 1` voters, which see every epoch a quorum granted but not a vote that reached only itself, so in its new incarnation it may vote again in that epoch, for another lifetime. No holder comes of the forgotten vote, and the two votes are no proof, as they sign two incarnations and no certificate counts the earlier (section 7.5); a voter that lies can do the same by feigning that it lost its state, and escapes the proof only of votes that decided nothing.
27. **Shedding members of a set.** A pinned set only grows (section 9.5), so a key or a hold whose set has lost a majority for good can no longer be used.
28. **Hold parameters.** Nothing checks that the workers of a group run a hold with the same parameters.
29. **Load is what each caller sees.** A worker balances from the calls it routes itself (section 6.9). Workers do not report their load to each other, so a caller cannot see the load that other callers put on a worker, and a worker's own load counts only the calls it chose to run itself.
30. **The peer ID a relayed link expects.** The opening end takes the accepting end's peer ID from membership metadata, and checks only that it hashes to that worker id (section 2.4): 63 bits. A worker that gossiped another worker's record with a peer ID of its own would need a key whose peer ID agrees with the target's in those 63 bits.
31. **Late refusals.** A stream that its opener gave up on before the answer came is closed by the opener; a relay that opens the next hop afterwards keeps that half until its link ends.
32. **Back to direct.** A relayed link stays in use until it ends, even when a direct link has become possible.
33. **Descriptions of a program's own functions.** A worker that runs a program's own functions describes their names and laws, not their types (section 9.9), so `dynamic` cannot check arguments against them before it sends a call, and cannot find sessions in their results. Nor do they name effect keys, so `dynamic` sends a keyed `once` function of a program only once.
34. **Which description.** A service whose workers run two packages during an update has two descriptions; the host keeps descriptions by digest, but a call goes to any listed worker, whichever package it runs.
35. **Retention is fixed.** `RETAIN` (1024 roots) and the 256 roots a client's connection keeps open are constants of the reference implementation, not negotiated (section 9.11): a worker with a smaller `RETAIN` collects records that another would keep.
36. **Floors of workers that never return.** A slot keeps one floor for every worker whose roots used it, also after that worker's id has left the group for good (section 9.11).
37. **Who may name a request id.** A client's `request` only decides its call's draws (section 6.10), which the client cannot predict, and is not checked; two clients that send the same id draw the same workers.
38. **A recovered voter can be framed.** A proof of two incarnations trusts the certificate it carries (section 7.5). A holder that ignores fencing, and counts a voter's vote from an incarnation that a recovery of the voter recorded, can build a certificate from the voter's vote from before its recovery, one that reached no quorum when it was signed. With the vote the voter signed again in that epoch after its recovery, that certificate makes a valid proof against a voter that kept its rules. The cost is the eviction of an honest voter, a loss of availability, not safety, as a fenced sink still takes one holder of each epoch. The hold model does not search for it, and a rebuttal is not designed yet. Two first sets of one hold in use at once (item 26) can do the same without a holder that breaks the rules, as a voter's recovery reads only its own set; the agreed stem set closes that case with the others.
39. **Kept views of askers that are done.** A worker keeps the views its answer to an asker named until the asker's next question that names no place or its last link closes (section 9.5, digests). No frame tells it that the asker is done, so an asker that caught up and keeps its link open leaves those views kept. They are a tree root for each part and push, and the nodes the view's changes since rebuilt, about log₂ n each. Measured once a group formed and is quiet, the busiest worker keeps 131 nodes, about 12.6 KB, at 30 workers, and 2,919 nodes, about 280 KB, at 300, which grows between n and n log n for each worker. A catch-up that ends could say so, or the asker's next frame of any kind could.
40. **A first view held back by a buried member.** A newcomer's first view is complete once it holds every worker that the `members` of the answer admitting it listed and that is still alive (section 9.7). A member that the group buried before the newcomer's membership joined is neither in that membership's view nor learned dead or gone, as the joined membership has no record of it, so the first view never completes and the newcomer never settles, and its program is not told why. It is planned that the answer that admits a newcomer names the members the group buried, so the newcomer learns each burial with its admission and its first view completes without them. Until then nothing ends the wait. The growth sweep counts this shape apart from the other ends, and a test of the view machine scripts it.
41. **Counts of rounds that stand in for events.** A count of a worker's own rounds is a timeout, not an event, and some remain in the code, each to be replaced by the event it waits for. They are listed, each with where it is, in [decisions.md](decisions.md#round-counts-being-removed). Beside them, a relay that holds an open for an end it has not heard of checks again on every step of the worker rather than on membership's news of that end. The copies of runtime decisions in the test harnesses are listed in [foundations.md](foundations.md#how-the-laws-are-tested). Some planted bugs (`asks-too-few`, `no-reask-on-close` and others) are found only by the random walk of the growth runs, not by a test of their own, and the decree steps guard on counts of their tests.
42. **Workers that left stay in the universe.** A first set is placed over the universe, which only grows (section 9.5, register replica set), so a worker that left as planned stays in it. A key first used after workers left may be placed on them, and once two of five left, a new key's set may have too few of the workers that stay for a quorum, so it is not written. Planned: placement leaves out a worker whose leave the group took, so that no first set is placed on it. The runtime's test `some_new_keys_are_not_written_after_two_of_five_leave` (in `sim/tests/regrowth.rs`) asserts the shape as it is, and asserts that every new key is written once placement leaves such workers out.

## 14. Caller credentials (version 0, provisional)

This section is provisional: it describes the reference implementation, the crates `noxerve-credential` and `noxerve-runtime`, and may change before version 1.

A **credential** says who a caller is and limits what it may do. A service issues it (for example NoxIdentity), signed with a key in the root cluster's **trust set**. Every implementation checks it locally, with public keys only and no call to the issuer. Any bearer can derive a weaker credential from its own, offline. An **admission credential**, which lets a worker join the group of its service, or a client connect to a service, is a credential in the same format (section 14.8).

**No clocks.** Nothing in a credential's check reads a clock. A credential is valid until it is revoked, by its id, by its issuer's key, by its **epoch**, or by its subject's **floor**. The trust set carries a **revocation epoch**, a counter that only grows; every credential names the highest trust set epoch it is valid at, and raising the trust set's epoch past it revokes it, and every other credential of a lower epoch, at once and everywhere the new trust set has reached. The trust set also carries a floor for each subject that has one, and a credential may name the **subject epoch** it was issued at, the value of its subject's counter, which the issuer raises on every change of the subject's account; raising a subject's floor past it revokes every credential of that subject issued below the new floor, and no other subject's (section 14.10). A credential may state when it was issued, as a date, for people and logs; no check reads it.

### 14.1 Format

A credential is a Biscuit token, specification version 3 (section 15), in its binary form. NoXerve adds the following rules.

- The authority block (block 0) MUST be signed by an **issuer key**: an Ed25519 key whose 32-byte public key is in the trust set (section 14.5). An issuer key MAY be a threshold key (section 8.10), whose holders sign the authority block in rounds; the credential is the same as one a single key signs.
- The token MUST carry a root key id: `key_id = u32be-decode(public_key[0..4])`, the first four bytes of the issuer's public key read as a big-endian integer.
- Next keys, the keys that sign the following block, SHOULD be Ed25519 and MUST be fresh for every token and every block.
- A checker refuses a credential longer than 8192 bytes or with more than 16 blocks.

Example (vector `credentials.json`): the RFC 8032 test 1 public key `d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a` has the key id `0xd75a9801`, in decimal `3613038593`.

A credential's **id** is the revocation identifier of its last block, as Biscuit defines it: for Ed25519, the block's 64-byte signature. A credential derived by attenuation keeps the blocks of the credential it came from, so its **chain**, the ids of its blocks in order, starts with the ids of all its ancestors.

### 14.2 Issuer block

The authority block states, in Datalog:

| Statement | Meaning |
|---|---|
| `subject(s)` | the bearer, a string: a user, a machine, an AI tool, or a worker. Exactly one. |
| `group(g)` | a user group the bearer is in, a string. Zero or more. |
| `check if epoch($e), $e <= N` | the credential is valid while the trust set's epoch is at most `N`, an integer. Exactly one. |
| `subject_epoch(n)` | the subject epoch the credential was issued at, an integer from 0 to 2^63 - 1. At most one; a credential without one counts as issued at 0 (section 14.10). |
| `check if floor($f), subject_epoch($e), $f <= $e` | the credential is valid while its subject's floor is at most its subject epoch. Exactly one if the block states `subject_epoch`, and none otherwise. |
| `issued(d)` | when the issuer issued it, a date; advisory, read by no check. Optional. |
| restriction checks | as in section 14.3, optional |

No string of the authority block, a subject, a group or any other, holds a control character or a `"` (section 14.7). No block of a credential, the authority block or a later one, states a fact of a request predicate (section 14.6), or holds a rule whose head is one, since only the checker states the request (section 14.7).

An issuer MAY add other facts, rules and checks; the check of section 14.7 ignores facts other than `subject`, `group` and `subject_epoch`, and applies every check. An issuer issues new credentials at an epoch at least the trust set's current one, and revokes them all by publishing a trust set with a higher epoch.

Example (vector `credentials.json`, `alice`):

```text
subject("alice");
group("ops");
group("staff");
issued(2027-01-15T08:00:00Z);
check if epoch($e), $e <= 8;
```

Example (vector `credentials.json`, `carol`, issued at the subject epoch 3):

```text
subject("carol");
group("ops");
subject_epoch(3);
check if epoch($e), $e <= 7;
check if floor($f), subject_epoch($e), $f <= $e;
```

### 14.3 Restrictions

A restriction narrows what a credential allows. An issuer writes restrictions in the authority block; a bearer writes them in an attenuation block (section 14.4). Each restriction is one check on the request facts of section 14.6:

| Restriction | Check |
|---|---|
| epoch `N` | `check if epoch($e), $e <= N` |
| peers `p1, ..., pn` | `check if peer(p1) or ... or peer(pn)`, each a 32-byte peer ID (section 2.2) |
| actions `a1, ..., an` | `check if action(a1) or ... or action(an)` |
| targets | `check if` the alternatives below, joined by `or` |
| grants `(a1, T1), ..., (an, Tn)` | `check if` the alternatives of each grant, joined by `or`, each grant's action with one of its own targets |
| hints `h1, ..., hn` | `check if hint(h1) or ... or hint(hn)` |

A target pattern (section 14.5) gives the alternatives `service(name) or name(name)` for a name, and `name($n), $n.starts_with(prefix)` for `prefix*`, where `prefix` keeps its trailing dot. A target set that contains `*` adds no check. A grant `(a, T)` pairs one action with its own target set. It gives, for each alternative `x` of a target of `T`, the alternative `action(a), x`, and the one alternative `action(a)` when `T` contains `*`. So `(admit, org.x.kv)` and `(connect, org.y.files)` give `action("admit"), service("org.x.kv") or action("admit"), name("org.x.kv") or action("connect"), service("org.y.files") or action("connect"), name("org.y.files")`. Actions and targets as two restrictions are their product instead, every action on every target, so a credential that mixes actions widens each of them to the other's targets, and one that must allow `admit` of one service and `connect` of others is written with grants. A restriction with an empty set allows nothing; it is written with its predicate so that a refusal names it, as `check if peer($x), false`, `check if action($x), false`, `check if name($x), false` or `check if hint($x), false`, and a grant set that gives no alternative, with no grant or only grants with empty target sets, as `check if action($x), false`. A failed check of grants is named as section 14.7 says, so `restricted` when it reads both the action and a target, and `action` when every grant's targets contain `*`. The reference implementation writes restrictions in the order of the table.

Example (vector `credentials.json`, `worker`, after its epoch):

```text
check if peer(hex:4242424242424242424242424242424242424242424242424242424242424242);
check if action("admit");
check if service("org.x.kv") or name("org.x.kv");
```

### 14.4 Attenuation

Any bearer can derive a weaker credential by appending a block, as Biscuit specifies: the block is signed with the token's current next key, and carries a fresh one. The reference implementation's attenuation blocks hold restriction checks only.

Attenuation can only narrow. In Biscuit version 3, the facts of an attenuation block are visible only to the rules and checks of that same block; the authority block's checks and the checker's own rules and queries do not see them. So an attenuation block cannot add a subject, a group or a subject epoch that the check uses, and a block that states a request fact, an epoch or a floor among them, is malformed (section 14.7), so its own checks read the request as the checker states it. Its checks must pass in addition to every other block's. A holder can lower a credential's epoch in an attenuation block, never raise it. A credential with blocks `0..k` allows a request only if the credential with blocks `0..j`, `j < k`, allows it too.

A service that hands out or accepts a credential for one use, such as a copy that may only read, asks whether the credential is **narrowed to** some restrictions, which it is if a block after the issued one holds exactly the checks that the reference implementation writes for them (section 14.3), in its order, and no fact, no rule, no string that it adds to the token's symbols twice, no trust scope, no public key and no external signature. Every block's checks must pass, so a credential that the check accepts and that is narrowed to some restrictions allows at most what they allow. The guarantee is for accepted credentials only, and a credential that the check refuses for its size or its number of blocks (section 14.7) is narrowed to nothing. The checks are compared as decoded from Biscuit's encoding, each symbol read as its string, never as the Datalog text a library prints, which writes strings as they are, so that one check whose string prints as two is not taken for them. The reference crate answers with `Credential::narrowed_to`, and a block's trust scopes, public keys and external signature with `Credential::block_features`, so a service reads neither from Biscuit's encoding itself. The `narrowed` cases of `credentials.json` give credentials, restrictions and whether each is narrowed to them.

Example (vector `credentials.json`, `alice-read`, block 1: read-only calls, until the epoch passes 7):

```text
check if epoch($e), $e <= 7;
check if action("read");
```

### 14.5 Trust set and policy

The **trust set** holds:

- `epoch`: the revocation epoch, an unsigned 64-bit integer. An implementation MUST NOT replace its trust set with one of a lower epoch;
- `issuers`: the trusted issuer public keys, each a threshold key (section 8.10) with its declared `k` and `n`, or a single key;
- `revoked_issuers`: revoked issuer public keys. A credential signed by one is refused, also when the key is still among `issuers`;
- `revoked`: revoked credential ids, each with its **scope**, the `subject`, `subject_epoch` and `epoch` of the credential it was made from, as step 6 of section 14.7 reads them. A credential is refused if an id of its chain is revoked with a scope that covers it, of its subject, at or above its subject epoch and at or above its epoch. So revoking a credential also revokes every credential derived from it, which shares its scope, but not the credential it was derived from;
- `floors`: a map from subjects to floors, each an integer from 0 to 2^63 - 1, the range of a subject epoch. A subject without an entry has the floor 0, so an entry of 0 is the same as none, and a trust set may drop it. An implementation MUST NOT replace its trust set with one that gives any subject a lower floor than the one it holds, one that drops a floor above 0, or one with a floor above 2^63 - 1 (section 14.10).

The service that issues credentials publishes the trust set; how it reaches each implementation is outside this section. A revocation leaves the trust set only once the trust set refuses, by another rule, every credential it refused, and a revoked id's scope changes only to one that covers every credential holding the id that the scope held covered. An implementation MUST NOT replace its trust set with one that drops a revoked id, or gives it another scope, unless the new trust set's epoch, capped at 2^63 - 1 as section 14.6 states it, is above the epoch of the scope held, or its floor for the scope's subject is above the scope's subject epoch, or the new scope has the subject of the scope held and a subject epoch and an epoch at least its own. Neither the epoch nor a floor ever goes down, so every later trust set refuses those credentials too. A revocation of one credential follows the same rule, as a trust set that differs from the one held by that id's entry only would. The credential shows no more than the scopes do. An attenuation block's signature covers its own contents and next key, not the block before it, so a holder can append a block of one credential, after a block of its own with the right next key, to a credential of another subject or another subject epoch, whose chain then holds the block's id outside the scope the id was revoked in. A scope that misnames its credential gives way the same way, to a trust set that names the right scope and raises the misnamed subject's floor above the scope's subject epoch, or the epoch above the scope's epoch. It MUST NOT replace its trust set with one that drops a revoked issuer key. The same rule decides this, and no other rule covers a key. A scope for a key would bound the epochs it signed, but whoever holds a key that leaked signs any epoch and any subject epoch, so no epoch or floor refuses for good all it can sign, and a key that leaves `issuers` may come back. So a trust set given again after a newer one replaced it lifts none of the revocations made since, whatever its epoch.

**Size.** A trust set holds one revoked key for each issuer key ever revoked, which grows with keys, never with credentials, and one entry for each revoked id whose scope it does not yet refuse. The issuer bounds the second part as it chooses. Raising the epoch lets every id of a lower scope epoch leave, and raising one subject's floor lets every id of that subject leave, at the cost of signing out that subject's other credentials, so an issuer that keeps at most `R` revoked ids raises the floor of the subject of its oldest id when a revocation would pass `R`. Beyond the keys, the floors and the `R` ids, nothing in a trust set grows.

**Why a scope.** An id is a signature over a block that the trust set does not hold, so the id alone does not say whose credential it is, and a trust set that named the wrong subject for it could otherwise lift it by raising that other subject's floor. The checker never takes the scope on trust. It compares it with what the issuer signed, at every check, so an entry refuses only the credentials its scope covers, and a scope that names another subject, a lower subject epoch or a lower epoch refuses nothing of the credential it misnames. Whatever an entry covers, its own floor or epoch refuses before it may leave, so leaving makes no revoked credential valid again. The issuer takes the scope from the credential it revokes, as the checker reads it (`Revoked::of` in the reference implementation); for a credential derived from another, the scope is the issued credential's. A scope whose credential states no epoch bounds none, and leaves only by a floor.

An issuer key that leaves `issuers` without being revoked, and comes back in a stale trust set of the same epoch, cannot be told from one added on purpose; only a sequence number of trust sets would catch that (item 22). A program gives each implementation the trust sets of their publisher in the publisher's order. The root cluster's trust set also has a package part, with publisher and revocation keys in roles of their own (section 8.8).

A **policy** is a list of allow rules `(principal, action, target)`. A request is allowed if any rule allows it; an empty policy allows nothing.

- **Principal**: `subject s` or `group g`. It matches if the credential's subject is `s`, or if `g` is among its groups.
- **Action**: `call` (call a function, whatever its hint), `read` (call a function whose hint is `read-only`), `manage` (install, update, stop or configure a service), `grant` (grant permissions on a target to others), `admit` (join the group of a service as one of its workers) or `connect` (connect to a worker of a service from outside its group, as a client or a worker of another service). A rule's action covers a request if it equals the request's action, or if it is `read` and the request is a call with the hint `read-only`.
- **Target**: a pattern over the request's **full name**: its service id, or `service.function` for a request that names a function. The pattern `*` matches every request. A name, such as `org.noxerve.example.hello` or `org.noxerve.example.hello.greet.say`, matches a request whose service id or full name equals it. A prefix followed by `.*`, such as `org.noxerve.*`, matches a request whose full name starts with the prefix and a dot. A name is non-empty, has no empty dot-separated segment, and contains no `*`, whitespace or control character.

So `org.x.kv` covers the service `org.x.kv` and all its functions, and `org.x.kv.*` covers its functions only.

### 14.6 Requests

A **request** is what the caller asks to do: an action (`call`, `manage`, `grant`, `admit` or `connect`), a service id, a function for a call and optionally for `grant`, the function's call hint for a call, and the caller's peer ID when its link authenticated one. A function is named `interface.function`, with the interface's short name. A function's hint follows its law (section 8.4): `read-only` for `read-only`, `idempotent` for `idempotent`, and `plain` for `once` and for a function without a law; the hint `destructive` is for services that declare it. An implementation MUST build a request from what it knows itself, never from claims in the call.

The checker states a request as facts:

| Fact | Value |
|---|---|
| `epoch(E)` | the trust set's epoch, as an integer; a larger epoch is stated as 2^63 - 1 |
| `floor(F)` | the floor of the credential's subject in the trust set, 0 if it has none, as an integer; a larger floor is stated as 2^63 - 1 |
| `action(a)` | the request's action |
| `action("read")` | also, for a call whose hint is `read-only` |
| `service(s)` | the service id |
| `name(n)` | the full name |
| `hint(h)` | the call hint, for a call |
| `peer(p)` | the caller's 32-byte peer ID, if known |

A credential with epoch `N` is accepted while `E <= N`. Only the checker states these facts, and a credential with a block that states one is malformed (section 14.7, step 6). No fact states a time, so a credential that checks a time is refused with `restricted`. The fact `floor` is about the credential, not the request, so a checker states it from the subject that step 6 of section 14.7 reads.

### 14.7 The check

A checker holds a trust set and a policy. It checks a credential's bytes for a request by the steps below, in order. The first that fails gives the refusal, named as in the vectors.

1. If the bytes are longer than 8192, refuse with `too-large`.
2. Parse the Biscuit token without verifying it. If that fails, refuse with `malformed`. If the token has more than 16 blocks, refuse with `too-large`. If it has no root key id, refuse with `malformed`.
3. The **candidates** are the keys in `issuers` or `revoked_issuers` whose key id equals the token's root key id. If there are none, refuse with `unknown-issuer`.
4. Verify the token's signatures with each candidate as the root key, in ascending byte order of the keys, until one succeeds. If none does, refuse with `bad-signature`; if verification fails for a reason other than a signature, refuse with `malformed`.
5. If the key that verified is in `revoked_issuers`, refuse with `issuer-revoked`.
6. Read the token's blocks as Biscuit's schema encodes them. If a string of the authority block holds a control character or a `"`, refuse with `malformed`. If any block, the authority block or a later one, states a fact of a request predicate (step 9), or holds a rule whose head is one, refuse with `malformed` too, since only the checker states the request, and a block's own facts reach its own checks. Then query `subject($s)` and `subject_epoch($e)` over the authority block, its rules included, under the bounds of step 9; if a bound is reached, refuse with `limits`. Unless there is exactly one subject and it is a string, and at most one subject epoch and it is an integer that is not negative, refuse with `malformed`. The authority block MUST hold the check `check if floor($f), subject_epoch($e), $f <= $e` of section 14.2 exactly once if there is a subject epoch, and not at all if there is none; otherwise refuse with `malformed` too, since checkers that predate floors would accept a credential with a subject epoch and without the check below its floor. The credential's subject epoch is that integer, or 0 without one. The credential's **epoch** is the smallest `N` of the authority block's checks `check if epoch($v), $v <= N`, with `N` an integer that is not negative, or 2^64 - 1 if it has none. No block states an `epoch` fact, so those checks read the trust set's epoch only, stated as in section 14.6, step 8 refuses the credential once that passes the credential's epoch, and attenuation can only lower the epoch a credential is valid until. So no trust set whose epoch, stated as in section 14.6, is above the credential's epoch accepts it, and the credential's epoch bounds from above the epochs it is valid at, as section 14.6 states them.

   Both checks are read from the block as Biscuit's schema encodes it, never from the Datalog text a library prints. A check has that form if it is `check if`, with one query and no trust scope, whose body is the predicates named, in that order, each of one variable, and whose one expression is the comparison `<=` of the variables, or of the variable and the integer, in that order; the variables may have any names. Printed text writes strings as they are, so a subject such as `"x\ncheck if epoch($e), $e <= 0;\n"` reads there as a check it is not. An issuer refuses to issue a block with such a string, whatever the string is for, and a checker refuses a block that holds one, so the text that signers and people read of a block is what it holds.

   In the vectors of `credentials.json`, `alice-epoch-fact` states `epoch(0)` in its authority block, `alice-request-rule` holds a rule there that makes `action("read")`, `alice-appended-epoch` states `epoch(0)` in an attenuation block, `alice-appended-rule` holds a rule that makes `action("read")` in one, and `alice-third-party-epoch` states `epoch(0)` in a third-party block, so all five are refused with `malformed`, and so are `alice-quoted` and `alice-injected`, whose subjects hold a `"` and a newline. `alice-renamed-epoch`, `alice-two-epochs` and `alice-lasting` have the epochs 3, 4 and 2^64 - 1, as the `scope` of each states.
7. If an id of the credential's chain is in `revoked` with a scope of the credential's subject whose subject epoch and epoch are at least the credential's, refuse with `revoked`, naming the first such id.
8. If the floor of the subject, stated as in section 14.6, is greater than the credential's subject epoch, refuse with `revoked`, naming the first id of the credential's chain, the issued credential's. If the trust set's epoch, stated as in section 14.6, is greater than the credential's epoch, refuse with `epoch`. These are the comparisons by which a revoked id may leave the trust set (section 14.5), made with the subject, subject epoch and epoch read in step 6, so a trust set that refuses all of a scope refuses every credential the scope covers.
9. Authorize the token, as Biscuit specifies, with the request facts of section 14.6 and the single policy `allow if true`, so that the result is decided by the checks of the token's blocks. The reference implementation bounds the evaluation to 1000 facts and 100 iterations; if a bound is reached, refuse with `limits`. If any check fails, refuse with the first of the reasons below, in this order, that names a failed check:
   - `epoch`: the check reads `epoch` and no other request predicate;
   - `peer`: it reads `peer` only;
   - `action`: it reads `action` only;
   - `target`: it reads `service`, `name` or both, and no other;
   - `hint`: it reads `hint` only;
   - `restricted`: any other check, including checks that read none of these predicates or several kinds of them, and checks that read `floor`.

   The request predicates are `epoch`, `floor`, `peer`, `action`, `service`, `name` and `hint`.
10. Query `group($g)` over the authority block and the request facts. Unless every group is a string, refuse with `malformed`.
11. If no rule of the policy allows the request for the subject of step 6 and these groups, refuse with `not-permitted`.
12. Allow, with the subject, the groups, the credential's id and the issuer's key.

A credential's restrictions limit it; only the policy grants. A credential without restrictions allows exactly what the policy allows its subject and groups.

Steps 1 to 8 depend on the credential and the trust set only, and steps 9 to 12 on the request too, so an implementation verifies a credential once and authorizes it for each request; it reads the revocations, the subject's floor and the epoch again whenever the trust set changes. An implementation may also stop after step 10, to **authenticate** a credential without the policy (section 14.9).

### 14.8 Admission credentials

An admission credential lets its holder say hello. It is a credential like any other, checked for one of two actions on the receiver's own service, by what the hello asks of that service.

**A worker** joins the group of its own service with the action `admit`. Its admission credential names the worker as its subject, and is restricted to the worker's peer ID and to grants (section 14.3), `admit` of the service the worker belongs to and, for a worker that calls other services, `connect` of each of them (vector `credentials.json`, `worker-paired`):

```text
subject("worker-42");
group("workers");
check if epoch($e), $e <= 7;
check if peer(hex:4242424242424242424242424242424242424242424242424242424242424242);
check if action("admit"), service("org.x.kv") or action("admit"), name("org.x.kv") or action("connect"), service("org.y.files") or action("connect"), name("org.y.files");
```

A worker that calls no other service needs only the grant of `admit`, and its credential connects nowhere. A credential restricted to the actions `admit` and `connect` and to the targets of both services would instead allow `admit` of `org.y.files` too, and so let the worker join that group wherever a rule grants workers `admit` there.

**A client** connects to a worker of a service with the action `connect`, and so does a worker of another service that calls it. A client's admission credential names the user or machine it acts for, and may be restricted the same way, to the action `connect`, to the service and to the client's peer ID:

```text
subject("alice");
group("users");
check if epoch($e), $e <= 7;
check if peer(hex:4343434343434343434343434343434343434343434343434343434343434343);
check if action("connect");
check if service("org.x.kv") or name("org.x.kv");
```

A worker that holds a trust set checks the `credential` of every hello (section 9.7) as an admission credential, by one rule on what each action means. `admit` means joining the receiver's own group, so a hello that names the receiver's own `service` is checked for the request `admit` of that service. Every other hello, a client's, which names no service, or a worker's of another service, listening or not, is checked for the request `connect` of the receiver's own service. Either request carries the peer ID that the link authenticated, so a copy presented by another peer is refused with `peer`. The policy grants each action as it grants any other, with rules such as `group workers admit org.x.kv`, `group users connect org.x.kv` and, for workers that call other services, `group workers connect *`. The result goes to the program's admission decision. Each side checks the other's, on every link, so a worker joins a group only if the worker it contacts admits it, and talks to each other worker only once that worker admits it too.

Neither action implies the other. A credential or a rule for `connect` never lets its holder join a group, which would make it a holder of the group's replicated state and so of every user's data there, and a credential or a rule for `admit` never lets its holder connect to a worker of another service or as a client. So an issuer can keep joining a group to the few it trusts with that state while it lets every user connect. A worker that has not yet bound its listen address still names its service in its hello, and is asked `admit` by the workers of its own group. A worker that calls another service is asked `connect` there, like any client, so its one admission credential grants `admit` of its own service and `connect` of the services it calls, each restricted to its own targets, and the policy grants both. An admission credential that grants only `admit` connects nowhere, and its calls are checked as section 14.9 says.

A link stays admitted only while its admission credential would still be admitted. When a worker takes a new trust set that touches the credential a link's hello presented, or a new policy, it MUST check the credential again, for the same request as at the hello, `admit` for the link of a worker of its group and `connect` for any other, and ask for the program's decision again, and refuse a link that the decision now refuses as it refuses a hello, with `refused` and `denied`, which closes it (section 14.10). So a policy that no longer grants a client `connect` closes its link, as one that no longer grants a worker of the group `admit` closes the worker's. Calls it is already running for the link run to their end; an answer that comes after the link closed is lost. Nothing is checked again on a timer.

### 14.9 Credentials on calls

A worker that holds a trust set and a policy checks the caller credential of every call it is asked to run, before the function runs, and the function learns who called. The call carries the credential as section 9.3 describes.

```mermaid
sequenceDiagram
    participant C as Client
    participant A as Worker A
    participant B as Worker B
    C->>A: call notes.list, credential (bytes), credential-ref 1
    Note over A: check for org.example.notes.notes.list,<br/>from C's peer ID; then the access list or the policy
    A->>B: call notes.list, credential (bytes), credential-ref 3, caller-peer C
    Note over B: check again, from C's peer ID; no access list
    B-->>A: reply
    A-->>C: reply
    C->>A: call notes.list, credential-ref 1
    Note over A: the result kept for this connection and credential
```

**Where a call enters the group.** A call from a peer that is not a worker of the receiver's group, a client or a worker of another service, is checked in full:

1. If the call presents a credential, authenticate it (section 14.7, steps 1 to 10) for the request `call` of the service and the function, with the function's hint and the peer ID the link authenticated. A refusal fails the call with `denied`, whose message names the refusal, whatever the function's access list says.
2. Decide whether the caller may call the function: if an entry of the function's access list (section 8.4) admits the caller, or else if the root cluster's policy allows the request for the credential's subject and user groups (step 11), it may. Otherwise the call fails with `denied`.

**Within the group.** A call from a worker, forwarded or made within the group, is authenticated only: the worker that took the call from outside decided who may call. The request names the peer ID in `caller-peer`, or without it the worker's own.

**No access list, no call.** A worker takes its access lists from its manifest's `[access]` (section 8.4; a function without an entry and without `*` is open to anyone, as that section says), or, for a program's own functions, from what the program declares. It sets them before it takes calls. Access fails closed: a worker that has no access lists refuses every call, from outside its group or within it, with `unavailable`, and runs none; there is no setting in which a missing list means that anyone may call.

**What the function sees.** The subject, the groups, the credential's id and the issuer's key reach the function: in the reference implementation as `Request::caller` for a program's own functions, and through `peer.caller` of the platform interface for a hosted component. A function called without a credential sees none. Callables, `lifecycle` and the reserved names of section 9.3 see none either.

**Without a trust set.** A worker that holds none checks no credential: every call counts as made without one, and only the functions open to `anyone` run.

**Caching.** A worker keeps, per connection and credential, the verified credential and the result of each request it authorized, until the trust set or the policy changes; a credential that is verified stays verified, and its revocations are read again. The cache is the reference implementation's local choice; the results are those of section 14.7 at the trust set the worker holds.

**Delegation.** A service that calls another service for its caller presents the caller's credential, narrowed, and never one of its own: section 9.9 for components in kernel mode. A program's own client presents what it was given (`Client::present` in the reference implementation), and any holder can narrow a credential before it passes it on (section 14.4). Delegation therefore only narrows.

### 14.10 Floors

A **floor** revokes every credential of one subject at once. The issuer keeps a counter for each account, raises it on every change of the account (a new password or key, a group joined or left, the account removed), and issues each credential at the counter's current value, its subject epoch (section 14.2). To make the change take effect, it publishes a trust set whose floor for the subject is the new value. Every credential of that subject issued before the change is then refused with `revoked` by every checker that holds the new trust set, whatever groups or restrictions it states. So any change of an account signs out all of that account's credentials, not only those the change makes untrue; the holders sign in again.

- **One subject at a time.** A floor is compared with the credentials of its own subject only. Raising one subject's floor never refuses another subject's credential, and two subjects in the same group have floors of their own.
- **Size.** The trust set holds one floor per subject whose account has changed, so it grows with accounts, never with credentials. Issuing a credential changes nothing in the trust set, and a subject may hold any number of credentials.
- **Only up.** A floor is never lowered or dropped, also when its subject is removed, since a credential issued for the subject earlier, one of a lasting epoch among them, would be valid again. A trust set that lowers one, or drops one above 0, is refused (section 14.5). A floor of 0 is the same as none, so dropping it changes nothing and is allowed. A floor stays within the range of a subject epoch, 0 to 2^63 - 1, and an issuer refuses to issue a credential above it.
- **One counter per subject.** A subject has one counter and one floor, shared by every issuer key of the trust set. A floor revokes the subject's credentials whichever key signed them, and stays when issuer keys are added, revoked or rotated. A new key, or an issuer that takes over from another, goes on from the counter's value, never from 0, or every credential it issues would be refused at once.
- **Pruning revoked ids.** A raised floor also lets the revoked ids of its subject that it covers leave the trust set, in the same change, each id whose scope has that subject and a subject epoch below the new floor (section 14.5). So the list of revoked ids shrinks with every change of an account, and not only when the epoch rises. An id whose scope bounds no epoch, or an epoch at or beyond the largest Datalog integer, 2^63 - 1, leaves only this way.
- **Checked locally.** A checker compares the floor it holds with the credential's subject epoch, a read of its own trust set, and calls no one. Raising a floor costs one new trust set; how its publisher orders its trust sets is the publisher's (section 14.5).

**Links already admitted.** A raised floor also ends the links that its subject's admission credentials admitted (section 14.8), those that `connect` admitted as those that `admit` admitted. When a worker takes a trust set that raises a subject's floor, it decides again, at once, about every link whose hello presented an admission credential of that subject, and refuses those its program now refuses, which close. Calls the worker is already running for such a link run to their end, and their answers are lost once it has closed; the subject's caller credentials are refused with `revoked` on every link from then on. A revoked id touches the links whose admission credential's chain holds it. Any other change of the trust set (other issuer keys, a raised epoch, a revoked id no longer listed) and any change of the policy touch every link that presented an admission credential, of a worker or of a client. A worker that has not yet taken the trust set keeps such links, as it keeps accepting the credentials.

So a raised epoch, or a raised floor of a subject that workers share, closes every link between members that a credential it revokes admitted, and the workers cannot admit each other again with those credentials. Before raising the epoch past the admission credentials of a group, its operator issues new admission credentials at an epoch at or above the coming one, restarts the workers with them one at a time, and only then raises the epoch. Each worker should have its admission credential under a subject of its own, so that raising one worker's floor closes that worker's links and no other's. A running worker cannot yet take a new admission credential without a restart.

**Cost of a change.** A whole trust set says nothing of what changed, so a worker given one compares it with the one it holds, reading each floor and each revoked id of both once, in time linear in the size of both. Checks go on meanwhile; changes are taken one at a time, so another change waits for the comparison, and no check waits behind it. A worker may also be given one raised floor or one revoked id, which costs a time logarithmic in the size of the trust set and no comparison. Either way it then checks again only what the change touches, and finds it in proportion to the change. A raised floor costs one check of each credential of that subject at its next use, and one decision about each link that subject's admission credentials admitted, made one link at a time, giving way to other work between two. The results kept for other subjects' credentials stay, and the links of other subjects are not read, so beyond the comparison of a whole trust set, one account's change costs the other users nothing. A raised epoch or other issuer keys touch every credential, as they revoke every credential they apply to.

**How stale a checker may be.** A checker refuses a credential below a floor from the moment it holds a trust set that carries that floor, and accepts it until then. How far behind it is, is counted in trust sets, as the number its publisher published, in its own sequence, after the one the checker holds. It is never counted in time, and it ends with an event, the program giving the checker a newer trust set. No timeout ends it, so a checker that is given no newer trust set keeps accepting what its own trust set accepts. How trust sets reach each implementation is open (item 22).

**Checkers of two versions.** A checker that predates floors states no `floor` fact, so the check `check if floor($f), subject_epoch($e), $f <= $e` of a credential that carries a subject epoch fails there, and the credential is refused with `restricted`. Such a checker never accepts it, below a floor or not, rather than accepting it below a floor. A credential without a subject epoch is accepted by checkers of both versions, and only those that know floors refuse it once its subject's floor is above 0. The cost falls on users. While checkers that predate floors remain, the holders of credentials with a subject epoch are signed out of every service whose workers run such a checker, until those workers are updated. An issuer that must serve such workers issues credentials without a subject epoch, and revokes them by id or by epoch instead.

In the vectors of `credentials.json`, `carol` states the subject epoch 3. A trust set with the floor 3 for `carol` accepts it, one with the floor 4 refuses it with `revoked`, and so does it refuse `carol-read`, derived from it; a floor of 9 for `alice` leaves it valid. `alice` states none, so the floor 1 for `alice` refuses it. Each `revoked` result names the id it revokes, for a floor the first of the chain. `carol-negative-epoch` states the subject epoch -1, `carol-unchecked-epoch` states one without the floor check, `carol-checked-twice` holds the check twice, and `carol-check-without-epoch` holds it without a subject epoch, so all four are refused with `malformed`.

## 15. References

- RFC 2119, RFC 8174: key words for requirement levels.
- RFC 8032: Edwards-Curve Digital Signature Algorithm (Ed25519).
- RFC 5280: Internet X.509 public key infrastructure certificates.
- RFC 5958, RFC 8410: PKCS#8 asymmetric key packages; Ed25519 in X.509 and PKCS#8.
- RFC 8446: TLS 1.3.
- RFC 9000, RFC 9001: QUIC and its use of TLS.
- RFC 7301: TLS application-layer protocol negotiation (ALPN).
- RFC 8949: Concise Binary Object Representation (CBOR).
- RFC 8878: Zstandard compression.
- The BLAKE3 specification: J. O'Connor, J.-P. Aumasson, S. Neves, Z. Wilcox-O'Hearn, "BLAKE3: one function, fast everywhere", 2020.
- TOML v1.0.0.
- RFC 9591: The Flexible Round-Optimized Schnorr Threshold (FROST) protocol for two-round Schnorr signatures.
- C. Komlo, I. Goldberg, "FROST: Flexible Round-Optimized Schnorr Threshold Signatures", SAC 2020 (distributed key generation, figure 1).
- Semantic Versioning 2.0.0 (semver.org), and Cargo's caret requirements for its compatibility classes.
- Eclipse Biscuit, "Biscuit, a bearer token with offline attenuation and decentralized verification", specification version 3 (`SPECIFICATIONS.md` in the `eclipse-biscuit/biscuit` repository).
- D. Thaler, C. Ravishankar, "Using name-based mappings to increase hit rates", IEEE/ACM Transactions on Networking, 1998 (rendezvous hashing).
- H. Attiya, A. Bar-Noy, D. Dolev, "Sharing memory robustly in message-passing systems", JACM, 1995 (ABD).
- D. K. Gifford, "Weighted voting for replicated data", SOSP 1979.
