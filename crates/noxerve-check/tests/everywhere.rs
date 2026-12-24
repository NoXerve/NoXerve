//! The protocol checks give the same runs on every OS. CI runs the checks
//! on Linux only, and this test on Linux, macOS and Windows: it holds one
//! seed of each simulation bus to a fixed hash of its event log, and one
//! model to a fixed number of states, so that a difference between the OSes
//! fails here instead of going unseen.
//!
//! A change to the hold, the register, the calls or the buses changes these
//! values on every OS at once: then they are replaced by the ones that the
//! failing assertions print.

use noxerve_check::votes_model::VotesModel;
use noxerve_check::{bus, calls};
use stateright::{Checker, Model};

/// The hash of the event log of seed 7 of the bus over the hold and the
/// register.
const BUS: &str = "2bd605fe8432a7dee463cd4b606897cb37da1fbf1eaaa058172631d5de7534b1";

/// The hash of the event log of seed 7 of the bus of calls.
const CALLS: &str = "4e0e3520498f39255daadd1315ea09866f411da119920c1457582df89a20ca1e";

/// The distinct states of the votes model without faults.
const VOTES: usize = 4_273;

#[test]
fn one_seed_gives_the_same_run_on_every_os() {
    let p = bus::Params {
        faults: 5_000_000,
        settle: 3_000_000,
        ..bus::Params::for_seed(7)
    };
    let log = bus::Bus::new(p, 7, true).run().unwrap().log.unwrap();
    let hash = blake3::hash(log.as_bytes()).to_hex();
    assert_eq!(hash.as_str(), BUS, "the bus ran seed 7 differently");

    let log = calls::run(calls::Params::default(), 7).unwrap().log;
    let hash = blake3::hash(log.join("\n").as_bytes()).to_hex();
    assert_eq!(
        hash.as_str(),
        CALLS,
        "the bus of calls ran seed 7 differently"
    );
}

#[test]
fn a_model_has_the_same_states_on_every_os() {
    let c = VotesModel::new(0, 0, 0).checker().spawn_bfs().join();
    assert_eq!(
        c.unique_state_count(),
        VOTES,
        "the votes model has other states"
    );
}
