
/// Probe only: the ends of the seeds in `PROBE_SEEDS`, as size:seed pairs.
#[test]
#[ignore = "probe"]
fn probe_untold() {
    let list = std::env::var("PROBE_SEEDS").unwrap_or_default();
    for pair in list.split_whitespace() {
        let (n, seed) = pair.split_once(':').unwrap();
        let (n, seed): (u64, u64) = (n.parse().unwrap(), seed.parse().unwrap());
        let end = ended(seed, n, true, Plant::None).end();
        eprintln!("END n {n} seed {seed}: {end:?}");
    }
}
