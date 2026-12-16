//! The memory region two worker processes share: two single-producer,
//! single-consumer rings of length-prefixed frames, one per direction.
//!
//! This is the only module of the crate with `unsafe` code: mapping and
//! unmapping the region, viewing its control words as atomics, and copying
//! bytes in and out of it. Each `unsafe` block states why it is sound.
//!
//! # Layout
//!
//! | Offset | Content |
//! |---|---|
//! | 0 | magic `NXSHM\0\0\x01`, then the two ring capacities (`u32`, native byte order) |
//! | 128 · (1 + 3r) | ring r: `head`, the consumer's position |
//! | 128 · (2 + 3r) | ring r: `tail`, the producer's position |
//! | 128 · (3 + 3r) | ring r: `consumer_waiting`, then `producer_waiting` |
//! | 4096 | ring 0's bytes, then ring 1's bytes |
//!
//! Ring 0 carries frames from the accepting side to the connecting side,
//! ring 1 the other way. Each control word is an `AtomicU32` on its own
//! 128-byte line, so the producer and the consumer never write to the same
//! cache line. `head` and `tail` count bytes and wrap around at 2³²; a
//! ring's capacity is a power of two, so `position & (capacity - 1)` is
//! the byte offset in the ring.
//!
//! A frame in a ring is its length (`u32`, native byte order; both sides
//! are on the same node) followed by its bytes. Both may wrap around the
//! end of the ring. The producer writes a frame into the free bytes after
//! `tail` and then advances `tail` (release); the consumer reads `tail`
//! (acquire), copies the frame out and advances `head` (release). So each
//! byte belongs to exactly one side at a time.
//!
//! # Trust
//!
//! The peer is authenticated and runs this same code, but the region's
//! contents still cannot break this process's memory safety: every offset
//! is masked with the capacity this side validated when it mapped the
//! region, every value read from the region is read once into a local and
//! checked before use, and a broken invariant (more bytes in the ring than
//! it holds, a length past `tail`) is reported as a corrupted ring, never
//! followed.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::os::fd::AsFd;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering, fence};

use bytes::Bytes;
use rustix::mm::{MapFlags, ProtFlags};

const MAGIC: [u8; 8] = *b"NXSHM\0\0\x01";
/// One cache line on every target we run on (Apple silicon has 128 bytes).
const LINE: usize = 128;
/// The header and the control words; the rings start here.
const CONTROL_SIZE: usize = 4096;
/// The length in front of each frame.
pub(crate) const FRAME_HEADER: usize = 4;
/// The smallest ring capacity.
pub(crate) const MIN_RING: usize = 4096;
/// The largest ring capacity.
pub(crate) const MAX_RING: usize = 1 << 30;

/// Whether `capacity` is a ring capacity both sides accept.
pub(crate) fn valid_capacity(capacity: usize) -> bool {
    capacity.is_power_of_two() && (MIN_RING..=MAX_RING).contains(&capacity)
}

/// The size of a region with rings of these capacities.
pub(crate) fn region_len(capacities: [u32; 2]) -> usize {
    CONTROL_SIZE + capacities[0] as usize + capacities[1] as usize
}

fn corrupted() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the shared ring is corrupted")
}

/// A mapping of the region into this process. Unmapped on drop.
struct Mapping {
    base: NonNull<u8>,
    len: usize,
    capacities: [u32; 2],
}

// SAFETY: `Mapping` is a pointer to memory mapped for the whole process, so
// any thread may use it. Mutation goes through `Producer` and `Consumer`,
// which take `&mut self` for every write: at most one thread at a time
// produces into a ring and at most one consumes from it. Everything both
// of them touch is an atomic control word.
unsafe impl Send for Mapping {}
// SAFETY: as above; shared references only reach atomics and the bytes the
// ring protocol hands to the one side holding `&mut Producer` or
// `&mut Consumer`.
unsafe impl Sync for Mapping {}

