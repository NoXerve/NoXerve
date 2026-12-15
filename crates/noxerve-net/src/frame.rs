//! Length-delimited frames over a byte stream, shared by the drivers.
//!
//! Each frame is a 4-byte big-endian length followed by that many bytes.
//! The receiver refuses a length above the link's maximum before reading
//! the body, so a peer cannot make it buffer more than one maximum frame.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec, LengthDelimitedCodecError};

use crate::LinkError;

fn codec(max_frame_size: usize) -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .length_field_type::<u32>()
        .big_endian()
        .max_frame_length(max_frame_size)
        .new_codec()
}

/// The two halves of a framed byte stream, usable from separate tasks.
pub(crate) struct Framed<R, W> {
    max_frame_size: usize,
    reader: Mutex<FramedRead<R, LengthDelimitedCodec>>,
    writer: Mutex<FramedWrite<W, LengthDelimitedCodec>>,
}

impl<R, W> Framed<R, W>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    pub(crate) fn new(reader: R, writer: W, max_frame_size: usize) -> Self {
        Framed {
            max_frame_size,
            reader: Mutex::new(FramedRead::new(reader, codec(max_frame_size))),
            writer: Mutex::new(FramedWrite::new(writer, codec(max_frame_size))),
        }
    }

    pub(crate) async fn send(&self, frame: Bytes) -> Result<(), LinkError> {
        if frame.len() > self.max_frame_size {
            return Err(LinkError::FrameTooLarge {
                size: frame.len(),
                max: self.max_frame_size,
            });
        }
        self.writer.lock().await.send(frame).await?;
        Ok(())
    }

    pub(crate) async fn recv(&self) -> Result<Option<Bytes>, LinkError> {
        match self.reader.lock().await.next().await {
            None => Ok(None),
            Some(Ok(frame)) => Ok(Some(frame.freeze())),
            Some(Err(e)) => {
                if e.get_ref()
                    .is_some_and(|inner| inner.is::<LengthDelimitedCodecError>())
                {
                    Err(LinkError::OversizedFrameReceived {
                        max: self.max_frame_size,
                    })
                } else {
                    Err(e.into())
                }
            }
        }
    }

    /// Flushes and shuts down the sending half.
    pub(crate) async fn shutdown(&self) -> std::io::Result<()> {
        let mut writer = self.writer.lock().await;
        SinkExt::<Bytes>::flush(&mut *writer).await?;
        writer.get_mut().shutdown().await
    }

    /// Runs `f` on the raw writer (after the frames already queued).
    pub(crate) async fn with_writer<T>(&self, f: impl FnOnce(&mut W) -> T) -> T {
        let mut writer = self.writer.lock().await;
        f(writer.get_mut())
    }
}
