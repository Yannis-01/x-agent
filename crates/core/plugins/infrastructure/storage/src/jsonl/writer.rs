use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use serde_json::Value;
use storage_contracts::storage::{JsonlRepairReport, StorageError, StorageStage};
use tokio::sync::{mpsc, oneshot, watch};

use super::{reader, recovery};
use crate::{
    StorageConfig,
    resource::{
        OperationGate, Payload, Permit, ResourceEntry, WorkerSlot, lock, platform::BoundTarget,
    },
};

type Outcome = Result<(), Arc<StorageError>>;
type Completion = Arc<OnceLock<Outcome>>;
type Reply<T> = oneshot::Sender<Result<T, StorageError>>;

pub(super) struct Writer {
    sender: mpsc::UnboundedSender<Command>,
    dispatch: Mutex<Dispatch>,
    done: watch::Receiver<Option<Outcome>>,
    entry: Arc<ResourceEntry>,
}

#[derive(Default)]
struct Dispatch {
    closing: bool,
    appends: Vec<Completion>,
}

struct Append {
    line: Vec<u8>,
    completed: Completion,
    reply: Reply<()>,
    _permit: Permit,
}

enum Command {
    Append(Append),
    Barrier(Vec<Completion>, Reply<()>, Permit),
    Read(u64, usize, Reply<Vec<Value>>, Permit),
    Repair(Reply<JsonlRepairReport>, Permit),
    Close(Vec<Completion>),
}

impl Writer {
    pub(super) fn start(
        target: Arc<BoundTarget>,
        lease: File,
        slot: WorkerSlot,
        entry: Arc<ResourceEntry>,
        config: StorageConfig,
    ) -> Self {
        let io = WriterIo {
            target,
            file: None,
            max_line: config.max_jsonl_entry_bytes,
            #[cfg(test)]
            write_hook: None,
        };
        Self::start_with_io(io, lease, slot, entry, config)
    }

