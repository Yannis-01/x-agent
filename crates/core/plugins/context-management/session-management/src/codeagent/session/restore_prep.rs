//! 冷启动流式重放的批预处理线程池：在线程池里完成标准 user 条目的字段提取与
//! `EntryValue` 释放（析构开销随解析并行化），主流程只做有序槽位写入与视图更新。

use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use context_management_contracts::transcript::transcript::EntryRecord;
use serde_json::Value;

use super::codec::take_simple_user_text;
use crate::codeagent::transcript_jsonl::format::entry_timestamp_millis;

/// 在线程池中预取处理的批次数上限：限制已解析 `EntryRecord` 的瞬时内存。
pub(crate) const RESTORE_BATCH_WINDOW: usize = 8;
/// 预处理线程上限：条目较少时保持低开销，大转录下与流式解析并行。
const MAX_PREP_WORKERS: usize = 8;

pub(crate) struct SimpleUserRestore {
    pub(crate) id: String,
    pub(crate) uuid: String,
    pub(crate) timestamp: String,
    pub(crate) text: String,
    pub(crate) cwd: Option<String>,
    pub(crate) created_at: u64,
    pub(crate) timestamp_millis: Option<u64>,
}

pub(crate) enum PreparedRecord {
    SimpleUser(SimpleUserRestore),
    Other(EntryRecord),
}

pub(crate) struct PrepPool {
    sender: Option<SyncSender<(u64, Vec<EntryRecord>)>>,
    receiver: Option<Receiver<(u64, Vec<PreparedRecord>)>>,
    handles: Vec<JoinHandle<()>>,
}

impl PrepPool {
    pub(crate) fn new() -> Self {
        let workers = thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1)
            .min(MAX_PREP_WORKERS);
        let (job_sender, job_receiver) = mpsc::sync_channel(RESTORE_BATCH_WINDOW);
        let job_receiver = Arc::new(Mutex::new(job_receiver));
        let (result_sender, result_receiver) = mpsc::sync_channel(RESTORE_BATCH_WINDOW);
        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let jobs = Arc::clone(&job_receiver);
            let results = result_sender.clone();
            let Ok(handle) = thread::Builder::new()
                .name(format!("codeagent-restore-prep-{index}"))
                .spawn(move || prep_loop(&jobs, &results))
            else {
                continue;
            };
            handles.push(handle);
        }
        drop(result_sender);
        Self {
            sender: Some(job_sender),
            receiver: Some(result_receiver),
            handles,
        }
    }

    pub(crate) fn submit(&self, sequence: u64, records: Vec<EntryRecord>) -> bool {
        self.sender
            .as_ref()
            .is_some_and(|sender| sender.send((sequence, records)).is_ok())
    }

    pub(crate) fn recv(&self) -> Option<(u64, Vec<PreparedRecord>)> {
        self.receiver.as_ref()?.recv().ok()
    }
}

impl Drop for PrepPool {
    fn drop(&mut self) {
        self.sender.take();
        self.receiver.take();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

fn prep_loop(
    jobs: &Mutex<Receiver<(u64, Vec<EntryRecord>)>>,
    results: &SyncSender<(u64, Vec<PreparedRecord>)>,
) {
    loop {
        let job = {
            let guard = match jobs.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.recv()
        };
        let Ok((sequence, records)) = job else {
            return;
        };
        let mut prepared = Vec::with_capacity(records.len());
        for record in records {
            prepared.push(prepare_record(record));
        }
        if results.send((sequence, prepared)).is_err() {
            return;
        }
    }
}

fn prepare_record(record: EntryRecord) -> PreparedRecord {
    let EntryRecord {
        revision,
        mut entry,
        operation_id,
        created_at,
    } = record;
    if entry.get("type").and_then(Value::as_str) == Some("user") {
        let timestamp_millis = entry_timestamp_millis(&entry);
        if let Some(simple) = take_simple_user_text(&mut entry) {
            return PreparedRecord::SimpleUser(SimpleUserRestore {
                id: simple.id,
                uuid: simple.uuid,
                timestamp: simple.timestamp,
                text: simple.text,
                cwd: simple.cwd,
                created_at,
                timestamp_millis,
            });
        }
    }
    PreparedRecord::Other(EntryRecord {
        revision,
        entry,
        operation_id,
        created_at,
    })
}
