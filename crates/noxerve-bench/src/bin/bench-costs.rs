//! Holds every counted cost to what it promises, and writes the tables and
//! graphs of docs/benchmarks.md.
//!
//! ```text
//! # Check the committed counts, tables and graphs
//! cargo run -p noxerve-bench --bin bench-costs
//! # Check new runs of `count_costs` against the committed counts
//! cargo run -p noxerve-bench --bin bench-costs -- --runs runs.json [--runs more.json]
//! # The same for a report of the simulated crashes
//! cargo run -p noxerve-bench --bin bench-costs -- --runs scale.json
//! # Take them as the new counts, and write the tables and graphs
//! cargo run -p noxerve-bench --bin bench-costs -- --runs runs.json --write
//! # Judge the growths of the instructions that a benchmark run counted
//! cargo run -p noxerve-bench --bin bench-costs -- --instructions bench-baseline.json
//! ```
//!
//! A committed value that the runs given did not measure is kept as stale:
//! the tables and graphs show it so, and no promise is judged on it.
//!
//! Exits with status 1 if a cost breaks a promise that it is not known to
//! break, if a known excess is gone, if a new count differs from the
//! committed one by more than its tolerance, or if a table or graph is not
//! what the committed counts say.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use noxerve_bench::compare::{Counts as Instructions, read_baseline};
use noxerve_bench::counts::{BySeed, Counts, by_seed, seeds_of};
use noxerve_bench::docs::{filled, graphs, judge, tables};
use noxerve_bench::drift::{drift, missing, seed_counts, tolerance};
use noxerve_bench::{crashes, instructions};

const COUNTS: &str = "crates/noxerve-bench/counts.json";
const BASELINE: &str = "crates/noxerve-bench/baseline.json";
const DOCUMENT: &str = "docs/benchmarks.md";
const GRAPHS: &str = "imgs/growth";

fn main() {
    let (mut runs, mut write, mut markdown) = (Vec::new(), false, None);
    let mut counted = PathBuf::from(BASELINE);
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || match args.next() {
            Some(v) => PathBuf::from(v),
            None => fail(&format!("{flag} needs a value")),
        };
        match flag.as_str() {
            "--runs" => runs.push(value()),
            "--instructions" => counted = value(),
            "--markdown" => markdown = Some(value()),
            "--write" => write = true,
            other => fail(&format!("unknown argument {other}")),
        }
    }
    let faults = check(&runs, &counted, write, markdown.as_deref()).unwrap_or_else(|e| fail(&e));
    for fault in &faults {
        eprintln!("{fault}");
    }
    if !faults.is_empty() {
        eprintln!(
            "{} of the counted costs or their tables are wrong",
            faults.len()
        );
        std::process::exit(1);
    }
}

