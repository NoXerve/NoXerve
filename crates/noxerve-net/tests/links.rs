//! Every link driver over loopback: frames both ways, authenticated peer IDs,
//! peer pinning, admission and frame limits.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use noxerve_net::{Connection, Link, LinkAddr, LinkError, Listener, PeerId, PeerKey};

/// Fails a test instead of hanging it.
async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

fn key() -> Arc<PeerKey> {
    Arc::new(PeerKey::generate().unwrap())
}

/// `b` connects to `a`'s listener; returns (listener, a's end, b's end).
async fn pair(
    a: &dyn Link,
    b: &dyn Link,
    addr: &LinkAddr,
    expected: Option<PeerId>,
) -> (Box<dyn Listener>, Box<dyn Connection>, Box<dyn Connection>) {
    let listener = a.listen(addr).await.unwrap();
    let target = listener.local_addr();
    let (b_end, a_end) =
        within(async { tokio::join!(b.connect(&target, expected), listener.accept()) }).await;
    (listener, a_end.unwrap(), b_end.unwrap())
}

async fn frames_both_ways(a: &dyn Link, a_id: PeerId, b: &dyn Link, b_id: PeerId, addr: &LinkAddr) {
    let (listener, a_end, b_end) = pair(a, b, addr, Some(a_id)).await;
    assert_eq!(a_end.peer_id(), b_id);
    assert_eq!(b_end.peer_id(), a_id);

    // Both ends export the same bytes for a label, other bytes for another
    // label, and another connection between the same two exports others.
    let exported = a_end.export(b"label").unwrap();
    assert_eq!(b_end.export(b"label").unwrap(), exported);
    assert_ne!(a_end.export(b"other").unwrap(), exported);
    let target = listener.local_addr();
    let (again, _) =
        within(async { tokio::join!(b.connect(&target, Some(a_id)), listener.accept()) }).await;
    assert_ne!(again.unwrap().export(b"label").unwrap(), exported);

    within(async {
        b_end.send(Bytes::from_static(b"ping")).await.unwrap();
        assert_eq!(a_end.recv().await.unwrap().unwrap(), "ping");
        a_end.send(Bytes::from_static(b"pong")).await.unwrap();
        assert_eq!(b_end.recv().await.unwrap().unwrap(), "pong");

        // Many frames, an empty one and a large one, in order, then close.
        // Sending and receiving run concurrently: a socket buffer is smaller
        // than what is sent.
        let big = Bytes::from(vec![7u8; 200_000]);
        let sending = async {
            for i in 0..100u32 {
                b_end
                    .send(Bytes::from(i.to_be_bytes().to_vec()))
                    .await
                    .unwrap();
            }
            b_end.send(Bytes::new()).await.unwrap();
            b_end.send(big.clone()).await.unwrap();
            b_end.close().await;
        };
        let receiving = async {
            for i in 0..100u32 {
                assert_eq!(a_end.recv().await.unwrap().unwrap(), &i.to_be_bytes()[..]);
            }
            assert_eq!(a_end.recv().await.unwrap().unwrap(), "");
            assert_eq!(a_end.recv().await.unwrap().unwrap(), big);
            assert!(
                a_end.recv().await.unwrap().is_none(),
                "closed after the last frame"
            );
        };
        tokio::join!(sending, receiving);
        assert!(b_end.send(Bytes::from_static(b"late")).await.is_err());
    })
    .await;
}

async fn wrong_peer_is_rejected(a: &dyn Link, a_id: PeerId, b: &dyn Link, addr: &LinkAddr) {
    let listener = a.listen(addr).await.unwrap();
    let wrong = PeerKey::generate().unwrap().peer_id();
    let result = within(b.connect(&listener.local_addr(), Some(wrong))).await;
    match result {
        Err(LinkError::PeerMismatch { expected, actual }) => {
            assert_eq!(expected, wrong);
            assert_eq!(actual, a_id);
        }
        Err(other) => panic!("expected a peer mismatch, got {other}"),
        Ok(_) => panic!("connected to the wrong peer"),
    }
}

async fn refused_by_admission(a: &dyn Link, b: &dyn Link, addr: &LinkAddr) {
    let listener = a.listen(addr).await.unwrap();
    let result = within(b.connect(&listener.local_addr(), None)).await;
    assert!(result.is_err(), "an unadmitted peer must not connect");
}

