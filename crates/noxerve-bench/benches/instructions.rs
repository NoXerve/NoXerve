//! Instruction counts of NoXerve's hot paths, under Valgrind's Callgrind
//! (Gungraun). A count does not change from run to run on the same build,
//! so CI holds it to the committed baseline with a small threshold, which
//! timings on shared runners could not support.
//!
//! ```text
//! cargo bench -p noxerve-bench --features instructions --bench instructions -- --save-summary=json
//! cargo run -p noxerve-bench --bin bench-compare
//! ```
//!
//! Needs Linux, Valgrind, and `gungraun-runner` of the same version as the
//! `gungraun` dependency. Setups are not counted, only the operation.

#![allow(
    missing_docs,
    reason = "Gungraun's macros generate undocumented modules"
)]

use gungraun::prelude::*;
use noxerve_bench::{datatype, frame, map, placement, reconcile, register};
use std::hint::black_box;

#[library_benchmark]
#[bench::n_3(args = (3), setup = placement::view)]
#[bench::n_100(args = (100), setup = placement::view)]
#[bench::n_1000(args = (1000), setup = placement::view)]
#[bench::n_3000(args = (3000), setup = placement::view)]
#[bench::n_10000(args = (10000), setup = placement::view)]
fn place_3(input: (noxerve_placement::GroupSalt, noxerve_placement::View)) -> Vec<u64> {
    black_box(placement::place_3(black_box(&input)))
}

#[library_benchmark]
#[bench::n_1000(args = (1000), setup = placement::view)]
fn rank_all(input: (noxerve_placement::GroupSalt, noxerve_placement::View)) -> Vec<u64> {
    black_box(placement::rank_all(black_box(&input)))
}

#[library_benchmark]
#[bench::n_1000(args = (1000), setup = placement::profiles)]
fn place_on_3(
    input: (
        noxerve_placement::GroupSalt,
        Vec<(u64, noxerve_placement::Profile)>,
        noxerve_placement::Needs,
    ),
) -> Vec<u64> {
    black_box(placement::place_on_3(black_box(&input)))
}

#[library_benchmark]
#[bench::n_1000(args = (1000), setup = placement::loaded_ranking)]
fn bounded_loads(input: (Vec<u64>, Vec<u64>)) -> Option<u64> {
    black_box(placement::bounded_choice(black_box(&input)))
}

type Loaded = (
    noxerve_placement::GroupSalt,
    noxerve_placement::View,
    noxerve_placement::balance::Loads,
);

#[library_benchmark]
#[bench::n_3(args = (3), setup = placement::loaded)]
#[bench::n_100(args = (100), setup = placement::loaded)]
#[bench::n_1000(args = (1000), setup = placement::loaded)]
#[bench::n_3000(args = (3000), setup = placement::loaded)]
fn keyed_call(input: Loaded) -> Vec<u64> {
    let chosen = black_box(placement::keyed_call(black_box(&input)));
    // Only the call is counted, not freeing what it read.
    std::mem::forget(input);
    chosen
}

#[library_benchmark]
#[bench::n_3(args = (3), setup = placement::loaded)]
#[bench::n_100(args = (100), setup = placement::loaded)]
#[bench::n_1000(args = (1000), setup = placement::loaded)]
#[bench::n_3000(args = (3000), setup = placement::loaded)]
fn any_call(input: Loaded) -> Option<u64> {
    let chosen = black_box(placement::any_call(black_box(&input)));
    // Only the call is counted, not freeing what it read.
    std::mem::forget(input);
    chosen
}

#[library_benchmark]
#[bench::n_1000(args = (1000), setup = placement::plan)]
fn fanout_tree(plan: noxerve_placement::fanout::FanoutPlan) -> usize {
    black_box(placement::tree(black_box(&plan)).depth())
}

library_benchmark_group!(
    name = placement_group,
    benchmarks = [
        place_3,
        rank_all,
        place_on_3,
        bounded_loads,
        keyed_call,
        any_call,
        fanout_tree
    ]
);

#[library_benchmark]
#[bench::record(setup = datatype::value)]
fn datatype_encode(value: noxerve_datatype::Value) -> usize {
    black_box(datatype::encode(black_box(&value)).data.len())
}

#[library_benchmark]
#[bench::record(setup = datatype::payload)]
fn datatype_decode(payload: noxerve_datatype::Payload<u32>) -> noxerve_datatype::Value {
    black_box(datatype::decode(black_box(&payload)))
}

