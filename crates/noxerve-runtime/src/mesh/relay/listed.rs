//! Listed paths: a worker that can link to none of the members its
//! destination lists still reaches it through one it links to.

use super::tests::{Member, all_see, hears, keys, pooled, start, until, whoami};
use super::*;

/// Whether `m` knows that `of` lists `listed`, which is sorted.
fn lists(m: &Member, of: &Member, listed: &[WorkerId]) -> bool {
    let mut via = m.worker.mesh().member_via(of.worker.id());
    via.sort_unstable();
    via == listed
}

/// Waits until `m` has caught up. A catch-up asks every worker it hears
/// of, and its question opens a link as any frame does, through relays
/// too, so a test that counts the dials of what came after waits for this
/// first, so that the dials it counts are its own.
async fn settled(m: &Member) {
    let mesh = m.worker.mesh();
    hears(&m.worker, || !mesh.pins(|p| p.is_catching_up())).await;
}

/// How often `m`'s relayed opens, and the streams it passed on, dialled
/// each of `workers`.
fn dials(m: &Member, workers: &[WorkerId]) -> Vec<u64> {
    let mesh = m.worker.mesh();
    workers.iter().map(|&w| mesh.relay_dials(w)).collect()
}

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
    // S joins once X knows what T lists, and learns it with the list X
    // sends it.
    // T's list comes to X with membership's news, quietly.
    hears(&x.worker, || lists(&x, &t, &listed)).await;
    let s = start(ks, Some(&x.worker)).await;
    all_see(&[&s, &x, &v1, &v2, &v3, &t]).await;
    assert!(
        lists(&s, &t, &listed),
        "s does not know the three members t lists"
    );
    settled(&s).await;
    // A link S opened while T listed fewer counts for nothing.
    if let Some(early) = pooled(&s, &t) {
        early.conn.close().await;
        early.gone().await;
    }

    let before = dials(&s, &listed);
    let got = whoami(&s, &t).await;
    let expected = Value::Int(t.worker.id() as i64);
    assert_eq!(got.as_ref().ok(), Some(&expected), "{got:?}");
    let link = pooled(&s, &t).expect("a pooled link to t");
    assert!(link.relayed && link.opened);
    assert_eq!(link.via, Some(x.worker.id()));
    // It took the path it holds before it dialled any of them.
    assert_eq!(dials(&s, &listed), before, "s dialled a member t lists");

    for m in [t, v3, v2, v1, x, s] {
        m.worker.shutdown().await;
    }
}

/// As above, but S's dials to the members T lists, and X's dial to T,
/// never end. S holds a listed path through X, so its first stream takes
/// it before any dial, and X passes it to a member T lists, which it holds
/// a link to, before it dials T. No deadline of a dial or of an attempt
/// decides it.
/// T, whose streams no relay passes on, dials X for its catch-up, one dial
/// at a time.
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
    // T's list comes to X with membership's news, quietly.
    hears(&x.worker, || lists(&x, &t, &listed)).await;
    // T's catch-up dial to X hangs, and holds up no question to another
    // worker. Each goes by a task of its own, so V1, V2 and V3 answer and
    // T waits for X alone.
    let x_only = [x.worker.id()];
    let mesh = t.worker.mesh();
    hears(&t.worker, || mesh.pins(|p| p.awaited()) == x_only).await;
    let s = start(ks, Some(&x.worker)).await;
    all_see(&[&s, &x, &v1, &v2, &v3, &t]).await;
    assert!(
        lists(&s, &t, &listed),
        "s does not know the three members t lists"
    );
    settled(&s).await;
    settled(&x).await;
    if let Some(early) = pooled(&s, &t) {
        early.conn.close().await;
        early.gone().await;
    }

    let before = (dials(&s, &listed), dials(&x, &[t.worker.id()]));
    let got = whoami(&s, &t).await;
    let expected = Value::Int(t.worker.id() as i64);
    assert_eq!(got.as_ref().ok(), Some(&expected), "{got:?}");
    let link = pooled(&s, &t).expect("a pooled link to t");
    assert!(link.relayed && link.opened);
    assert_eq!(link.via, Some(x.worker.id()));
    // Neither S's open nor X's stream dialled anyone for the call. A dial
    // of either would have hung, and the call with it.
    let after = (dials(&s, &listed), dials(&x, &[t.worker.id()]));
    assert_eq!(
        after, before,
        "a dial of s to a member t lists, or of x to t"
    );
    // T, which no relay takes a stream from, dials X itself for its
    // catch-up, and that dial hangs. It is the only one, however often T
    // asks, and whatever else of T wants a link to X shares it.
    let open = t.worker.mesh().outstanding_dials(x.worker.id());
    assert!(open <= 1, "{open} dials of t to x");

    for m in [t, v3, v2, v1, x, s] {
        m.worker.shutdown().await;
    }
}