/// `a` accepts at most 1 KiB frames, `b` up to the default.
async fn oversized_frames(a: &dyn Link, b: &dyn Link, addr: &LinkAddr) {
    let (_listener, a_end, b_end) = pair(a, b, addr, None).await;
    within(async {
        // The sender refuses a frame over its own limit, and stays usable.
        match a_end.send(Bytes::from(vec![0u8; 1025])).await {
            Err(LinkError::FrameTooLarge {
                size: 1025,
                max: 1024,
            }) => {}
            other => panic!("expected FrameTooLarge, got {other:?}"),
        }
        a_end.send(Bytes::from(vec![1u8; 1024])).await.unwrap();
        assert_eq!(b_end.recv().await.unwrap().unwrap().len(), 1024);

        // The receiver refuses a frame over its limit before reading it.
        b_end.send(Bytes::from(vec![0u8; 2048])).await.unwrap();
        match a_end.recv().await {
            Err(LinkError::OversizedFrameReceived { max: 1024 }) => {}
            other => panic!("expected OversizedFrameReceived, got {other:?}"),
        }
    })
    .await;
}

/// A peer that takes no frame fills the link until a send waits for room.
/// `abort` ends that send with an error, and the peer's `recv` ends once it
/// has read what arrived, so nothing waits for the peer.
///
/// The accepting end fills the link and aborts, and the connecting end is
/// the peer that must learn of it. Over QUIC the abort tells the peer in
/// one datagram, its `CONNECTION_CLOSE`, which may be lost, as on macOS
/// when the burst has filled a socket. The peer then learns of the abort
/// only from the answer to a packet of its own, and a peer that sends
/// nothing sends its first at its keep-alive (protocol.md, section 4.2.1),
/// as late as the guard of [`within`]. So once the send is cut the peer
/// sends a frame, and its stack sends that frame until it is acknowledged.
/// The aborted end answers each copy with its close while it keeps the
/// connection, and with a stateless reset once it has forgotten it (RFC
/// 9000, section 10.3). The connecting end holds the token that proves
/// such a reset, which the accepting end gave it in its transport
/// parameters; the accepting end holds none for the connecting end's
/// first connection ID, which is why the end that aborts here is the
/// accepting one. The end of `recv` comes on one of those answers.
async fn abort_cuts_a_waiting_send(a: &dyn Link, b: &dyn Link, addr: &LinkAddr) {
    let (_listener, a_end, b_end) = pair(a, b, addr, None).await;
    let a_end: Arc<dyn Connection> = Arc::from(a_end);
    let sender = a_end.clone();
    // More than any socket buffer, ring or flow-control window holds.
    let sending = tokio::spawn(async move {
        let frame = Bytes::from(vec![5u8; 512 * 1024]);
        for _ in 0..64 {
            sender.send(frame.clone()).await?;
        }
        Ok::<(), LinkError>(())
    });
    // The sends are under way once the first frame is in; the peer reads
    // no more, so the sends that follow fill the link until one waits for
    // room. The test holds whenever it aborts.
    within(async { assert!(b_end.recv().await.unwrap().is_some()) }).await;
    a_end.abort();
    let sent = within(sending).await.unwrap();
    assert!(
        sent.is_err(),
        "every send went out to a peer that took none"
    );
    within(async {
        let _ = b_end.send(Bytes::from_static(b"after the abort")).await;
        while let Ok(Some(_)) = b_end.recv().await {}
    })
    .await;
}

mod quic {
    use super::*;
    use noxerve_net::QuicLink;

    fn loopback() -> LinkAddr {
        "quic://127.0.0.1:0".parse().unwrap()
    }

    #[tokio::test]
    async fn frames_both_ways() {
        let (ka, kb) = (key(), key());
        let a = QuicLink::new(&ka).unwrap();
        let b = QuicLink::new(&kb).unwrap();
        super::frames_both_ways(&a, ka.peer_id(), &b, kb.peer_id(), &loopback()).await;
    }

    #[tokio::test]
    async fn abort_cuts_a_waiting_send() {
        let a = QuicLink::new(&key()).unwrap();
        let b = QuicLink::new(&key()).unwrap();
        super::abort_cuts_a_waiting_send(&a, &b, &loopback()).await;
    }