    fn start_with_io(
        io: WriterIo,
        lease: File,
        slot: WorkerSlot,
        entry: Arc<ResourceEntry>,
        config: StorageConfig,
    ) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (closed, done) = watch::channel(None);
        tokio::spawn(run(receiver, closed, slot, io, lease, config));
        Self {
            sender,
            dispatch: Mutex::new(Dispatch::default()),
            done,
            entry,
        }
    }

    pub(super) fn append(
        &self,
        gate: &Arc<OperationGate>,
        line: Vec<u8>,
        payload: Payload,
    ) -> Result<oneshot::Receiver<Result<(), StorageError>>, StorageError> {
        let mut dispatch = lock(&self.dispatch);
        if dispatch.closing {
            return Err(StorageError::Closed);
        }
        let permit = gate.admit_reserved(&self.entry, payload)?;
        let completed = Arc::new(OnceLock::new());
        dispatch.appends.retain(|append| append.get().is_none());
        dispatch
            .appends
            .try_reserve(1)
            .map_err(|_| StorageError::ResourceLimit("pending JSONL appends"))?;
        let (reply, receiver) = oneshot::channel();
        self.send(Command::Append(Append {
            line,
            completed: completed.clone(),
            reply,
            _permit: permit,
        }))?;
        dispatch.appends.push(completed);
        Ok(receiver)
    }

    #[cfg(test)]
    pub(super) fn is_closing(&self) -> bool {
        lock(&self.dispatch).closing
    }

    pub(super) fn read(
        &self,
        gate: &Arc<OperationGate>,
        offset: u64,
        limit: usize,
    ) -> Result<oneshot::Receiver<Result<Vec<Value>, StorageError>>, StorageError> {
        let dispatch = lock(&self.dispatch);
        if dispatch.closing {
            return Err(StorageError::Closed);
        }
        let permit = gate.admit(&self.entry, 0)?;
        let (reply, receiver) = oneshot::channel();
        self.send(Command::Read(offset, limit, reply, permit))?;
        Ok(receiver)
    }

    pub(super) fn barrier(
        &self,
        gate: &Arc<OperationGate>,
    ) -> Result<oneshot::Receiver<Result<(), StorageError>>, StorageError> {
        let mut dispatch = lock(&self.dispatch);
        if dispatch.closing {
            return Err(StorageError::Closed);
        }
        dispatch.appends.retain(|append| append.get().is_none());
        let bytes = dispatch
            .appends
            .len()
            .checked_mul(size_of::<Completion>())
            .ok_or(StorageError::ResourceLimit("JSONL barrier prefix"))?;
        let permit = gate.admit(&self.entry, bytes)?;
        let mut covered = Vec::new();
        covered
            .try_reserve_exact(dispatch.appends.len())
            .map_err(|_| StorageError::ResourceLimit("JSONL barrier prefix"))?;
        covered.extend(dispatch.appends.iter().cloned());
        let (reply, receiver) = oneshot::channel();
        self.send(Command::Barrier(covered, reply, permit))?;
        Ok(receiver)
    }

    pub(super) fn repair(
        &self,
        gate: &Arc<OperationGate>,
    ) -> Result<oneshot::Receiver<Result<JsonlRepairReport, StorageError>>, StorageError> {
        let dispatch = lock(&self.dispatch);
        if dispatch.closing {
            return Err(StorageError::Closed);
        }
        let permit = gate.admit(&self.entry, 0)?;
        let (reply, receiver) = oneshot::channel();
        self.send(Command::Repair(reply, permit))?;
        Ok(receiver)
    }

    pub(super) async fn close(&self) -> Result<(), StorageError> {
        {
            let mut dispatch = lock(&self.dispatch);
            if !dispatch.closing {
                dispatch.appends.retain(|append| append.get().is_none());
                let covered = std::mem::take(&mut dispatch.appends);
                self.send(Command::Close(covered))?;
                dispatch.closing = true;
            }
        }
        let mut done = self.done.clone();
        let result = done
            .wait_for(Option::is_some)
            .await
            .map_err(|error| uncertain(StorageStage::Close, error))?;
        match result.as_ref() {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => Err(copy_failure(error)),
            None => Err(StorageError::ResourceFaulted),
        }
    }

    fn send(&self, command: Command) -> Result<(), StorageError> {
        self.sender
            .send(command)
            .map_err(|_| StorageError::ResourceFaulted)
    }
}

pub(super) async fn receipt<T>(
    receiver: oneshot::Receiver<Result<T, StorageError>>,
) -> Result<T, StorageError> {
    receiver
        .await
        .map_err(|error| uncertain(StorageStage::Write, error))?
}