/// What is wrong.
fn check(
    runs: &[PathBuf],
    counted: &Path,
    write: bool,
    markdown: Option<&Path>,
) -> Result<Vec<String>, String> {
    let mut faults = Vec::new();
    let mut counts = match std::fs::read_to_string(COUNTS) {
        Ok(text) => Counts::read(&text)?,
        Err(e) if write => {
            eprintln!("{COUNTS}: {e}: a new one");
            Counts::default()
        }
        Err(e) => return Err(format!("{COUNTS}: {e}")),
    };
    let instructions = baseline(Path::new(BASELINE))?;
    let committed = with_instructions(counts.clone(), &instructions);

    let mut seeds = BySeed::new();
    if !runs.is_empty() {
        let (new, of_seeds) = counted_in(runs)?;
        seeds = of_seeds;
        // A part of the count that did not run at a size that the runs
        // counted, as when the matrix of CI leaves one out.
        let sizes = seeds.keys().filter(|(cost, ..)| !crashes::counts(cost));
        let sizes: std::collections::BTreeSet<u64> = sizes.map(|&(_, _, n)| n).collect();
        faults.extend(missing(&counts, &new, &sizes));
        if !write {
            faults.extend(drift(&counts, &new, &seeds));
            faults.extend(seed_counts(&counts, &new));
        }
        // What these runs did not measure is stale from now on, and judged
        // no more.
        counts.renew(new);
    }
    let counted = baseline(counted)?;
    let now = with_instructions(counts.clone(), &counted);
    let judged = judge(&now, tolerance);
    // A promise that breaks shows the seeds that its medians are of.
    faults.extend(judged.iter().filter_map(|j| {
        let fault = j.fault()?;
        let seeds = seeds_of(&seeds, &j.declared.cost, &j.declared.metric);
        Some(match seeds.is_empty() {
            true => fault,
            false => format!("{fault}; by seed {seeds}"),
        })
    }));
    let tables_now = tables(&now, &judged, &counted);
    let summary: String = ([
        "operations",
        "operation-kinds",
        "idle",
        "idle-kinds",
        "growths",
        "limits",
        "excesses",
    ]
    .iter())
    .map(|name| format!("{}\n", tables_now[name]))
    .collect();
    print!("{summary}");
    if let Some(path) = markdown {
        let wrong: String = faults.iter().map(|f| format!("- {f}\n")).collect();
        let text = format!("### What each operation costs\n\n{wrong}\n{summary}");
        std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }

    let document = read(Path::new(DOCUMENT))?;
    if write {
        save(COUNTS, &counts.json())?;
        save(DOCUMENT, &filled(&document, &tables_now)?)?;
        let drawn = graphs(&judged);
        for old in drawings()?.keys().filter(|f| !drawn.contains_key(*f)) {
            let path = Path::new(GRAPHS).join(old);
            std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        for (file, svg) in drawn {
            save(&format!("{GRAPHS}/{file}"), &svg)?;
        }
        return Ok(faults);
    }
    let judged = judge(&committed, tolerance);
    if filled(&document, &tables(&committed, &judged, &instructions))? != document {
        faults.push(format!(
            "{DOCUMENT}: its tables are not what the counts say: run `bench-costs --write`"
        ));
    }
    if graphs(&judged) != drawings()? {
        faults.push(format!(
            "{GRAPHS}: not what the counts say: run `bench-costs --write`"
        ));
    }
    Ok(faults)
}

/// The counts in files of runs, and in reports of `noxerve-sim`, each the
/// median of its seeds, and the value of each seed.
fn counted_in(files: &[PathBuf]) -> Result<(Counts, BySeed), String> {
    let texts: Vec<String> = files.iter().map(|p| read(p)).collect::<Result<_, _>>()?;
    let (reports, runs): (Vec<String>, Vec<String>) =
        texts.into_iter().partition(|t| t.contains("\"checks\""));
    let (mut counts, mut seeds) = match runs.is_empty() {
        true => (Counts::default(), BySeed::new()),
        false => (Counts::of_runs(&runs)?, by_seed(&runs)?),
    };
    if !reports.is_empty() {
        let (crashes, of_crashes) = crashes::of_reports(&reports)?;
        counts.update(crashes);
        seeds.extend(of_crashes);
    }
    Ok((counts, seeds))
}

fn with_instructions(mut counts: Counts, counted: &Instructions) -> Counts {
    instructions::add(&mut counts, counted);
    counts
}

fn baseline(path: &Path) -> Result<Instructions, String> {
    read_baseline(&read(path)?)
}

/// The graphs there are, by file name.
fn drawings() -> Result<BTreeMap<String, String>, String> {
    let Ok(files) = std::fs::read_dir(GRAPHS) else {
        return Ok(BTreeMap::new());
    };
    let mut found = BTreeMap::new();
    for file in files {
        let file = file.map_err(|e| e.to_string())?;
        let name = file.file_name().to_string_lossy().into_owned();
        found.insert(name, read(&file.path())?);
    }
    Ok(found)
}

/// A file's text, with the line ends of every system as one.
fn read(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(text.replace("\r\n", "\n"))
}

fn save(path: &str, text: &str) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{path}: {e}");
    if let Some(dir) = Path::new(path).parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    std::fs::write(path, text).map_err(failed)
}

fn fail(message: &str) -> ! {
    eprintln!("bench-costs: {message}");
    std::process::exit(2);
}
