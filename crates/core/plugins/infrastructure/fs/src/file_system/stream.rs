//! Demand-driven UTF-8 chunks. The worker can retire while the reader is idle.
use super::{check_cancelled, io_error, text};
use agent_runtime_activity::DetachedWritePermit;
use core_contracts::CancellationToken;
use fs_contracts::{FsError, FsErrorCode, FsTarget, FsTextStream};
use std::{
    fs::File,
    io::{self, Read},
};
use tokio::sync::{mpsc, oneshot};

struct Reader {
    file: File,
    target: FsTarget,
    pending: Vec<u8>,
    sampled: usize,
}

impl Reader {
    fn next_chunk(&mut self) -> Result<Option<String>, FsError> {
        let mut buffer = [0; text::CHUNK_BYTES];
        loop {
            let size = match self.file.read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => {
                    result.map_err(|error| io_error("stream", self.target.display_path(), error))?
                }
            };
            if size == 0 {
                return if self.pending.is_empty() {
                    Ok(None)
                } else {
                    Err(text::not_text(&self.target))
                };
            }
            let sample = size.min(text::BINARY_SAMPLE_BYTES - self.sampled);
            if buffer[..sample].contains(&0) {
                return Err(text::not_text(&self.target));
            }
            self.sampled += sample;
            self.pending.extend_from_slice(&buffer[..size]);
            let valid = match std::str::from_utf8(&self.pending) {
                Ok(_) => self.pending.len(),
                Err(error) if error.error_len().is_none() => error.valid_up_to(),
                Err(_) => return Err(text::not_text(&self.target)),
            };
            if valid == 0 {
                continue;
            }
            let tail = self.pending.split_off(valid);
            let bytes = std::mem::replace(&mut self.pending, tail);
            return String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| text::not_text(&self.target));
        }
    }
}

type Reply = oneshot::Sender<Result<Option<String>, FsError>>;

pub(crate) fn open(
    target: FsTarget,
    signal: CancellationToken,
    shutdown: CancellationToken,
    permit: DetachedWritePermit,
) -> Result<FsTextStream, FsError> {
    let (file, _) = text::open_regular(&target)?;
    check_cancelled(&signal)?;
    if shutdown.is_cancelled() {
        return Err(FsError::new(
            FsErrorCode::Unavailable,
            "filesystem provider is retired",
        ));
    }
    let mut reader = Reader {
        file,
        target,
        pending: Vec::new(),
        sampled: 0,
    };
    let (requests, mut incoming) = mpsc::channel::<Reply>(1);
    let stop = signal.clone();
    let retired = shutdown.clone();
    tokio::spawn(async move {
        let _permit = permit;
        loop {
            let reply = tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = retired.cancelled() => break,
                reply = incoming.recv() => match reply { Some(reply) => reply, None => break },
            };
            let read = tokio::task::spawn_blocking(move || {
                let result = reader.next_chunk();
                (reader, result)
            })
            .await;
            let (next_reader, result) = match read {
                Ok(read) => read,
                Err(error) => {
                    let _ = reply.send(Err(FsError::with_cause(
                        FsErrorCode::IoError,
                        "stream worker stopped",
                        error,
                    )));
                    break;
                }
            };
            reader = next_reader;
            let finished = !matches!(result, Ok(Some(_)));
            if reply.send(result).is_err() || finished {
                break;
            }
        }
    });
    let state = (requests, signal, shutdown);
    Ok(Box::pin(futures_util::stream::unfold(
        Some(state),
        |state| async move {
            let (requests, signal, shutdown) = state?;
            let (reply, response) = oneshot::channel();
            let stopped = || FsError::new(FsErrorCode::Unavailable, "filesystem stream is retired");
            let result = tokio::select! {
                biased;
                _ = signal.cancelled() => Err(FsError::new(FsErrorCode::Aborted, "stream cancelled")),
                _ = shutdown.cancelled() => Err(stopped()),
                result = async {
                    requests.send(reply).await.map_err(|_| stopped())?;
                    response.await.map_err(|_| stopped())?
                } => result,
            };
            match result {
                Ok(Some(chunk)) => Some((Ok(chunk), Some((requests, signal, shutdown)))),
                Ok(None) => None,
                Err(error) => Some((Err(error), None)),
            }
        },
    )))
}
