//! Hello, world: π by Monte Carlo.
//!
//! `hits` counts the points of one chunk that fall inside the quarter
//! circle. It draws them from the chunk's number, so every run of a chunk,
//! on any worker, counts the same. `hello` adds up the chunks as integers
//! and says hello with the estimate. Here its chunks run on the worker
//! that runs `hello`, one after another; calls that spread them over every
//! worker of the group come with typed calls (docs/sdk-next.md).
//!
//! Each function states its law above it. `hits` and `hello` change
//! nothing, so both are `read_only`: the runtime library may run them
//! again, anywhere, and get the same answer.
//!
//! The interface is written from this `impl`: wit/pi.wit is what the
//! attribute writes, with the doc comments below, and the build checks it.

use noxerve::prelude::*;

/// Points drawn in each chunk.
const POINTS: u64 = 1 << 20;

#[noxerve::service]
struct Pi;

/// Hello, world: π by Monte Carlo.
#[noxerve::service]
impl Pi {
    /// How many of a chunk's points fall inside the quarter circle.
    #[read_only]
    pub fn hits(&self, chunk: u64) -> u64 {
        let mut draws = seeded(chunk);
        (0..POINTS)
            .filter(|_| {
                let (x, y) = (draws.u64() >> 33, draws.u64() >> 33);
                x * x + y * y < 1 << 62
            })
            .count() as u64
    }

    /// Hello, world, with π estimated from `chunks` chunks.
    #[read_only]
    pub async fn hello(&self, chunks: u64) -> Result<String> {
        if chunks == 0 {
            bail!("π needs at least one chunk");
        }
        let inside: u64 = (0..chunks).map(|c| self.hits(c)).sum();
        let pi = 4.0 * inside as f64 / (chunks * POINTS) as f64;
        Ok(format!("Hello, world. π ≈ {pi:.5}, from {chunks} chunks."))
    }
}