/// Calls S to D, whose dial hangs, with R between them as the relay, and
/// gives each relayed open S began beside a dial to D since the links S
/// held to D closed, as the round of membership of its call and that in
/// which the open began. S still dials D when the call is made, so the
/// dial hangs beside it. The call ends by relay within the round after
/// its own: a wait past that panics, counted in S's rounds, so a relay
/// that never starts fails the test rather than holding it up.
async fn call_past_a_hung_dial(s: &Member, d: &Member) -> Vec<(u64, u64)> {
    let (mesh, to) = (s.worker.mesh(), d.worker.id());
    // A relayed open under way, begun before the count, would be shared
    // with the call and give it a link with no open of its own, so it ends
    // first, as rounds go by.
    let mut rounds = mesh.rounds();
    while mesh.opens_relayed(to) {
        assert!(rounds.changed().await.is_ok(), "s left");
    }
    let before = mesh.begun_beside(to).len();
    // A second open link to D would take the closed one's place in the
    // pool and carry the call, so every link S holds to D closes.
    while let Some(early) = pooled(s, d).or_else(|| mesh.serving_link(to)) {
        early.conn.close().await;
        early.gone().await;
    }
    assert!(mesh.dials(to), "S gave up dialling D before the call");
    let dialled = mesh.dials_ended(to);
    let called = *rounds.borrow_and_update();
    let call = whoami(s, d);
    tokio::pin!(call);
    let got = loop {
        tokio::select! {
            got = &mut call => break got,
            changed = rounds.changed() => {
                assert!(changed.is_ok(), "s left");
                let now = *rounds.borrow_and_update();
                assert!(
                    now <= called + 1,
                    "the call outlived its round: its dial hangs, and no relay carried it by the round after the call's"
                );
            }
        }
    };
    assert_eq!(got.ok(), Some(Value::Int(to as i64)));
    assert_eq!(
        mesh.dials_ended(to),
        dialled,
        "a dial to D ended before the relay carried the call: it failed rather than hung"
    );
    let link = pooled(s, d).expect("a pooled link to d");
    assert!(link.relayed, "the hung dial opened a link");
    let begun = mesh.begun_beside(to).split_off(before);
    assert!(
        !begun.is_empty(),
        "no relayed open began beside a dial since the count of {before}: {:?}",
        mesh.begun_beside(to)
    );
    begun
}

/// S's dial to D hangs, and D is in S's reach, as S hears R, which hears
/// D. D's streams pass through no relay, so every relayed link between the
/// two is one S opened, and D's own catch-up waits for it. A relayed open
/// beside a dial waits for the end of a round of membership after its
/// call, and no longer: a dial that opens within a round never races, and
/// one that hangs gives way one round later. So every relayed open S
/// begins beside a dial to D, for its catch-up or for the call, begins in
/// the round after its call's.
#[tokio::test(flavor = "multi_thread")]
async fn a_hung_dial_to_a_member_in_reach_gives_way_to_a_relay_a_round_after_the_call() {
    let [ks, kr, kd] = keys();
    hang_direct(ks.peer_id(), kd.peer_id());
    set_hop_limit(kd.peer_id(), 0);
    let r = start(kr, None).await;
    let s = start(ks, Some(&r.worker)).await;
    let d = start(kd, Some(&r.worker)).await;
    all_see(&[&s, &r, &d]).await;
    let (mesh, to) = (s.worker.mesh(), d.worker.id());
    assert_eq!(mesh.with_membership(|m| m.is_out_of_reach(to)), Some(false));

    for (called, began) in call_past_a_hung_dial(&s, &d).await {
        assert_eq!(
            began,
            called + 1,
            "a relayed open began in round {began} for a call in {called}"
        );
    }

    for m in [d, s, r] {
        m.worker.shutdown().await;
    }
}

/// As above, but S hears nobody, so D is out of its reach: the relayed
/// open beside the hung dial begins at once, in the round of the call.
#[tokio::test(flavor = "multi_thread")]
async fn a_hung_dial_to_a_member_out_of_reach_gives_way_to_a_relay_at_once() {
    let [ks, kr, kd] = keys();
    hang_direct(ks.peer_id(), kd.peer_id());
    set_hop_limit(kd.peer_id(), 0);
    let r = start(kr, None).await;
    let s = start(ks, Some(&r.worker)).await;
    let d = start(kd, Some(&r.worker)).await;
    all_see(&[&s, &r, &d]).await;
    settled(&s).await;
    let (mesh, to) = (s.worker.mesh(), d.worker.id());
    mesh.deafen_to(r.worker.id());
    mesh.deafen_to(to);
    hears(&s.worker, || {
        mesh.with_membership(|m| m.is_out_of_reach(to)) == Some(true)
    })
    .await;

    for (called, began) in call_past_a_hung_dial(&s, &d).await {
        assert_eq!(
            began, called,
            "a relayed open began in round {began} for a call in {called}"
        );
    }

    for m in [d, s, r] {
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

/// T can open no relayed stream (its hop limit is 0), and S opens none
/// itself. Both joined through X, the only worker either links to. Only a
/// direct link reaches S, and T's catch-up dials it, as any frame to S
/// would. Both catch up.
#[tokio::test(flavor = "multi_thread")]
async fn a_catch_up_dials_a_worker_that_no_relay_can_reach() {
    let [kx, ks, kt] = keys();
    set_hop_limit(kt.peer_id(), 0);
    OPENS_NONE.lock().unwrap().push(ks.peer_id());
    let x = start(kx, None).await;
    let s = start(ks, Some(&x.worker)).await;
    let t = start(kt, Some(&x.worker)).await;
    all_see(&[&x, &s, &t]).await;
    for m in [&s, &t] {
        let mesh = m.worker.mesh();
        hears(&m.worker, || !mesh.pins(|p| p.is_catching_up())).await;
    }
    let mesh = t.worker.mesh();
    assert!(mesh.holds_direct_link(s.worker.id()));

    for m in [t, s, x] {
        m.worker.shutdown().await;
    }
}
