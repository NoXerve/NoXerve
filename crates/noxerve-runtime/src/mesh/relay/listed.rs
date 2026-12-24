//! Listed paths: a worker that can link to none of the members its
//! destination lists still reaches it through one it links to.

use super::tests::{Member, all_see, hears, keys, pooled, start, until, whoami};
use super::*;

/// S links only to X; T links only to V1, V2 and V3, which it lists, and
/// which S cannot link to; X links to S and to all three. Three tries of the
/// members T lists miss; the path S, X, V, T is listed, and the first
/// stream takes it. T opens no relayed link itself, so the link is the
/// one S opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_reaches_a_member_through_one_it_links_to_when_it_reaches_none_listed() {
    let [ks, kx, k1, k2, k3, kt] = keys();
    let (s, t) = (ks.peer_id(), kt.peer_id());
    for other in [t, k1.peer_id(), k2.peer_id(), k3.peer_id()] {
        forbid_direct(s, other);
    }
    forbid_direct(kx.peer_id(), t);
    set_hop_limit(t, 0);
    let x = start(kx, None).await;
    let v1 = start(k1, Some(&x.worker)).await;
    let v2 = start(k2, Some(&x.worker)).await;
    let v3 = start(k3, Some(&x.worker)).await;
    let t = start(kt, Some(&v1.worker)).await;
    let mut listed = [v1.worker.id(), v2.worker.id(), v3.worker.id()];
    listed.sort_unstable();
    let knows = |m: &Member| {
        let mut via = m.worker.mesh().member_via(t.worker.id());
        via.sort_unstable();
        via == listed
    };
    // S joins once X knows what T lists, and learns it with the list X
    // sends it.
    // T's list comes to X with membership's news, quietly.
    hears(&x.worker, || knows(&x)).await;
    let s = start(ks, Some(&x.worker)).await;
    all_see(&[&s, &x, &v1, &v2, &v3, &t]).await;
    assert!(knows(&s), "s does not know the three members t lists");
    let mesh = s.worker.mesh();
    // A link S opened while T listed fewer counts for nothing.
    if let Some(early) = pooled(&s, &t) {
        early.conn.close().await;
        until("the early link is gone", async || {
            pooled(&s, &t).is_none_or(|l| l.is_closed())
        })
        .await;
    }

    let got = whoami(&s, &t).await;
    assert_eq!(got.ok(), Some(Value::Int(t.worker.id() as i64)));
    let link = pooled(&s, &t).expect("a pooled link to t");
    assert!(link.relayed && link.opened);
    assert_eq!(link.via, Some(x.worker.id()));
    // It took the path it holds before it dialled any of them.
    let unlinked = mesh.unlinked();
    assert!(listed.iter().all(|v| !unlinked.contains(v)), "{unlinked:?}");

    for m in [t, v3, v2, v1, x, s] {
        m.worker.shutdown().await;
    }
}

