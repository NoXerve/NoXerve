//! Load-aware call routing in one group of workers: a hot key, one slow
//! worker, and keys spread evenly, each without and with load (see
//! [`crate::balance`]).
//!
//! Each worker serves one call at a time, with exponential service times of
//! mean one *service time* (ten for the slow worker), a tenth of one per
//! link hop, and Poisson arrivals at half the group's capacity, each at a
//! random worker. Latencies are counted in mean service times.

use crate::Args;
use crate::balance::{Routing, Workload, run as simulate};
use crate::report::{Limit, Report};

/// The mean service time, in the virtual nanoseconds of [`crate::balance`].
const SERVICE_NS: f64 = 1e6;

pub fn run(args: &Args, r: &mut Report) {
    let n = args.workers.max(2);
    let even = Workload {
        workers: n,
        service_ns: vec![SERVICE_NS; n],
        rate: 0.5 * n as f64 * 1e9 / SERVICE_NS,
        calls: args.calls,
        keyed: true,
        hot_share: 0.0,
        seed: args.seed,
    };
    let hot = Workload {
        hot_share: 0.1,
        ..even.clone()
    };
    let mut slow_service = vec![SERVICE_NS; n];
    slow_service[0] = 10.0 * SERVICE_NS;
    let slow = Workload {
        service_ns: slow_service,
        // Half of what the group can serve: n - 1 fast workers and one at a
        // tenth of their speed.
        rate: 0.5 * ((n - 1) as f64 + 0.1) * 1e9 / SERVICE_NS,
        keyed: false,
        ..even.clone()
    };
    // Outcome latencies are in ms of virtual time; one service time is
    // SERVICE_NS.
    let unit = SERVICE_NS / 1e6;
    for (scenario, work) in [
        ("routing: hot key", &hot),
        ("routing: slow worker", &slow),
        ("routing: even keys", &even),
    ] {
        let before = simulate(work, Routing::WithoutLoad);
        let after = simulate(work, Routing::WithLoad);
        for (when, o) in [("without load", &before), ("with load", &after)] {
            r.add(
                scenario,
                format!("busiest worker / mean, {when}"),
                o.busiest,
                "×",
                Limit::Report,
            );
            r.add(
                scenario,
                format!("longest queue, {when}"),
                o.longest_queue as f64,
                "calls",
                Limit::Report,
            );
            r.add(
                scenario,
                format!("p50 latency, {when}"),
                o.p50_ms / unit,
                "service times",
                Limit::Report,
            );
            r.add(
                scenario,
                format!("p99 latency, {when}"),
                o.p99_ms / unit,
                "service times",
                Limit::Report,
            );
        }
        if work.keyed {
            r.add(
                scenario,
                "keyed calls off their first rank, with load",
                after.off_first_rank,
                "",
                Limit::Report,
            );
        }
        // Load must help where one worker is overloaded, and cost little
        // where none is.
        let limit = if work.hot_share > 0.0 || work.service_ns[0] > SERVICE_NS {
            Limit::AtMost(before.p99_ms / unit / 2.0)
        } else {
            Limit::AtMost(before.p99_ms / unit * 1.25)
        };
        r.add(
            scenario,
            "p99 latency with load (limit from without)",
            after.p99_ms / unit,
            "service times",
            limit,
        );
    }
}