async fn run(
    mut commands: mpsc::UnboundedReceiver<Command>,
    closed: watch::Sender<Option<Outcome>>,
    mut slot: WorkerSlot,
    io: WriterIo,
    lease: File,
    config: StorageConfig,
) {
    let io = Arc::new(Mutex::new(io));
    let mut fault: Option<Arc<StorageError>> = None;
    let mut next = commands.recv().await;
    let mut closed_prefix = Vec::new();
    while let Some(command) = next {
        match command {
            Command::Append(first) => {
                let (batch, following) = batch(
                    first,
                    &mut commands,
                    Duration::from_millis(config.jsonl_flush_interval_ms),
                )
                .await;
                if fault.is_some() {
                    complete(batch, &Err(Arc::new(StorageError::ResourceFaulted)));
                } else {
                    let io = io.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        let result = lock(&io).append(&batch).map_err(Arc::new);
                        (batch, result)
                    })
                    .await;
                    match result {
                        Ok((batch, result)) => {
                            if let Err(error) = &result
                                && matches!(error.as_ref(), StorageError::UnknownState { .. })
                            {
                                slot.fault();
                                fault = Some(error.clone());
                            }
                            complete(batch, &result);
                        }
                        Err(error) => {
                            slot.fault();
                            fault = Some(Arc::new(uncertain(StorageStage::Write, error)));
                        }
                    }
                }
                if following.is_some() {
                    next = following;
                    continue;
                }
            }
            Command::Barrier(covered, reply, permit) => {
                let result = covered_failure(&covered)
                    .as_ref()
                    .map(copy_failure)
                    .or_else(|| fault.as_ref().map(|_| StorageError::ResourceFaulted))
                    .map_or(Ok(()), Err);
                drop(permit);
                let _ = reply.send(result);
            }
            Command::Read(offset, limit, reply, permit) => {
                let result = if fault.is_some() {
                    Err(StorageError::ResourceFaulted)
                } else {
                    let io = io.clone();
                    let config = config.clone();
                    tokio::task::spawn_blocking(move || {
                        reader::read_stable(&lock(&io).target, offset, limit, &config)
                    })
                    .await
                    .unwrap_or_else(|error| Err(uncertain(StorageStage::Read, error)))
                };
                drop(permit);
                let _ = reply.send(result);
            }
            Command::Repair(reply, permit) => {
                let io = io.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let io = lock(&io);
                    let mut file = io.target.write()?;
                    recovery::scan_and_repair_tail(&io.target, &mut file, io.max_line)
                })
                .await
                .unwrap_or_else(|error| Err(uncertain(StorageStage::Repair, error)));
                let result = result.map_err(|error| {
                    if matches!(error, StorageError::UnknownState { .. }) {
                        slot.fault();
                        let failure = Arc::new(error);
                        let response = copy_failure(&failure);
                        fault = Some(failure);
                        response
                    } else {
                        error
                    }
                });
                drop(permit);
                let _ = reply.send(result);
            }
            Command::Close(covered) => {
                closed_prefix = covered;
                break;
            }
        }
        next = commands.recv().await;
    }
    slot.close().await;
    drop((io, lease, slot));
    let result = fault
        .or_else(|| covered_failure(&closed_prefix))
        .map_or(Ok(()), Err);
    closed.send_replace(Some(result));
}

fn covered_failure(covered: &[Completion]) -> Option<Arc<StorageError>> {
    covered.iter().find_map(|append| match append.get() {
        Some(Err(error)) => Some(error.clone()),
        _ => None,
    })
}

async fn batch(
    first: Append,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    interval: Duration,
) -> (Vec<Append>, Option<Command>) {
    let mut batch = vec![first];
    let deadline = tokio::time::Instant::now() + interval;
    while batch.len() < 64 {
        match tokio::time::timeout_at(deadline, commands.recv()).await {
            Ok(Some(Command::Append(append))) => batch.push(append),
            Ok(Some(next)) => return (batch, Some(next)),
            _ => break,
        }
    }
    (batch, None)
}

fn complete(batch: Vec<Append>, result: &Result<(), Arc<StorageError>>) {
    for append in batch {
        let _ = append.completed.set(result.clone());
        let reply = result.as_ref().map(|_| ()).map_err(copy_failure);
        drop(append._permit);
        let _ = append.reply.send(reply);
    }
}

struct WriterIo {
    target: Arc<BoundTarget>,
    file: Option<File>,
    max_line: usize,
    #[cfg(test)]
    write_hook: Option<TestWrite>,
}

#[cfg(test)]
type TestWrite = Box<dyn FnOnce(&mut File) -> Result<(), (StorageStage, io::Error)> + Send>;
#[cfg(test)]
#[path = "../../tests/unit/jsonl/stages.rs"]
mod tests;

impl WriterIo {
    fn append(&mut self, batch: &[Append]) -> Result<(), StorageError> {
        #[cfg(test)]
        if let Some(hook) = self.write_hook.take() {
            return self.append_with(hook);
        }
        self.append_with(|file| {
            for append in batch {
                file.write_all(&append.line)
                    .map_err(|error| (StorageStage::Write, error))?;
            }
            file.sync_all().map_err(|error| (StorageStage::Sync, error))
        })
    }