/// As above, but S's dials to the members T lists, and X's dial to T,
/// never end. S holds a listed path through X, so its first stream takes
/// it before any dial, and X passes it to a member T lists, which it holds
/// a link to, before it dials T: no deadline of a dial or of an attempt
/// decides it.
#[tokio::test(flavor = "multi_thread")]
async fn a_dial_that_hangs_holds_up_no_path_a_worker_holds() {
    let [ks, kx, k1, k2, k3, kt] = keys();
    let (s, t) = (ks.peer_id(), kt.peer_id());
    forbid_direct(s, t);
    for v in [k1.peer_id(), k2.peer_id(), k3.peer_id()] {
        hang_direct(s, v);
    }
    hang_direct(kx.peer_id(), t);
    set_hop_limit(t, 0);
    let x = start(kx, None).await;
    let v1 = start(k1, Some(&x.worker)).await;
    let v2 = start(k2, Some(&x.worker)).await;
    let v3 = start(k3, Some(&x.worker)).await;
    let t = start(kt, Some(&v1.worker)).await;
    let mut listed = [v1.worker.id(), v2.worker.id(), v3.worker.id()];
    listed.sort_unstable();
    let knows = |m: &Member| {
        let mut via = m.worker.mesh().member_via(t.worker.id());
        via.sort_unstable();
        via == listed
    };
    // T's list comes to X with membership's news, quietly.
    hears(&x.worker, || knows(&x)).await;
    let s = start(ks, Some(&x.worker)).await;
    all_see(&[&s, &x, &v1, &v2, &v3, &t]).await;
    assert!(knows(&s), "s does not know the three members t lists");
    if let Some(early) = pooled(&s, &t) {
        early.conn.close().await;
        until("the early link is gone", async || {
            pooled(&s, &t).is_none_or(|l| l.is_closed())
        })
        .await;
    }

    let got = whoami(&s, &t).await;
    assert_eq!(got.ok(), Some(Value::Int(t.worker.id() as i64)));
    let link = pooled(&s, &t).expect("a pooled link to t");
    assert!(link.relayed && link.opened);
    assert_eq!(link.via, Some(x.worker.id()));
    // No attempt of S or X waited for a dial: none was cut, so neither
    // marked the member it dialled.
    let unlinked = s.worker.mesh().unlinked();
    assert!(listed.iter().all(|v| !unlinked.contains(v)), "{unlinked:?}");
    assert!(!x.worker.mesh().unlinked().contains(&t.worker.id()));

    for m in [t, v3, v2, v1, x, s] {
        m.worker.shutdown().await;
    }
}

/// S cannot link to D, and R is its only relay. R's link to D drops, and
/// R answers S that it has no path to D: while S marks R for it, R stays
/// among S's relays to D, only after any other. Then the link comes back,
/// with no verdict on anyone, and S's next call goes through R.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_whose_path_came_back_is_tried_again() {
    let [ks, kr, kd] = keys();
    let (sp, rp, dp) = (ks.peer_id(), kr.peer_id(), kd.peer_id());
    forbid_direct(sp, dp);
    let r = start(kr, None).await;
    let s = start(ks, Some(&r.worker)).await;
    let d = start(kd, Some(&r.worker)).await;
    all_see(&[&s, &r, &d]).await;
    let expected = Some(Value::Int(d.worker.id() as i64));
    until("s reaches d", async || {
        whoami(&s, &d).await.ok() == expected
    })
    .await;

    // News that D lists others ends S's mark of R, and may come at any
    // time, even during the call that makes the mark. A try in which the
    // mark does not hold across both reads of the order tells nothing, and
    // the path drops again; only R left out while marked fails.
    const TRIES: usize = 5;
    let (mesh, relay, to) = (s.worker.mesh(), r.worker.id(), d.worker.id());
    let marked = || (0..=u8::MAX).any(|hops| mesh.no_path(to, hops).contains(&relay));
    let mut held = 0;
    for _ in 0..TRIES {
        // The link between R and D drops, and cannot open for now.
        forbid_direct(rp, dp);
        for (a, b) in [(&r, &d), (&d, &r)] {
            if let Some(link) = pooled(a, b) {
                link.conn.close().await;
            }
        }
        until("the link between r and d is gone", async || {
            pooled(&r, &d).is_none_or(|l| l.is_closed())
                && pooled(&s, &d).is_none_or(|l| l.is_closed())
        })
        .await;
        assert!(whoami(&s, &d).await.is_err(), "s reached d with no path");
        let before = marked();
        let order = mesh.relay_order(to);
        if before && marked() {
            assert!(
                order.contains(&relay),
                "s left out r, which it marked: {order:?}"
            );
            held += 1;
        }

        // It comes back.
        allow_direct(rp, dp);
        // R dials D again from its next membership round.
        until("r links to d again", async || {
            r.worker.mesh().direct_link(d.worker.id()).await.is_ok()
        })
        .await;
        if held > 0 {
            break;
        }
        until("s reaches d again", async || {
            whoami(&s, &d).await.ok() == expected
        })
        .await;
    }
    assert!(
        held > 0,
        "in none of {TRIES} tries did s hold its mark of r"
    );
    assert_eq!(whoami(&s, &d).await.ok(), expected);
    let link = pooled(&s, &d).expect("a pooled link to d");
    assert_eq!(link.via, Some(r.worker.id()));

    for m in [d, s, r] {
        m.worker.shutdown().await;
    }
}
