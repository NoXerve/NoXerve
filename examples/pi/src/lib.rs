//! Hello, world: π by Monte Carlo, spread over the workers of a group.
//!
//! `hits` counts the points of one chunk that fall inside the quarter
//! circle. It draws them from the chunk's number, so every run of a chunk,
//! on any worker, counts the same, and it logs the chunk it counts.
//! `hello` spreads the chunks over the workers of the group. Each goes to
//! the worker that placement ranks first for its number, the caller
//! included, which counts its own chunks in place. It adds up their counts
//! as integers, and says hello with the estimate, whose digits are the
//! same on one worker or on many.
//!
//! Each function states its law by its receiver. `hits` and `hello` take
//! `&self`, so they read and change nothing, and NoXerve may run them again,
//! anywhere, and get the same answer, and a worker alone in its group runs
//! its chunks itself.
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
    pub fn hits(&self, chunk: u64) -> u64 {
        debug!("chunk {chunk}");
        let mut draws = seeded(chunk);
        (0..POINTS)
            .filter(|_| {
                let (x, y) = (draws.u64() >> 33, draws.u64() >> 33);
                x * x + y * y < 1 << 62
            })
            .count() as u64
    }

    /// Hello, world, with π estimated from `chunks` chunks.
    pub async fn hello(&self, chunks: u64) -> Result<String> {
        if chunks == 0 {
            bail!("π needs at least one chunk");
        }
        let inside: Sum<u64> = (0..chunks).spread(|c| self.hits(c).by_key(c)).all().await?;
        let pi = 4.0 * inside.0 as f64 / (chunks * POINTS) as f64;
        Ok(format!("Hello, world. π ≈ {pi:.5}, from {chunks} chunks."))
    }
}