impl Mapping {
    /// Maps `len` bytes of `fd` shared, readable and writable.
    ///
    /// The caller has checked that the file is at least `len` bytes long and
    /// cannot shrink while mapped (see `os::check_file`), so no access in
    /// range can fault.
    fn map(fd: impl AsFd, capacities: [u32; 2]) -> io::Result<Mapping> {
        let len = region_len(capacities);
        // SAFETY: a null address lets the kernel choose a fresh range, so
        // the mapping aliases no Rust object. The result is a valid mapping
        // of `len` bytes or an error.
        let base = unsafe {
            rustix::mm::mmap(
                ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                fd,
                0,
            )?
        };
        let base = NonNull::new(base.cast::<u8>()).ok_or_else(corrupted)?;
        Ok(Mapping {
            base,
            len,
            capacities,
        })
    }

    /// The atomic control word at `offset`.
    fn word(&self, offset: usize) -> &AtomicU32 {
        debug_assert!(offset.is_multiple_of(LINE) || offset % LINE == 4);
        debug_assert!(offset + 4 <= CONTROL_SIZE);
        // SAFETY: `offset` is one of the fixed, 4-aligned offsets below
        // `CONTROL_SIZE`, inside the mapping, which is page-aligned and lives
        // as long as `&self`. `AtomicU32` has the size and alignment of
        // `u32`, and both processes only ever access these words atomically.
        // Lock-free atomics on shared memory synchronize between processes
        // as they do between threads.
        unsafe { &*self.base.as_ptr().add(offset).cast::<AtomicU32>() }
    }

    /// The first byte of ring `ring`.
    fn ring_base(&self, ring: usize) -> *mut u8 {
        let offset = CONTROL_SIZE
            + if ring == 0 {
                0
            } else {
                self.capacities[0] as usize
            };
        // SAFETY: the offset is inside the mapping (`region_len`).
        unsafe { self.base.as_ptr().add(offset) }
    }

    fn write_header(&mut self) {
        let mut header = [0u8; 16];
        header[..8].copy_from_slice(&MAGIC);
        header[8..12].copy_from_slice(&self.capacities[0].to_ne_bytes());
        header[12..].copy_from_slice(&self.capacities[1].to_ne_bytes());
        // SAFETY: 16 bytes at the start of the mapping, which the peer does
        // not see yet: the region is written before its descriptor is sent.
        unsafe { ptr::copy_nonoverlapping(header.as_ptr(), self.base.as_ptr(), 16) };
    }

    fn header_matches(&self) -> bool {
        let mut header = [0u8; 16];
        // SAFETY: 16 bytes at the start of the mapping. The creator wrote
        // them before sending the descriptor and never writes them again.
        unsafe { ptr::copy_nonoverlapping(self.base.as_ptr(), header.as_mut_ptr(), 16) };
        header[..8] == MAGIC
            && header[8..12] == self.capacities[0].to_ne_bytes()
            && header[12..] == self.capacities[1].to_ne_bytes()
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `base` and `len` are exactly what `mmap` returned, and no
        // reference into the mapping outlives `self`: every reference handed
        // out borrows `self`.
        let _ = unsafe { rustix::mm::munmap(self.base.as_ptr().cast::<c_void>(), self.len) };
    }
}

/// Maps a freshly created, zeroed file of `region_len(capacities)` bytes,
/// writes the header, and returns the accepting side's handles: the
/// producer of ring 0 and the consumer of ring 1.
pub(crate) fn create(fd: impl AsFd, capacities: [u32; 2]) -> io::Result<(Producer, Consumer)> {
    let mut mapping = Mapping::map(fd, capacities)?;
    mapping.write_header();
    Ok(split(mapping, 0))
}

/// Maps a region the accepting side created and returns the connecting
/// side's handles: the producer of ring 1 and the consumer of ring 0.
pub(crate) fn open(fd: impl AsFd, capacities: [u32; 2]) -> io::Result<(Producer, Consumer)> {
    let mapping = Mapping::map(fd, capacities)?;
    if !mapping.header_matches() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the shared memory region has a bad header",
        ));
    }
    Ok(split(mapping, 1))
}

/// The handles of the side that produces into ring `tx`.
fn split(mapping: Mapping, tx: usize) -> (Producer, Consumer) {
    let mapping = Arc::new(mapping);
    (
        Producer(Ring::new(mapping.clone(), tx)),
        Consumer(Ring::new(mapping, 1 - tx)),
    )
}