    /// A peer whose program reads nothing still acknowledges what fit in
    /// the credit it gave: `close` returns, and the peer then reads every
    /// frame and the end.
    #[tokio::test]
    async fn close_returns_while_the_peer_reads_nothing() {
        let a = QuicLink::new(&key()).unwrap();
        let b = QuicLink::new(&key()).unwrap();
        let (_listener, a_end, b_end) = pair(&a, &b, &loopback(), None).await;
        for i in 0..32u8 {
            within(b_end.send(Bytes::from(vec![i; 1024])))
                .await
                .unwrap();
        }
        within(b_end.close()).await;
        for i in 0..32u8 {
            let frame = within(a_end.recv()).await.unwrap().unwrap();
            assert_eq!(frame, vec![i; 1024]);
        }
        assert!(within(a_end.recv()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn frames_both_ways_over_ipv6() {
        let (ka, kb) = (key(), key());
        let a = QuicLink::new(&ka).unwrap();
        let b = QuicLink::new(&kb).unwrap();
        let addr = "quic://[::1]:0".parse().unwrap();
        super::frames_both_ways(&a, ka.peer_id(), &b, kb.peer_id(), &addr).await;
    }

    #[tokio::test]
    async fn wrong_expected_peer_is_rejected() {
        let (ka, kb) = (key(), key());
        let a = QuicLink::new(&ka).unwrap();
        let b = QuicLink::new(&kb).unwrap();
        super::wrong_peer_is_rejected(&a, ka.peer_id(), &b, &loopback()).await;
    }

    #[tokio::test]
    async fn admission_hook_refuses() {
        let (ka, kb) = (key(), key());
        let refused = kb.peer_id();
        let a = QuicLink::new(&ka)
            .unwrap()
            .with_admission(move |peer: &PeerId| *peer != refused);
        let b = QuicLink::new(&kb).unwrap();
        super::refused_by_admission(&a, &b, &loopback()).await;
    }

    #[tokio::test]
    async fn oversized_frames_are_rejected() {
        let (ka, kb) = (key(), key());
        let a = QuicLink::new(&ka).unwrap().with_max_frame_size(1024);
        let b = QuicLink::new(&kb).unwrap();
        super::oversized_frames(&a, &b, &loopback()).await;
    }

    /// A released listener frees its address before it returns, on either
    /// family, with a peer that answers and with one that fell silent,
    /// whose packets stop in a proxy between the two.
    #[tokio::test]
    async fn a_released_listener_frees_its_address() {
        let (a, b) = (
            QuicLink::new(&key()).unwrap(),
            QuicLink::new(&key()).unwrap(),
        );
        let families = [
            std::net::IpAddr::from(std::net::Ipv4Addr::LOCALHOST),
            std::net::IpAddr::from(std::net::Ipv6Addr::LOCALHOST),
        ];
        for (here, silent) in families.into_iter().flat_map(|h| [(h, false), (h, true)]) {
            let listener = a.listen(&LinkAddr::quic((here, 0).into())).await.unwrap();
            let LinkAddr::Quic { port, .. } = listener.local_addr() else {
                unreachable!()
            };
            let proxy = tokio::net::UdpSocket::bind((here, 0)).await.unwrap();
            let through = LinkAddr::quic(proxy.local_addr().unwrap());
            let passes = tokio::spawn(async move {
                let (mut packet, mut peer) = ([0; 2048], None);
                loop {
                    let Ok((n, from)) = proxy.recv_from(&mut packet).await else {
                        continue;
                    };
                    let to = if from.port() == port {
                        peer.expect("the peer spoke first")
                    } else {
                        peer = Some(from);
                        (here, port).into()
                    };
                    let _ = proxy.send_to(&packet[..n], to).await;
                }
            });
            let (accepted, connected) =
                within(async { tokio::join!(listener.accept(), b.connect(&through, None)) }).await;
            let (accepted, connected) = (accepted.unwrap(), connected.unwrap());
            if silent {
                passes.abort();
            }
            drop(accepted);
            within(listener.release()).await;
            std::net::UdpSocket::bind((here, port)).expect("the address is free");
            if !silent {
                // The peer heard that the link closed.
                assert!(within(connected.recv()).await.unwrap().is_none());
            }
            passes.abort();
        }
    }

    #[tokio::test]
    async fn rejects_other_schemes() {
        let a = QuicLink::new(&key()).unwrap();
        let addr = LinkAddr::unix("/tmp/x.sock");
        assert!(matches!(
            a.listen(&addr).await,
            Err(LinkError::WrongScheme { .. })
        ));
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use noxerve_net::UnixLink;

    fn socket(dir: &tempfile::TempDir) -> LinkAddr {
        LinkAddr::unix(dir.path().join("a.sock"))
    }

    #[tokio::test]
    async fn frames_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let (ka, kb) = (key(), key());
        let (a_id, b_id) = (ka.peer_id(), kb.peer_id());
        let a = UnixLink::new(ka);
        let b = UnixLink::new(kb);
        super::frames_both_ways(&a, a_id, &b, b_id, &socket(&dir)).await;
    }

    #[tokio::test]
    async fn abort_cuts_a_waiting_send() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (UnixLink::new(key()), UnixLink::new(key()));
        super::abort_cuts_a_waiting_send(&a, &b, &socket(&dir)).await;
    }

    #[tokio::test]
    async fn wrong_expected_peer_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (ka, kb) = (key(), key());
        let a_id = ka.peer_id();
        super::wrong_peer_is_rejected(&UnixLink::new(ka), a_id, &UnixLink::new(kb), &socket(&dir))
            .await;
    }

    #[tokio::test]
    async fn admission_hook_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let (ka, kb) = (key(), key());
        let refused = kb.peer_id();
        let a = UnixLink::new(ka).with_admission(move |peer: &PeerId| *peer != refused);
        let b = UnixLink::new(kb);
        let listener = a.listen(&socket(&dir)).await.unwrap();
        match within(b.connect(&listener.local_addr(), None)).await {
            Err(LinkError::NotAdmitted(peer)) => assert_eq!(peer, refused),
            Err(other) => panic!("expected NotAdmitted, got {other}"),
            Ok(_) => panic!("an unadmitted peer connected"),
        }
    }

