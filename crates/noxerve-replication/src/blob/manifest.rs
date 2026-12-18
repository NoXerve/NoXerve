//! Content addresses: the hash of a chunk, the id of a blob, and the
//! manifest that lists a blob's chunks.

use std::fmt;
use std::sync::Arc;

use crate::Error;

/// The chunk size: 1 MiB. Also the largest chunk size a manifest may use.
pub const CHUNK_SIZE: u32 = 1 << 20;

/// BLAKE3 key-derivation context for blob ids.
const MANIFEST_CONTEXT: &str = "noxerve 2026 blob manifest";

/// A 32-byte BLAKE3 hash.
pub type Hash = [u8; 32];

/// A blob's address: the BLAKE3 hash of its manifest, derived with the
/// context `"noxerve 2026 blob manifest"`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobId(pub Hash);

impl fmt::Debug for BlobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlobId(")?;
        for b in &self.0[..6] {
            write!(f, "{b:02x}")?;
        }
        write!(f, "..)")
    }
}

impl fmt::Display for BlobId {
    /// The id as 64 lowercase hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl std::str::FromStr for BlobId {
    type Err = Error;

    /// Reads 64 hexadecimal digits, in either case.
    fn from_str(text: &str) -> Result<Self, Error> {
        let text = text.as_bytes();
        if text.len() != 64 {
            return Err(Error::BadBlobId);
        }
        let digit = |c: u8| (c as char).to_digit(16).ok_or(Error::BadBlobId);
        let mut id = [0u8; 32];
        for (i, pair) in text.as_chunks::<2>().0.iter().enumerate() {
            id[i] = u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).expect("two hex digits");
        }
        Ok(BlobId(id))
    }
}

/// The hash of one chunk: plain BLAKE3.
pub fn chunk_hash(bytes: &[u8]) -> Hash {
    *blake3::hash(bytes).as_bytes()
}

fn check_chunk_size(size: u32) -> Result<(), Error> {
    if size == 0 || size > CHUNK_SIZE {
        return Err(Error::ChunkSize {
            size,
            max: CHUNK_SIZE,
        });
    }
    Ok(())
}

/// What a blob is made of: its size, its chunk size and the hash of every
/// chunk, in order. A clone shares the list, and the id is computed once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Manifest {
    id: BlobId,
    pub(super) size: u64,
    chunk_size: u32,
    pub(super) chunks: Arc<[Hash]>,
}

impl Manifest {
    fn new(size: u64, chunk_size: u32, chunks: Arc<[Hash]>) -> Self {
        let mut manifest = Self {
            id: BlobId([0; 32]),
            size,
            chunk_size,
            chunks,
        };
        let mut h = blake3::Hasher::new_derive_key(MANIFEST_CONTEXT);
        h.update(&manifest.encode());
        manifest.id = BlobId(*h.finalize().as_bytes());
        manifest
    }

    /// Cuts `data` into chunks of `chunk_size` bytes (the last may be
    /// shorter), and returns the manifest and the chunks.
    pub fn split(data: &[u8], chunk_size: u32) -> Result<(Self, Vec<Vec<u8>>), Error> {
        check_chunk_size(chunk_size)?;
        let chunks: Vec<Vec<u8>> = data
            .chunks(chunk_size as usize)
            .map(<[u8]>::to_vec)
            .collect();
        let hashes = chunks.iter().map(|c| chunk_hash(c)).collect();
        let manifest = Self::new(data.len() as u64, chunk_size, hashes);
        Ok((manifest, chunks))
    }

    /// A manifest from its parts, for a writer that hashed the chunks as
    /// they went by. Refuses the parts [`Manifest::decode`] refuses.
    pub fn from_parts(size: u64, chunk_size: u32, chunks: Vec<Hash>) -> Result<Self, Error> {
        check_chunk_size(chunk_size)?;
        if chunks.len() as u64 != size.div_ceil(u64::from(chunk_size)) {
            return Err(Error::BadManifest);
        }
        Ok(Self::new(size, chunk_size, chunks.into()))
    }

    /// The blob's size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The size of every chunk but the last.
    pub fn chunk_size(&self) -> u32 {
        self.chunk_size
    }

    /// The chunks' hashes, in order.
    pub fn chunks(&self) -> &[Hash] {
        &self.chunks
    }

    /// The blob's id.
    pub fn id(&self) -> BlobId {
        self.id
    }

    /// The manifest's bytes: the size (8 bytes, little-endian), the chunk
    /// size (4 bytes, little-endian), then the chunk hashes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + 32 * self.chunks.len());
        out.extend(self.size.to_le_bytes());
        out.extend(self.chunk_size.to_le_bytes());
        for c in self.chunks.iter() {
            out.extend(c);
        }
        out
    }

    /// Reads a manifest. Refuses a chunk size of 0 or above [`CHUNK_SIZE`],
    /// and a number of hashes that is not `⌈size / chunk size⌉`.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let (size, rest) = bytes.split_first_chunk::<8>().ok_or(Error::BadManifest)?;
        let (chunk_size, rest) = rest.split_first_chunk::<4>().ok_or(Error::BadManifest)?;
        let size = u64::from_le_bytes(*size);
        let chunk_size = u32::from_le_bytes(*chunk_size);
        check_chunk_size(chunk_size).map_err(|_| Error::BadManifest)?;
        let (chunks, tail) = rest.as_chunks::<32>();
        if !tail.is_empty() || chunks.len() as u64 != size.div_ceil(u64::from(chunk_size)) {
            return Err(Error::BadManifest);
        }
        Ok(Self::new(size, chunk_size, chunks.into()))
    }
}