struct Ring {
    mapping: Arc<Mapping>,
    data: *mut u8,
    capacity: u32,
    head: usize,
    tail: usize,
    consumer_waiting: usize,
    producer_waiting: usize,
}

// SAFETY: `data` points into `mapping`, which is `Send` and `Sync` and which
// the `Arc` keeps alive.
unsafe impl Send for Ring {}
// SAFETY: as above.
unsafe impl Sync for Ring {}

impl Ring {
    fn new(mapping: Arc<Mapping>, ring: usize) -> Self {
        let control = LINE * (1 + 3 * ring);
        Ring {
            data: mapping.ring_base(ring),
            capacity: mapping.capacities[ring],
            head: control,
            tail: control + LINE,
            consumer_waiting: control + 2 * LINE,
            producer_waiting: control + 2 * LINE + 4,
            mapping,
        }
    }

    fn head(&self) -> &AtomicU32 {
        self.mapping.word(self.head)
    }

    fn tail(&self) -> &AtomicU32 {
        self.mapping.word(self.tail)
    }

    /// The bytes in the ring, checked against its capacity.
    fn used(&self, head: u32, tail: u32) -> io::Result<usize> {
        let used = tail.wrapping_sub(head);
        if used > self.capacity {
            return Err(corrupted());
        }
        Ok(used as usize)
    }

    /// Copies `src` into the ring at position `at`, wrapping at the end.
    ///
    /// # Safety
    ///
    /// The `src.len()` bytes from `at` must belong to the producer: free
    /// bytes after `tail`, which the consumer does not read until `tail`
    /// moves past them.
    unsafe fn write_at(&self, at: u32, src: &[u8]) {
        let capacity = self.capacity as usize;
        assert!(src.len() <= capacity);
        let start = at as usize & (capacity - 1);
        let first = src.len().min(capacity - start);
        // SAFETY: `start + first <= capacity` and `src.len() - first <=
        // capacity`, so both copies stay inside the ring; `src` is local
        // memory, so it does not overlap the ring. The caller guarantees
        // that no one else accesses these bytes meanwhile.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), self.data.add(start), first);
            ptr::copy_nonoverlapping(src.as_ptr().add(first), self.data, src.len() - first);
        }
    }

    /// Copies `len` bytes from the ring at position `at` to `dst`, wrapping
    /// at the end.
    ///
    /// # Safety
    ///
    /// `dst` must be valid for `len` bytes of writes, and the `len` bytes
    /// from `at` must belong to the consumer: bytes before `tail`, which the
    /// producer does not overwrite until `head` moves past them.
    unsafe fn read_at(&self, at: u32, dst: *mut u8, len: usize) {
        let capacity = self.capacity as usize;
        assert!(len <= capacity);
        let start = at as usize & (capacity - 1);
        let first = len.min(capacity - start);
        // SAFETY: both copies stay inside the ring (as in `write_at`) and
        // inside `dst`; `dst` is local memory, so it does not overlap the
        // ring.
        unsafe {
            ptr::copy_nonoverlapping(self.data.add(start), dst, first);
            ptr::copy_nonoverlapping(self.data, dst.add(first), len - first);
        }
    }
}

/// Writes frames into one ring. One per ring, in the producing process.
pub(crate) struct Producer(Ring);

impl Producer {
    /// The ring's capacity in bytes.
    pub(crate) fn capacity(&self) -> usize {
        self.0.capacity as usize
    }

    /// Whether a frame of `len` bytes fits in the ring now.
    pub(crate) fn has_room(&self, len: usize) -> io::Result<bool> {
        let ring = &self.0;
        let tail = ring.tail().load(Ordering::Relaxed);
        let head = ring.head().load(Ordering::Acquire);
        let used = ring.used(head, tail)?;
        Ok(FRAME_HEADER + len <= ring.capacity as usize - used)
    }

