//! What the shared-memory link needs from the operating system: an
//! anonymous file to share, and passing file descriptors over a Unix
//! socket.

use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::UnixStream;

/// The most descriptors one message carries.
const MAX_FDS: usize = 2;

/// Creates an anonymous, zeroed file of `len` bytes that no other process
/// can open by name.
///
/// On Linux this is a memfd, sealed so that its size can no longer change:
/// a peer cannot shrink it under our mapping and make accesses fault.
#[cfg(target_os = "linux")]
pub(crate) fn anonymous_file(len: usize) -> io::Result<OwnedFd> {
    use rustix::fs::{MemfdFlags, SealFlags};
    let fd = rustix::fs::memfd_create(
        "noxerve-shm",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    rustix::fs::ftruncate(&fd, len as u64)?;
    rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
    Ok(fd)
}

/// Creates an anonymous, zeroed file of `len` bytes that no other process
/// can open by name.
///
/// Elsewhere this is a POSIX shared memory object under a random name,
/// opened exclusively with mode `0600` and unlinked at once. On macOS such
/// an object's size is set once and can never change afterwards, so a peer
/// cannot shrink it under our mapping.
#[cfg(not(target_os = "linux"))]
pub(crate) fn anonymous_file(len: usize) -> io::Result<OwnedFd> {
    use ring::rand::{SecureRandom, SystemRandom};
    use rustix::fs::Mode;
    use rustix::shm;
    use std::fmt::Write;

    let mut random = [0u8; 8];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| io::Error::other("random source failed"))?;
    // macOS allows names of up to 31 bytes.
    let mut name = String::from("/nxshm-");
    for byte in random {
        let _ = write!(name, "{byte:02x}");
    }
    let fd = shm::open(
        name.as_str(),
        shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR,
        Mode::RUSR | Mode::WUSR,
    )?;
    shm::unlink(name.as_str())?;
    rustix::fs::ftruncate(&fd, len as u64)?;
    Ok(fd)
}

/// Checks that a received file is at least `len` bytes long and cannot
/// shrink, so mapping `len` bytes of it is safe to access.
pub(crate) fn check_file(fd: impl AsFd, len: usize) -> io::Result<()> {
    let bad = |reason| io::Error::new(io::ErrorKind::InvalidData, reason);
    let stat = rustix::fs::fstat(&fd)?;
    if (stat.st_size as u64) < len as u64 {
        return Err(bad("the shared memory region is too small"));
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::SealFlags;
        let seals = rustix::fs::fcntl_get_seals(&fd)?;
        if !seals.contains(SealFlags::SHRINK | SealFlags::SEAL) {
            return Err(bad("the shared memory region is not sealed"));
        }
    }
    Ok(())
}

/// Writes `data` to `stream`, with `fds` attached to its first byte.
pub(crate) async fn send_fds(
    stream: &mut UnixStream,
    data: &[u8],
    fds: &[BorrowedFd<'_>],
) -> io::Result<()> {
    assert!(!data.is_empty() && fds.len() <= MAX_FDS);
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(io::Error::other("control buffer too small"));
    }
    let sent = stream
        .async_io(Interest::WRITABLE, || {
            Ok(rustix::net::sendmsg(
                &*stream,
                &[IoSlice::new(data)],
                &mut control,
                SendFlags::empty(),
            )?)
        })
        .await?;
    // The descriptors went with the first byte; the rest is plain data.
    stream.write_all(&data[sent..]).await
}

/// Reads exactly `data.len()` bytes from `stream`, and the descriptors
/// attached to the first of them. Fails unless there are exactly `count`.
pub(crate) async fn recv_fds(
    stream: &mut UnixStream,
    data: &mut [u8],
    count: usize,
) -> io::Result<Vec<OwnedFd>> {
    assert!(!data.is_empty() && count <= MAX_FDS);
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    #[cfg(target_os = "linux")]
    let flags = RecvFlags::CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = RecvFlags::empty();
    let received = {
        let (stream, data) = (&*stream, &mut *data);
        stream
            .async_io(Interest::READABLE, || {
                Ok(rustix::net::recvmsg(
                    stream,
                    &mut [IoSliceMut::new(&mut data[..])],
                    &mut control,
                    flags,
                )?)
            })
            .await?
    };
    let mut fds = Vec::new();
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(received) = message {
            fds.extend(received);
        }
    }
    // Without `MSG_CMSG_CLOEXEC`, mark the descriptors close-on-exec now.
    #[cfg(not(target_os = "linux"))]
    for fd in &fds {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
    }
    if received.bytes == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if received.flags.contains(rustix::net::ReturnFlags::CTRUNC) || fds.len() != count {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected file descriptors",
        ));
    }
    stream.read_exact(&mut data[received.bytes..]).await?;
    Ok(fds)
}
