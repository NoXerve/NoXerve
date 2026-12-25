//! The handshake of the Unix-socket link (protocol section 4.3), on either
//! side, against a peer driven by the input: raw bytes, or an honest peer
//! with one byte of what it sends changed. Nothing may panic, raw bytes
//! never complete a handshake, a changed byte of messages 1 to 3 always
//! fails it, and otherwise it completes exactly when both sides admit and
//! the expected peer matches. The status byte of message 4 is not signed:
//! only the accepting side, which holds the socket, could change it, so a
//! changed status is that side's answer.
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use noxerve_net::fuzzing::{unix_accepting, unix_connecting};
use noxerve_net::{LinkError, PeerId, PeerKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::runtime::Runtime;

const PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];
const HEADER: &[u8; 4] = b"NXU1";
const LABEL_A: &[u8] = b"noxerve unix link v1: accepting side";
const LABEL_C: &[u8] = b"noxerve unix link v1: connecting side";

fn key(seed: &[u8; 32]) -> PeerKey {
    PeerKey::from_pkcs8_der(&[&PKCS8_PREFIX[..], seed].concat()).unwrap()
}

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    })
}

/// What the peer sends, with the byte at `at` changed by `mask`.
struct Out {
    stream: DuplexStream,
    sent: usize,
    at: usize,
    mask: u8,
}

impl Out {
    async fn send(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let mut bytes = bytes.to_vec();
        if let Some(b) = self
            .at
            .checked_sub(self.sent)
            .and_then(|i| bytes.get_mut(i))
        {
            *b ^= self.mask;
        }
        self.sent += bytes.len();
        self.stream.write_all(&bytes).await
    }

    async fn read<const N: usize>(&mut self) -> std::io::Result<[u8; N]> {
        let mut buf = [0u8; N];
        self.stream.read_exact(&mut buf).await?;
        Ok(buf)
    }
}

/// An honest connecting side.
async fn connecting_peer(mut out: Out, key: PeerKey) -> std::io::Result<()> {
    let c = [0x5c; 32];
    let own = key.public_key();
    out.send(&[&HEADER[..], &own, &c].concat()).await?;
    let hello: [u8; 132] = out.read().await?;
    let (their, a) = (&hello[4..36], &hello[36..68]);
    let signature = key.sign(&[LABEL_C, &c, a, &own, their].concat());
    out.send(&signature).await?;
    let _status: [u8; 1] = out.read().await?;
    Ok(())
}

/// An honest accepting side, which admits the other or not.
async fn accepting_peer(mut out: Out, key: PeerKey, admits: bool) -> std::io::Result<()> {
    let a = [0xa5; 32];
    let own = key.public_key();
    let hello: [u8; 68] = out.read().await?;
    let (their, c) = (&hello[4..36], &hello[36..68]);
    let signature = key.sign(&[LABEL_A, &a, c, &own, their].concat());
    out.send(&[&HEADER[..], &own, &a, &signature].concat())
        .await?;
    let _signature: [u8; 64] = out.read().await?;
    out.send(&[if admits { 0 } else { 1 }]).await
}

fuzz_target!(|data: &[u8]| {
    let Some((&flags, rest)) = data.split_first() else {
        return;
    };
    let connecting = flags & 1 != 0;
    let raw = flags & 2 != 0;
    let admit = flags & 4 != 0;
    let expect = flags & 8 != 0;
    let expect_other = flags & 16 != 0;
    let peer_admits = flags & 32 != 0;

    let me = key(&[7; 32]);
    let (mine, theirs) = tokio::io::duplex(1 << 16);
    let hook = move |_: &PeerId| admit;

    let (result, peer_id, changed, status) = runtime().block_on(async move {
        if raw {
            let mut theirs = theirs;
            let _ = theirs.write_all(rest).await;
            let _ = theirs.shutdown().await;
            let mut mine = mine;
            let result = if connecting {
                unix_connecting(&mut mine, &me, None, &hook).await
            } else {
                unix_accepting(&mut mine, &me, &hook).await
            };
            return (result, None, true, 0);
        }
        if rest.len() < 35 {
            return (Err(LinkError::Closed), None, true, 0);
        }
        let at = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
        let mask = rest[2];
        let seed: [u8; 32] = rest[3..35].try_into().unwrap();
        let peer = key(&seed);
        let peer_id = peer.peer_id();
        // The 132 signed bytes an honest peer sends. The accepting side's
        // status follows them, unsigned: a changed one is its answer.
        let changed = mask != 0 && at < 132;
        let status = u8::from(!peer_admits) ^ if at == 132 { mask } else { 0 };
        let out = Out {
            stream: theirs,
            sent: 0,
            at,
            mask,
        };
        let result = if connecting {
            let expected = match (expect, expect_other) {
                (true, true) => Some(PeerId([0xee; 32])),
                (true, false) => Some(peer_id),
                _ => None,
            };
            let side = async move {
                let mut mine = mine;
                unix_connecting(&mut mine, &me, expected, &hook).await
            };
            tokio::join!(side, accepting_peer(out, peer, peer_admits)).0
        } else {
            let side = async move {
                let mut mine = mine;
                unix_accepting(&mut mine, &me, &hook).await
            };
            tokio::join!(side, connecting_peer(out, peer)).0
        };
        (result, Some(peer_id), changed, status)
    });

    match (peer_id, changed) {
        // Raw bytes, or a changed byte: never a peer.
        (None, _) | (Some(_), true) => assert!(result.is_err(), "completed: {result:?}"),
        (Some(peer_id), false) => {
            let ok = admit && (!connecting || ((!expect || !expect_other) && status == 0));
            match result {
                Ok(peer) => {
                    assert!(ok, "completed when it should not");
                    assert_eq!(peer, peer_id);
                }
                Err(e) => assert!(!ok, "failed: {e}"),
            }
        }
    }
});
