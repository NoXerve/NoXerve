//! A service that keeps files in its storage spaces, declared in
//! `manifest.toml`: `/data`, of 1 MiB. It uses `std::fs` as any program
//! compiled for WASI does, and `wasi:filesystem` directly; the host decides
//! what each call may do.

use std::fs::OpenOptions;
use std::io::{Read, Write};

use exports::example::files::files::Guest;
use noxerve::Error;

noxerve::service!(Files);

struct Files;

impl noxerve::Service for Files {
    fn start() -> Result<(), Error> {
        Ok(())
    }

    fn stop() {}
}

/// The kind of an error, as the standard library names it.
fn kind(e: &std::io::Error) -> String {
    format!("{:?}", e.kind())
}

impl Guest for Files {
    fn fill(path: String, length: u64) -> Result<u64, (String, u64)> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| (kind(&e), 0))?;
        let piece = [0u8; 64 * 1024];
        let mut written = 0;
        while written < length {
            let n = (length - written).min(piece.len() as u64) as usize;
            file.write_all(&piece[..n])
                .map_err(|e| (kind(&e), written))?;
            written += n as u64;
        }
        file.metadata()
            .map(|m| m.len())
            .map_err(|e| (kind(&e), written))
    }

    fn size(path: String) -> Result<u64, String> {
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .and_then(|mut f| f.read_to_end(&mut bytes))
            .map_err(|e| kind(&e))?;
        Ok(bytes.len() as u64)
    }

    fn remove(path: String) -> Result<(), String> {
        std::fs::remove_file(&path).map_err(|e| kind(&e))
    }

    fn write_raw(
        space: String,
        name: String,
        offset: u64,
        length: u64,
        stream: bool,
    ) -> Result<u64, String> {
        use wasip2::filesystem::types::{
            DescriptorFlags, OpenFlags, PathFlags, filesystem_error_code,
        };
        use wasip2::io::streams::StreamError;
        let (dir, _) = wasip2::filesystem::preopens::get_directories()
            .into_iter()
            .find(|(_, path)| *path == space)
            .ok_or("no-such-space")?;
        let file = dir
            .open_at(
                PathFlags::empty(),
                &name,
                OpenFlags::CREATE,
                DescriptorFlags::READ | DescriptorFlags::WRITE,
            )
            .map_err(|e| e.name().to_owned())?;
        let bytes = vec![0u8; length as usize];
        if !stream {
            return file.write(&bytes, offset).map_err(|e| e.name().to_owned());
        }
        let out = file.append_via_stream().map_err(|e| e.name().to_owned())?;
        // A blocking write takes at most 4096 bytes.
        for piece in bytes.chunks(4096) {
            match out.blocking_write_and_flush(piece) {
                Ok(()) => {}
                Err(StreamError::LastOperationFailed(e)) => {
                    return Err(filesystem_error_code(&e)
                        .map_or("no-error-code", |code| code.name())
                        .to_owned());
                }
                Err(StreamError::Closed) => return Err("closed".into()),
            }
        }
        Ok(length)
    }
}