    #[tokio::test]
    async fn oversized_frames_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let a = UnixLink::new(key()).with_max_frame_size(1024);
        let b = UnixLink::new(key());
        super::oversized_frames(&a, &b, &socket(&dir)).await;
    }

    #[tokio::test]
    async fn dropping_the_listener_removes_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let addr = socket(&dir);
        let listener = UnixLink::new(key()).listen(&addr).await.unwrap();
        assert!(dir.path().join("a.sock").exists());
        drop(listener);
        assert!(!dir.path().join("a.sock").exists());
    }

    /// Only this account can connect: the socket file has mode `0600`,
    /// whatever the umask let through.
    #[tokio::test]
    async fn only_this_account_can_connect() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let listener = UnixLink::new(key()).listen(&socket(&dir)).await.unwrap();
        let meta = std::fs::symlink_metadata(dir.path().join("a.sock")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        drop(listener);
    }
}

#[cfg(unix)]
mod shm {
    use super::*;
    use noxerve_net::ShmLink;

    /// The environment variable that turns `peer_process` into the peer of
    /// `peer_death_ends_the_connection`.
    const PEER_ADDR: &str = "NOXERVE_SHM_TEST_PEER_ADDR";

    fn socket(dir: &tempfile::TempDir) -> LinkAddr {
        LinkAddr::shm(dir.path().join("a.sock"))
    }