    /// Writes `frame` into the ring, or returns `false` if it does not fit
    /// now. The frame must fit in an empty ring.
    pub(crate) fn try_push(&mut self, frame: &[u8]) -> io::Result<bool> {
        let ring = &self.0;
        let need = FRAME_HEADER + frame.len();
        assert!(need <= ring.capacity as usize, "frame larger than the ring");
        // Only this producer writes `tail`; `head` is acquired so that the
        // consumer's reads of the bytes it frees happen before our writes.
        let tail = ring.tail().load(Ordering::Relaxed);
        let head = ring.head().load(Ordering::Acquire);
        let used = ring.used(head, tail)?;
        if need > ring.capacity as usize - used {
            return Ok(false);
        }
        let len = u32::try_from(frame.len()).expect("checked against the capacity");
        // SAFETY: the `need` bytes from `tail` are free (checked above), and
        // `&mut self` makes this the only producer of the ring here.
        unsafe {
            ring.write_at(tail, &len.to_ne_bytes());
            ring.write_at(tail.wrapping_add(FRAME_HEADER as u32), frame);
        }
        ring.tail()
            .store(tail.wrapping_add(need as u32), Ordering::Release);
        Ok(true)
    }

    /// Records that the producer is about to sleep until the consumer frees
    /// bytes. The caller then checks the ring once more before sleeping.
    pub(crate) fn announce_waiting(&self) {
        let ring = &self.0;
        ring.mapping
            .word(ring.producer_waiting)
            .store(1, Ordering::Relaxed);
        // Pairs with the fence in `Consumer::take_producer_waiting`: either
        // the consumer sees the flag, or our next check sees the freed bytes.
        fence(Ordering::SeqCst);
    }

    /// Whether the consumer announced it is sleeping, clearing the flag.
    /// Called after each frame; when it returns `true`, wake the consumer.
    pub(crate) fn take_consumer_waiting(&self) -> bool {
        let ring = &self.0;
        // Pairs with the fence in `Consumer::announce_waiting`.
        fence(Ordering::SeqCst);
        let flag = ring.mapping.word(ring.consumer_waiting);
        flag.load(Ordering::Relaxed) != 0 && flag.swap(0, Ordering::Relaxed) != 0
    }
}

/// What [`Consumer::try_pop`] found.
pub(crate) enum Pop {
    /// The ring is empty.
    Empty,
    /// The next frame.
    Frame(Bytes),
    /// The next frame is longer than this many bytes allowed. It stays in
    /// the ring.
    TooLarge,
}

/// Reads frames from one ring. One per ring, in the consuming process.
pub(crate) struct Consumer(Ring);

impl Consumer {
    /// Whether the ring holds no frame.
    pub(crate) fn is_empty(&self) -> bool {
        let ring = &self.0;
        ring.tail().load(Ordering::Acquire) == ring.head().load(Ordering::Relaxed)
    }

    /// Takes the next frame of at most `max` bytes out of the ring.
    pub(crate) fn try_pop(&mut self, max: usize) -> io::Result<Pop> {
        let ring = &self.0;
        // Only this consumer writes `head`; `tail` is acquired so that the
        // producer's writes of the frame happen before our reads.
        let head = ring.head().load(Ordering::Relaxed);
        let tail = ring.tail().load(Ordering::Acquire);
        let available = ring.used(head, tail)?;
        if available == 0 {
            return Ok(Pop::Empty);
        }
        if available < FRAME_HEADER {
            return Err(corrupted());
        }
        let mut len = [0u8; FRAME_HEADER];
        // SAFETY: the 4 bytes from `head` are before `tail`, so they belong
        // to the consumer, and `len` has room for them.
        unsafe { ring.read_at(head, len.as_mut_ptr(), FRAME_HEADER) };
        let len = u32::from_ne_bytes(len) as usize;
        if len > max {
            return Ok(Pop::TooLarge);
        }
        if FRAME_HEADER + len > available {
            return Err(corrupted());
        }
        let mut frame = Vec::<u8>::with_capacity(len);
        // SAFETY: the `len` bytes after the length are before `tail`
        // (checked above), so they belong to the consumer; `frame` has
        // capacity for `len` bytes, and `read_at` initializes all of them
        // before `set_len`.
        unsafe {
            ring.read_at(
                head.wrapping_add(FRAME_HEADER as u32),
                frame.as_mut_ptr(),
                len,
            );
            frame.set_len(len);
        }
        ring.head().store(
            head.wrapping_add((FRAME_HEADER + len) as u32),
            Ordering::Release,
        );
        Ok(Pop::Frame(Bytes::from(frame)))
    }

