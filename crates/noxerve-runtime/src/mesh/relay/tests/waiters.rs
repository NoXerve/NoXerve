//! Callers and frames that wait for a link to a member. A caller waits for
//! the outcome of the one open that every caller to the member shares,
//! and nothing else wakes it, so what an event of the worker costs does
//! not grow with the callers that wait for one member. A frame waits in
//! the member's queue, as data and not as a task. Counted in looks, not in
//! time. And an open whose relayed open failed asks again only once a
//! relay may take it, so a caller that joins it late takes a relay that
//! came since, though the dial still hangs.

use super::*;
use crate::wire::Echo;

/// R, X, S and D, where S's only way to D is through R, which has no path
/// to D until the test lets R link to D. S's dial to D hangs, R may not
/// link to D directly, nor S to X, and D joins through X. S's streams pass
/// through one relay, and D's through none.
struct Four {
    r: Member,
    x: Member,
    s: Member,
    d: Member,
    /// The peer IDs of R and D.
    ends: (PeerId, PeerId),
}

impl Four {
    async fn new() -> Four {
        let [kr, kx, ks, kd] = keys();
        let (rp, dp) = (kr.peer_id(), kd.peer_id());
        hang_direct(ks.peer_id(), dp);
        forbid_direct(rp, dp);
        forbid_direct(ks.peer_id(), kx.peer_id());
        set_hop_limit(ks.peer_id(), 1);
        set_hop_limit(dp, 0);
        let r = start(kr, None).await;
        let x = start(kx, Some(&r.worker)).await;
        let s = start(ks, Some(&r.worker)).await;
        let d = start(kd, Some(&x.worker)).await;
        all_see(&[&r, &x, &s, &d]).await;
        let (mesh, to) = (s.worker.mesh(), d.worker.id());
        while let Some(early) = pooled(&s, &d).or_else(|| mesh.serving_link(to)) {
            early.conn.close().await;
            early.gone().await;
        }
        Four {
            r,
            x,
            s,
            d,
            ends: (rp, dp),
        }
    }

    /// R may link to D from now on, and does, after its next round.
    async fn let_r_link_to_d(&self) {
        let r = self.r.worker.mesh();
        allow_direct(self.ends.0, self.ends.1);
        let mut rounds = r.rounds();
        assert!(rounds.changed().await.is_ok(), "r left");
        let linked = r.direct_link(self.d.worker.id()).await;
        assert!(linked.is_ok(), "r did not link to d: {linked:?}");
    }

    async fn shutdown(self) {
        for m in [self.d, self.s, self.x, self.r] {
            m.worker.shutdown().await;
        }
    }
}

/// What S did while callers and frames waited for a link to D.
struct Waited {
    /// How often a wait of S looked whether what it waits for came.
    looks: u64,
    /// How often the ways from S to other workers may have changed
    /// meanwhile, the events that an open under way looks again on.
    changes: u64,
}

/// The ticks of S's pacer in which no link to D can open, as R has no
/// path to D, before the test lets R link to D.
const HELD: usize = 20;

/// `n` callers wait for a link from S to D, and `n` frames to D, while no
/// link to D can open, for [`HELD`] ticks and then until S's link to D
/// opens through R. What S did from their start to the end of the last
/// caller.
async fn waiting(n: usize) -> Waited {
    let four = Four::new().await;
    let (mesh, to) = (four.s.worker.mesh(), four.d.worker.id());
    let looks = mesh.looks.load(Ordering::Relaxed);
    let changes = mesh.relays.changes();
    let callers: Vec<_> = (0..n)
        .map(|_| {
            let mesh = mesh.clone();
            tokio::spawn(async move { mesh.member_link(to).await.map(|_| ()) })
        })
        .collect();
    for id in 0..n as u64 {
        mesh.send_frame(to, Frame::Echo(Echo { id }));
    }
    let driver = mesh.driver.clone();
    for _ in 0..HELD {
        assert!(driver.ticks(1).await, "s left");
    }
    assert!(
        !callers.iter().any(|c| c.is_finished()),
        "a caller ended while no link to d could open"
    );
    four.let_r_link_to_d().await;
    for caller in callers {
        let got = caller.await.expect("a caller panicked");
        assert!(got.is_ok(), "no link to D opened: {got:?}");
    }
    // The frames waited for the same open, and none failed.
    assert_eq!(mesh.queued.unsent(), 0, "a frame that waited was not sent");
    let waited = Waited {
        looks: mesh.looks.load(Ordering::Relaxed) - looks,
        changes: mesh.relays.changes() - changes,
    };
    four.shutdown().await;
    waited
}

