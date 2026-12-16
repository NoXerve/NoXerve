//! # 4. Unique ids
//!
//! **Problem.** Every worker hands out ids (for orders, uploads, events)
//! and no two may ever be equal, across crashes and restarts, with or
//! without the worker's disk.
//!
//! **Property.** Uniqueness: no id is handed out twice, by one worker or by
//! two.
//!
//! **Solution.** Two of them.
//!
//! - [`LocalIds`], with no coordination at all: an id is the worker's id,
//!   a number that names this start of the worker, and a counter. The
//!   worker id is unique to the worker's peer key; the start number is one
//!   more than the last one in the data directory, or drawn at random
//!   without one; the counter is in memory.
//! - [`BlockIds`], dense and short: a worker takes a block of numbers from
//!   a `register` by compare-and-set, and hands them out one by one. It
//!   asks a majority once per block, never per id.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use noxerve_runtime::{Failure, FailureKind, Store, Swap, Value, Worker, WorkerBuilder, WorkerId};

use crate::values::int_of;

/// The register the blocks are taken from.
pub const BLOCKS: &str = "blocks";

/// Declares the register.
pub fn declare(b: WorkerBuilder) -> WorkerBuilder {
    b.register(BLOCKS)
}

/// An id made without coordination.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id {
    /// The worker that made it.
    pub worker: WorkerId,
    /// The start of the worker that made it.
    pub start: u64,
    /// Its number within that start.
    pub n: u64,
}

/// Ids made by one start of one worker, with no messages.
pub struct LocalIds {
    worker: WorkerId,
    start: u64,
    next: AtomicU64,
}

impl LocalIds {
    /// Ids of `worker`'s current start. With `data`, its data directory,
    /// the start is numbered there; without, it is drawn at random.
    pub fn new(worker: &Worker, data: Option<&Path>) -> std::io::Result<LocalIds> {
        let start = match data {
            Some(dir) => next_start(dir)?,
            None => random(),
        };
        Ok(LocalIds {
            worker: worker.id(),
            start,
            next: AtomicU64::new(0),
        })
    }

    /// A new id.
    pub fn next(&self) -> Id {
        Id {
            worker: self.worker,
            start: self.start,
            n: self.next.fetch_add(1, Ordering::Relaxed),
        }
    }
}

/// Numbers this start in `dir`: one more than the last, stored before it
/// is used.
fn next_start(dir: &Path) -> std::io::Result<u64> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("ids-start");
    let last = match std::fs::read_to_string(&path) {
        Ok(t) => t.trim().parse().map_err(std::io::Error::other)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    let tmp = dir.join("ids-start.tmp");
    std::fs::write(&tmp, format!("{}\n", last + 1))?;
    std::fs::File::open(&tmp)?.sync_all()?;
    std::fs::rename(&tmp, &path)?;
    Ok(last + 1)
}

fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(std::process::id().into());
    h.finish()
}

/// Dense ids from blocks taken from a register.
pub struct BlockIds {
    blocks: Store,
    size: u64,
    block: Mutex<std::ops::Range<u64>>,
}

impl BlockIds {
    /// Ids from blocks of `size` on `worker`.
    pub fn new(worker: &Worker, size: u64) -> Result<BlockIds, Failure> {
        Ok(BlockIds {
            blocks: worker.register(BLOCKS)?,
            size,
            block: Mutex::new(0..0),
        })
    }

    /// A new id: from the block this worker holds, or a new block.
    pub async fn next(&self) -> Result<u64, Failure> {
        if let Some(id) = self.block.lock().expect("block lock").next() {
            return Ok(id);
        }
        let mut current = int_of(self.blocks.get(b"next").await?)?;
        let first = loop {
            let first = current.unwrap_or(0);
            let next = Value::Int(first + self.size as i64);
            let expected = current.map(Value::Int);
            match self
                .blocks
                .compare_and_set(b"next", expected.as_ref(), Some(&next), vec![])
                .await
            {
                Ok(Swap::Done) => break first as u64,
                Ok(Swap::Found(found)) => current = int_of(found)?,
                // Another worker's swap came at the same time, and this one
                // may or may not have taken effect: the block is given up,
                // which wastes ids but never repeats one.
                Err(f) if f.kind == FailureKind::Failed => {
                    current = int_of(self.blocks.get(b"next").await?)?;
                }
                Err(f) => return Err(f),
            }
        };
        let mut block = self.block.lock().expect("block lock");
        *block = first + 1..first + self.size;
        Ok(first)
    }
}