    #[tokio::test]
    async fn frames_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let (ka, kb) = (key(), key());
        let (a_id, b_id) = (ka.peer_id(), kb.peer_id());
        let a = ShmLink::new(ka);
        let b = ShmLink::new(kb);
        super::frames_both_ways(&a, a_id, &b, b_id, &socket(&dir)).await;
    }

    #[tokio::test]
    async fn abort_cuts_a_waiting_send() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (ShmLink::new(key()), ShmLink::new(key()));
        super::abort_cuts_a_waiting_send(&a, &b, &socket(&dir)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn frames_both_ways_on_two_threads() {
        let dir = tempfile::tempdir().unwrap();
        let (ka, kb) = (key(), key());
        let (a_id, b_id) = (ka.peer_id(), kb.peer_id());
        let a = ShmLink::new(ka);
        let b = ShmLink::new(kb);
        super::frames_both_ways(&a, a_id, &b, b_id, &socket(&dir)).await;
    }

    /// Many frames through small rings: the sender waits for room, and
    /// frames wrap around the end of the ring at every offset. It ends when
    /// every frame has arrived: a side that is never woken keeps it from
    /// ending.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn small_rings_wrap_and_wait_for_room() {
        let dir = tempfile::tempdir().unwrap();
        let a = ShmLink::new(key()).with_ring_size(4096);
        let b = ShmLink::new(key()).with_ring_size(8192);
        assert_eq!(a.properties().max_frame_size, 4092);
        let (_listener, a_end, b_end) = pair(&a, &b, &socket(&dir), None).await;
        let frame = |i: u32| -> Bytes {
            let len = (i as usize * 37) % 4093;
            Bytes::from((0..len).map(|j| (j as u32 ^ i) as u8).collect::<Vec<u8>>())
        };
        {
            let a_to_b = async {
                for i in 0..3000 {
                    a_end.send(frame(i)).await.unwrap();
                }
            };
            let b_from_a = async {
                for i in 0..3000 {
                    assert_eq!(b_end.recv().await.unwrap().unwrap(), frame(i));
                }
            };
            let b_to_a = async {
                for i in 0..3000 {
                    b_end.send(frame(i)).await.unwrap();
                }
            };
            let a_from_b = async {
                for i in 0..3000 {
                    assert_eq!(a_end.recv().await.unwrap().unwrap(), frame(i));
                }
            };
            tokio::join!(a_to_b, b_from_a, b_to_a, a_from_b);
        }
    }

    #[tokio::test]
    async fn wrong_expected_peer_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (ka, kb) = (key(), key());
        let a_id = ka.peer_id();
        super::wrong_peer_is_rejected(&ShmLink::new(ka), a_id, &ShmLink::new(kb), &socket(&dir))
            .await;
    }

    #[tokio::test]
    async fn admission_hook_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let (ka, kb) = (key(), key());
        let refused = kb.peer_id();
        let a = ShmLink::new(ka).with_admission(move |peer: &PeerId| *peer != refused);
        let b = ShmLink::new(kb);
        let listener = a.listen(&socket(&dir)).await.unwrap();
        match within(b.connect(&listener.local_addr(), None)).await {
            Err(LinkError::NotAdmitted(peer)) => assert_eq!(peer, refused),
            Err(other) => panic!("expected NotAdmitted, got {other}"),
            Ok(_) => panic!("an unadmitted peer connected"),
        }
    }

    #[tokio::test]
    async fn oversized_frames_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let a = ShmLink::new(key()).with_max_frame_size(1024);
        let b = ShmLink::new(key());
        super::oversized_frames(&a, &b, &socket(&dir)).await;
    }

    #[tokio::test]
    async fn the_ring_bounds_the_frame_size() {
        let dir = tempfile::tempdir().unwrap();
        let a = ShmLink::new(key())
            .with_ring_size(5000)
            .with_max_frame_size(1 << 20);
        assert_eq!(a.properties().max_frame_size, 8192 - 4);
        let b = ShmLink::new(key());
        let (_listener, a_end, b_end) = pair(&a, &b, &socket(&dir), None).await;
        within(async {
            match a_end.send(Bytes::from(vec![0u8; 8189])).await {
                Err(LinkError::FrameTooLarge {
                    size: 8189,
                    max: 8188,
                }) => {}
                other => panic!("expected FrameTooLarge, got {other:?}"),
            }
            a_end.send(Bytes::from(vec![3u8; 8188])).await.unwrap();
            assert_eq!(b_end.recv().await.unwrap().unwrap().len(), 8188);
        })
        .await;
    }

    #[tokio::test]
    async fn rejects_other_schemes() {
        let a = ShmLink::new(key());
        let addr = LinkAddr::unix("/tmp/x.sock");
        assert!(matches!(
            a.listen(&addr).await,
            Err(LinkError::WrongScheme { .. })
        ));
    }

    #[tokio::test]
    async fn a_unix_link_cannot_connect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sock");
        let listener = ShmLink::new(key())
            .listen(&LinkAddr::shm(&path))
            .await
            .unwrap();
        assert_eq!(listener.local_addr(), LinkAddr::shm(&path));
        let unix = noxerve_net::UnixLink::new(key());
        assert!(
            within(unix.connect(&LinkAddr::unix(&path), None))
                .await
                .is_err()
        );
    }

    /// The peer of `peer_death_ends_the_connection`, run in its own process:
    /// connects, sends three frames and waits to be killed. Does nothing
    /// in an ordinary test run.
    #[tokio::test]
    async fn peer_process() {
        let Ok(addr) = std::env::var(PEER_ADDR) else {
            return;
        };
        let link = ShmLink::new(key());
        let conn = link.connect(&addr.parse().unwrap(), None).await.unwrap();
        for frame in ["one", "two", "three"] {
            conn.send(Bytes::from_static(frame.as_bytes()))
                .await
                .unwrap();
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }

    #[tokio::test]
    async fn peer_death_ends_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let link = ShmLink::new(key());
        let listener = link.listen(&socket(&dir)).await.unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["shm::peer_process", "--exact", "--test-threads=1"])
            .env(PEER_ADDR, listener.local_addr().to_string())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let conn = within(listener.accept()).await.unwrap();
        within(async {
            for frame in ["one", "two", "three"] {
                assert_eq!(conn.recv().await.unwrap().unwrap(), frame);
            }
        })
        .await;
        // SIGKILL: the peer gets no chance to close anything itself.
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(within(conn.recv()).await.unwrap().is_none());
        assert!(within(conn.recv()).await.unwrap().is_none());
    }
}