/// A caller looks at most twice, as it begins to wait and as the outcome
/// comes, and the one open looks a few times on each change of the ways
/// to other workers. So the looks beyond two for each caller grow with
/// those changes alone, and each costs as much with 2,000 callers to one
/// member as with 100. A wait that each step of S woke would look once
/// for each caller on each step, of which the window has [`HELD`] at
/// least, one for each tick.
#[tokio::test(flavor = "multi_thread")]
async fn each_event_costs_as_much_however_many_wait_for_a_link_to_a_member() {
    for n in [100, 2_000] {
        let Waited { looks, changes } = waiting(n).await;
        let beyond = looks.saturating_sub(2 * n as u64);
        assert!(
            beyond <= 4 * changes + 64,
            "{n} callers: {looks} looks in {changes} changes, {beyond} beyond two for each caller"
        );
    }
}

/// R, the only relay S links to, has no path to D at first, so the relayed
/// open beside S's hung dial to D fails. While R's reason holds, S opens
/// no relayed link to D again, round after round, and frames to D wait in
/// its queue as data. Then R links to D, and the open, which the first
/// caller still waits for, asks R again, so it and a call that comes later
/// reach D through R, though the dial still hangs.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_that_joins_an_open_late_takes_a_relay_that_came_since() {
    let four = Four::new().await;
    let (mesh, relay, to) = (four.s.worker.mesh(), four.r.worker.id(), four.d.worker.id());

    let first = {
        let mesh = mesh.clone();
        tokio::spawn(async move { mesh.member_link(to).await.map(|_| ()) })
    };
    // R answers S that it has no path to D, which S marks.
    let marked = || (0..=u8::MAX).any(|hops| mesh.no_path(to, hops).contains(&relay));
    hears(&four.s.worker, marked).await;
    assert!(!first.is_finished(), "s reached d with no path");

    // Each relayed open S begins beside the dial to D follows a mark that
    // ended, over two rounds of S, in which an open that asked again each
    // round would ask twice.
    let begun = mesh.begun_beside(to).len();
    let (driver, mut cleared, mut held) = (mesh.driver.clone(), 0, true);
    let rounds = mesh.rounds();
    let from = *rounds.borrow();
    while *rounds.borrow() < from + 2 {
        assert!(driver.ticks(1).await, "s left");
        let now = marked();
        cleared += usize::from(held && !now);
        held = now;
    }
    let again = mesh.begun_beside(to).len() - begun;
    assert!(
        again <= cleared + 1,
        "{again} relayed opens to d in two rounds, with {cleared} marks that ended"
    );

    // Frames to D wait in its queue, all but the one its task sends, as no
    // link to D can open.
    const FRAMES: u64 = 100;
    for id in 0..FRAMES {
        mesh.send_frame(to, Frame::Echo(Echo { id }));
    }
    let queued = || mesh.queued.most.load(Ordering::Relaxed) as u64;
    hears(&four.s.worker, || queued() + 1 >= FRAMES).await;

    four.let_r_link_to_d().await;
    let got = whoami(&four.s, &four.d).await;
    assert_eq!(got.ok(), Some(Value::Int(to as i64)));
    let link = pooled(&four.s, &four.d).expect("a pooled link to d");
    assert!(link.relayed, "the hung dial to d opened a link");
    assert_eq!(link.via, Some(relay));
    let first = first.await.expect("the first caller panicked");
    assert!(first.is_ok(), "{first:?}");
    four.shutdown().await;
}