    /// Records that the consumer is about to sleep until a frame arrives.
    /// The caller then checks the ring once more before sleeping.
    pub(crate) fn announce_waiting(&self) {
        let ring = &self.0;
        ring.mapping
            .word(ring.consumer_waiting)
            .store(1, Ordering::Relaxed);
        // Pairs with the fence in `Producer::take_consumer_waiting`: either
        // the producer sees the flag, or our next check sees its frame.
        fence(Ordering::SeqCst);
    }

    /// Whether the producer announced it is sleeping, clearing the flag.
    /// Called after each frame; when it returns `true`, wake the producer.
    pub(crate) fn take_producer_waiting(&self) -> bool {
        let ring = &self.0;
        // Pairs with the fence in `Producer::announce_waiting`.
        fence(Ordering::SeqCst);
        let flag = ring.mapping.word(ring.producer_waiting);
        flag.load(Ordering::Relaxed) != 0 && flag.swap(0, Ordering::Relaxed) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(capacity: u32) -> ((Producer, Consumer), (Producer, Consumer)) {
        let file = tempfile::tempfile().unwrap();
        let capacities = [capacity, capacity];
        file.set_len(region_len(capacities) as u64).unwrap();
        let accepting = create(&file, capacities).unwrap();
        let connecting = open(&file, capacities).unwrap();
        (accepting, connecting)
    }

    #[test]
    fn frames_wrap_around_the_ring() {
        let ((mut tx, _), (_, mut rx)) = pair(4096);
        assert_eq!(tx.capacity(), 4096);
        // Frame sizes that do not divide the capacity make both the length
        // and the bytes wrap at every offset sooner or later.
        for round in 0..2000u32 {
            let frame: Vec<u8> = (0..(round % 1000)).map(|i| (i ^ round) as u8).collect();
            assert!(tx.try_push(&frame).unwrap());
            assert!(!rx.is_empty());
            match rx.try_pop(4096).unwrap() {
                Pop::Frame(got) => assert_eq!(got, frame),
                _ => panic!("expected a frame"),
            }
            assert!(rx.is_empty());
        }
    }

    #[test]
    fn full_ring_refuses_until_freed() {
        let ((mut tx, _), (_, mut rx)) = pair(4096);
        let frame = [9u8; 2000];
        assert!(tx.try_push(&frame).unwrap());
        assert!(tx.try_push(&frame).unwrap());
        assert!(!tx.has_room(2000).unwrap());
        assert!(!tx.try_push(&frame).unwrap());
        assert!(matches!(rx.try_pop(1000).unwrap(), Pop::TooLarge));
        assert!(matches!(rx.try_pop(4096).unwrap(), Pop::Frame(_)));
        assert!(tx.try_push(&frame).unwrap());
    }

    #[test]
    fn wait_flags_are_taken_once() {
        let ((tx, rx), _) = pair(4096);
        assert!(!tx.take_consumer_waiting());
        rx.announce_waiting();
        // `rx` consumes ring 1, `tx` produces into ring 0: different rings.
        assert!(!tx.take_consumer_waiting());
        let ((tx, _), (_, rx)) = pair(4096);
        rx.announce_waiting();
        assert!(tx.take_consumer_waiting());
        assert!(!tx.take_consumer_waiting());
        tx.announce_waiting();
        assert!(rx.take_producer_waiting());
        assert!(!rx.take_producer_waiting());
    }

    #[test]
    fn a_corrupted_ring_is_reported() {
        let ((mut tx, _), (_, mut rx)) = pair(4096);
        // A tail more than a capacity ahead of the head.
        rx.0.tail().store(5000, Ordering::Relaxed);
        assert!(rx.try_pop(4096).is_err());
        assert!(tx.try_push(b"x").is_err());
    }

    #[test]
    fn open_checks_the_header() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(region_len([4096, 4096]) as u64).unwrap();
        assert!(open(&file, [4096, 4096]).is_err());
    }
}
