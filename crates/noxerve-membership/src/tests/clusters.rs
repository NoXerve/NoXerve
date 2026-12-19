//! Tests of probes over several clusters, and of the bounds that grow with
//! the group.

use super::*;

fn in_cluster(id: WorkerId, cluster: &str) -> Update {
    Update {
        meta: [(CLUSTER_KEY.to_string(), cluster.to_string())].into(),
        ..alive(id, 0)
    }
}

/// Member 1 in cluster "a", with members 2 to 7 in clusters a, a, b, b, c, c.
fn three_clusters() -> Membership {
    let mut m = Membership::new(
        1,
        "test://1",
        [(CLUSTER_KEY.to_string(), "a".to_string())].into(),
        Config::default(),
        test_draws(1, 7),
    );
    m.join([]);
    let all = (2..=7)
        .map(|id| in_cluster(id, ["a", "b", "c"][(id as usize - 2) / 2]))
        .collect();
    m.receive(2, gossip(0, all));
    m
}

#[test]
fn probes_stay_mostly_inside_the_cluster() {
    let mut m = three_clusters();
    let mut local = 0;
    let mut remote = 0;
    drive(&mut m, 2_000, |round, o| match o.message {
        Message::Ping { seq, target, .. } => {
            if target <= 3 {
                local += 1;
            } else {
                remote += 1;
            }
            vec![(target, ack(round, seq))]
        }
        _ => vec![],
    });
    let share = remote as f64 / (local + remote) as f64;
    assert!(
        (0.24..=0.26).contains(&share),
        "{local} local, {remote} remote"
    );
}

#[test]
fn helpers_come_from_the_target_cluster_and_from_mine() {
    let mut m = three_clusters();
    let mut groups: BTreeMap<u64, (WorkerId, Vec<WorkerId>)> = BTreeMap::new();
    drive(&mut m, 30, |round, o| match &o.message {
        // Member 4, in cluster b, never answers.
        Message::Ping { target: 4, .. } => vec![],
        Message::Ping { seq, target, .. } => vec![(*target, ack(round, *seq))],
        Message::PingReq { target, seq, .. } => {
            let helper = o.to.expect("helper");
            groups
                .entry(*seq)
                .or_insert((*target, vec![]))
                .1
                .push(helper);
            vec![(helper, nack(round, *seq))]
        }
        _ => vec![],
    });
    let (target, helpers) = groups.values().next().expect("an indirect probe");
    assert_eq!(*target, 4);
    assert_eq!(helpers.len(), 3);
    // Cluster b has one other member, 5; the controls come from this
    // member's cluster a (2 and 3).
    assert!(helpers.contains(&5), "{helpers:?}");
    assert!(helpers.contains(&2) && helpers.contains(&3), "{helpers:?}");
}

#[test]
fn rounds_are_learned_per_cluster() {
    let mut m = three_clusters();
    // Acks from cluster a come within the round; from clusters b and c two
    // rounds later.
    let mut pending: Vec<(u64, WorkerId, u64)> = Vec::new();
    for _ in 0..400 {
        let out = m.tick();
        let round = m.round();
        for (_, from, seq) in pending.extract_if(.., |(due, _, _)| *due <= round) {
            m.receive(from, ack(round, seq));
        }
        for o in out.messages {
            match o.message {
                Message::Ping { seq, target, .. } if target <= 3 => {
                    m.receive(target, ack(round, seq));
                }
                Message::Ping { seq, target, .. } => pending.push((round + 2, target, seq)),
                // The helpers relay the ack in time.
                Message::PingReq { seq, .. } => {
                    m.receive(o.to.expect("helper"), ack(round, seq));
                }
                _ => {}
            }
        }
    }
    let health = m.local_health();
    assert_eq!(m.probe_rounds_for(Some("a")), 1 + health);
    let far = m.probe_rounds_for(Some("b")) - health;
    assert!(far >= 2 && far <= m.config().max_probe_rounds, "{far}");
    assert_eq!(m.probe_rounds_for(Some("elsewhere")), 1 + health);
}

#[test]
fn bounds_grow_with_log_n() {
    let c = Config::default();
    assert_eq!(c.suspicion_rounds(5), 4);
    assert_eq!(c.suspicion_rounds(1000), 12);
    assert_eq!(c.suspicion_rounds_after(1000, 0), 72);
    assert_eq!(c.retransmit_limit(50), 8);
    assert_eq!(c.retransmit_limit(1000), 16);
    assert_eq!(c.sync_rounds_for(10), 30);
    assert_eq!(c.sync_rounds_for(1000), 150);
    // With this member, a majority of a small view.
    let small: Vec<usize> = (2..=9).map(|n| c.witnesses_in(n)).collect();
    assert_eq!(small, [0, 1, 2, 2, 3, 3, 3, 3]);
    assert_eq!(c.witnesses_in(1000), 3);
    assert_eq!(c.confirmations_in(2), 1);
}