    fn append_with(
        &mut self,
        write: impl FnOnce(&mut File) -> Result<(), (StorageStage, io::Error)>,
    ) -> Result<(), StorageError> {
        if self.file.is_none() {
            let (mut file, created) = match self.target.write() {
                Ok(file) => (file, false),
                Err(StorageError::FileNotFound) => (self.target.create()?, true),
                Err(error) => return Err(error),
            };
            if created {
                file.sync_all()
                    .map_err(|error| uncertain(StorageStage::Sync, error))?;
                self.target.sync_directory()?;
            }
            recovery::scan_and_repair_tail(&self.target, &mut file, self.max_line)?;
            self.file = Some(file);
        }
        let file = self.file.as_mut().ok_or(StorageError::ResourceFaulted)?;
        self.target.verify(file)?;
        let before = file
            .seek(SeekFrom::End(0))
            .map_err(|error| io_error(StorageStage::Write, error))?;
        if let Err((stage, source)) = write(file) {
            let rollback = (|| {
                self.target.verify(file)?;
                file.set_len(before)
                    .and_then(|()| file.sync_all())
                    .map_err(|error| io_error(StorageStage::Rollback, error))?;
                if file
                    .metadata()
                    .map_err(|error| io_error(StorageStage::Rollback, error))?
                    .len()
                    != before
                {
                    return Err(io_error(
                        StorageStage::Rollback,
                        io::Error::other("JSONL rollback length did not match"),
                    ));
                }
                self.target.verify(file)
            })();
            return match rollback {
                Ok(()) => Err(StorageError::Io {
                    stage,
                    source,
                    rolled_back: true,
                }),
                Err(rollback) => Err(StorageError::UnknownState {
                    stage,
                    source: Box::new(source),
                    recovery: Some(Box::new(rollback)),
                }),
            };
        }
        self.target
            .verify(file)
            .map_err(|error| uncertain(StorageStage::Sync, error))?;
        Ok(())
    }
}

pub(super) fn io_error(stage: StorageStage, source: io::Error) -> StorageError {
    StorageError::Io {
        stage,
        source,
        rolled_back: false,
    }
}

pub(super) fn uncertain(
    stage: StorageStage,
    source: impl std::error::Error + Send + Sync + 'static,
) -> StorageError {
    StorageError::UnknownState {
        stage,
        source: Box::new(source),
        recovery: None,
    }
}

fn copy_failure(error: &Arc<StorageError>) -> StorageError {
    match error.as_ref() {
        StorageError::Io {
            stage,
            source,
            rolled_back,
        } => StorageError::Io {
            stage: *stage,
            source: io::Error::new(source.kind(), error.clone()),
            rolled_back: *rolled_back,
        },
        StorageError::UnknownState {
            stage, recovery, ..
        } => StorageError::UnknownState {
            stage: *stage,
            source: Box::new(error.clone()),
            recovery: recovery
                .as_ref()
                .map(|cause| Box::new(io::Error::other(cause.to_string())) as Box<_>),
        },
        StorageError::InvalidPath(message) => StorageError::InvalidPath(message.clone()),
        StorageError::Conflict(message) => StorageError::Conflict(message.clone()),
        StorageError::Json { offset, .. } => StorageError::Json {
            offset: *offset,
            source: serde_json::Error::io(io::Error::other(error.clone())),
        },
        StorageError::ResourceLimit(kind) => StorageError::ResourceLimit(kind),
        StorageError::ResourceBusy => StorageError::ResourceBusy,
        StorageError::FileNotFound => StorageError::FileNotFound,
        StorageError::Closed => StorageError::Closed,
        _ => StorageError::ResourceFaulted,
    }
}