library_benchmark_group!(
    name = datatype_group,
    benchmarks = [datatype_encode, datatype_decode]
);

#[library_benchmark]
#[bench::entries_10000(args = (10000), setup = map::with_delta)]
fn map_merge(
    mut input: (
        noxerve_replication::map::Map,
        noxerve_replication::map::Delta,
    ),
) -> usize {
    black_box(map::merge(black_box(&mut input)).len())
}

#[library_benchmark]
#[bench::entries_10000(args = (10000), setup = map::diverged)]
fn map_delta(input: (noxerve_replication::map::Map, noxerve_replication::map::Map)) -> usize {
    black_box(map::delta(black_box(&input)).len())
}

#[library_benchmark]
#[bench::entries_10000(args = (10000), setup = map::diverged)]
fn map_delta_since(input: (noxerve_replication::map::Map, noxerve_replication::map::Map)) -> usize {
    black_box(map::delta_since(black_box(&input)).len())
}

library_benchmark_group!(
    name = map_group,
    benchmarks = [map_merge, map_delta, map_delta_since]
);

// The content is not dropped: that would count with the operation.

#[library_benchmark]
#[bench::entries_1000(args = (1000), setup = reconcile::content)]
#[bench::entries_100000(args = (100000), setup = reconcile::content)]
fn reconcile_write(mut input: reconcile::Input) -> bool {
    let wrote = black_box(reconcile::write(black_box(&mut input)));
    std::mem::forget(input);
    wrote
}

#[library_benchmark]
#[bench::entries_1000(args = (1000), setup = reconcile::content)]
#[bench::entries_100000(args = (100000), setup = reconcile::content)]
fn reconcile_digest(input: reconcile::Input) -> u64 {
    let digest = black_box(reconcile::digest(black_box(&input)));
    std::mem::forget(input);
    digest.count
}

#[library_benchmark]
#[bench::entries_1000(args = (1000), setup = reconcile::content)]
#[bench::entries_100000(args = (100000), setup = reconcile::content)]
fn reconcile_cut(input: reconcile::Input) -> usize {
    let parts = black_box(reconcile::cut(black_box(&input)));
    std::mem::forget(input);
    parts
}

library_benchmark_group!(
    name = reconcile_group,
    benchmarks = [reconcile_write, reconcile_digest, reconcile_cut]
);

#[library_benchmark]
#[bench::three_replicas(setup = register::cluster)]
fn register_write(mut cluster: register::Cluster) -> bool {
    black_box(matches!(
        register::write(black_box(&mut cluster)),
        noxerve_replication::register::Outcome::Written { .. }
    ))
}

#[library_benchmark]
#[bench::three_replicas(setup = register::cluster)]
fn register_read(mut cluster: register::Cluster) -> bool {
    black_box(matches!(
        register::read(black_box(&mut cluster)),
        noxerve_replication::register::Outcome::Read { .. }
    ))
}

#[library_benchmark]
#[bench::three_replicas(setup = register::cluster)]
fn register_compare_and_set(mut cluster: register::Cluster) -> bool {
    black_box(matches!(
        register::compare_and_set(black_box(&mut cluster)),
        noxerve_replication::register::Outcome::Swapped { .. }
    ))
}

library_benchmark_group!(
    name = register_group,
    benchmarks = [register_write, register_read, register_compare_and_set]
);

fn encoded(frame: noxerve_runtime::wire::Frame) -> Vec<u8> {
    frame::encode(&frame)
}

fn call_bytes() -> Vec<u8> {
    encoded(frame::call())
}

fn reply_bytes() -> Vec<u8> {
    encoded(frame::reply())
}

#[library_benchmark]
#[bench::call(setup = frame::call)]
#[bench::reply(setup = frame::reply)]
fn frame_encode(f: noxerve_runtime::wire::Frame) -> usize {
    black_box(frame::encode(black_box(&f)).len())
}

#[library_benchmark]
#[bench::call(setup = call_bytes)]
#[bench::reply(setup = reply_bytes)]
fn frame_decode(bytes: Vec<u8>) -> noxerve_runtime::wire::Frame {
    black_box(frame::decode(black_box(&bytes)))
}

library_benchmark_group!(
    name = frame_group,
    benchmarks = [frame_encode, frame_decode]
);

main!(
    library_benchmark_groups = placement_group,
    datatype_group,
    map_group,
    reconcile_group,
    register_group,
    frame_group
);
