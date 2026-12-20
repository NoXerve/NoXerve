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
const BUS: &str = "dc6147968d2659f1018ee5869c472bd68af3621954b4f7439493bcaa0c2bd2b4";

/// The hash of the event log of seed 7 of the bus of calls.
const CALLS: &str = "e71a899eb63975c807ab154f3e41eda03ccfec6a75945eb9c6a5f32ca972f2ee";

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
