//! Classic distributed-systems challenges, each solved with the NoXerve
//! runtime library only, and tested under crashes, partitions and lost
//! links (see `tests/`).
//!
//! Every module states one problem and the property its solution keeps,
//! then solves it with the workers of one service in one process. The
//! harness ([`net`], [`cluster`], [`history`]) is shared by the tests: it
//! puts the workers on a network whose faults the test decides, and checks
//! histories for linearizability.

#![forbid(unsafe_code)]

#[cfg(unix)]
pub mod cluster;
pub mod history;
#[cfg(unix)]
pub mod net;

pub mod aggregate;
pub mod barrier;
pub mod cache;
pub mod config;
pub mod counter;
pub mod election;
pub mod feed;
pub mod ids;
pub mod jobs;
pub mod kv;
pub mod lock;
pub mod ratelimit;
pub mod saga;
pub mod sessions;
pub mod values;
