//! SQLite is only touched from the blocking pool. There is no transaction or
//! database mutex held during a network request, a retry timer or a callback.
use super::{
    Batch, Head, Keys, Result, Route,
    lease::{self, Lease},
};
use crate::{
    diagnostics::Diagnostics,
    export::Signal,
    signals::{self, Encoder},
    wire::{self, Span},
};
use prost::Message;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{collections::VecDeque, path::PathBuf, sync::Arc, time::Duration};

const MIB: usize = 1024 * 1024;
const LIVE_BYTES: usize = 8 * MIB;
const BATCH_LIMIT: usize = 8192;
pub(super) const TTL: u64 = 72 * 3600 * 1_000_000_000;

pub(super) struct Db {
    pub(super) sql: Connection,
    pub(super) lease: Lease,
    pub(super) dir: PathBuf,
    pub(super) keys: Keys,
    pub(super) encoder: Encoder,
    pub(super) stats: Arc<Diagnostics>,
    live: Live,
}

// Preserve normal live Langfuse export, but never pass the content to SQLite,
// including its WAL and temporary files. Under backpressure use the stored copy.
#[derive(Default)]
struct Live {
    items: VecDeque<(i64, Vec<u8>)>,
    size: usize,
}

impl Live {
    fn insert(&mut self, id: i64, body: Vec<u8>) {
        self.size += body.len();
        self.items.push_back((id, body));
        while self.size > LIVE_BYTES {
            if let Some((_, old)) = self.items.pop_front() {
                self.size -= old.len();
            }
        }
    }

    fn take(&mut self, id: i64) -> Option<Vec<u8>> {
        while self.items.front().is_some_and(|(i, _)| *i <= id) {
            let (i, body) = self.items.pop_front()?;
            self.size -= body.len();
            if i == id {
                return Some(body);
            }
        }
        None
    }
}

pub(super) fn enqueue(
    tx: &Transaction<'_>,
    owner: i64,
    signal: Signal,
    route: &Route,
    created: u64,
    body: &[u8],
) -> Result<i64> {
    tx.execute(
        "INSERT INTO outbox(owner,signal,route,created,body) VALUES(?,?,?,?,?)",
        params![owner, signal as i32, route, created, body],
    )?;
    Ok(tx.last_insert_rowid())
}

// Keep quota accounting independent of backlog length on the normal path.
pub(super) fn trim(tx: &Transaction<'_>) -> Result<usize> {
    let mut count = 0;
    for (signal, limit) in [
        (Signal::Trace, 32 * MIB),
        (Signal::Metrics, 16 * MIB),
        (Signal::Logs, 16 * MIB),
    ] {
        let mut over =
            tx.prepare_cached("SELECT 1 FROM usage WHERE signal=? AND (bytes>? OR batches>?)")?;
        while over.exists(params![signal as i32, limit, BATCH_LIMIT])? {
            let n = tx.execute("DELETE FROM outbox WHERE id=(SELECT id FROM outbox WHERE signal=? ORDER BY id LIMIT 1)", [signal as i32])?;
            if n == 0 {
                return Err("invalid queue usage".into());
            }
            count += n;
        }
    }
    Ok(count)
}

impl Db {
    pub fn open(dir: PathBuf, keys: Keys, stats: Arc<Diagnostics>) -> Result<Self> {
        lease::prepare(&dir)?;
        let lease = Lease::acquire(&dir)?;
        let mut sql = Connection::open_with_flags(
            dir.join("queue.db"),
            rusqlite::OpenFlags::default() | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        sql.busy_timeout(Duration::from_millis(500))?;
        let mode: String = sql.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        if mode != "wal" {
            return Err("WAL required".into());
        }
        sql.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA synchronous=NORMAL;
            PRAGMA temp_store=MEMORY; PRAGMA wal_autocheckpoint=512;
            PRAGMA journal_size_limit=2097152; PRAGMA max_page_count=32768;",
        )?;
        let tx = sql.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => tx.execute_batch(include_str!("schema.sql"))?,
            1 => (),
            _ => return Err("unsupported telemetry schema".into()),
        }
        tx.commit()?;
        let mut db = Self {
            sql,
            lease,
            dir,
            keys,
            stats,
            encoder: Encoder::new(),
            live: Live::default(),
        };
        db.sweep(true)?;
        Ok(db)
    }

    pub fn commit(&mut self, mut batch: Batch) -> Result<bool> {
        let owner = self.lease.slot;
        let now = signals::now();
        let keys = self.keys;
        let mut requests = Vec::new();
        // Finish potentially expensive encoding before taking the cross-process
        // write lock. Only the stripped copy is an SQL parameter.
        for spans in &mut batch.finished {
            if let Some(route) = keys.traces {
                let live = live_copy(spans);
                let bytes = wire::encode_buffer(spans, wire::identity());
                requests.push((Signal::Trace, route, bytes, live));
            }
            if let Some(route) = keys.logs
                && let Some(body) = self.encoder.logs(spans, Vec::new())
            {
                requests.push((Signal::Logs, route, body, None));
            }
            if let Some(route) = keys.metrics {
                requests.push((Signal::Metrics, route, self.encoder.metrics(spans), None));
            }
        }
        // A business event is a log only. It must never increment operation counters
        // or produce a phantom span, even for a batch containing no lifecycle events.
        if let Some(route) = keys.logs
            && !batch.logs.is_empty()
            && let Some(body) = self.encoder.logs(&[], std::mem::take(&mut batch.logs))
        {
            requests.push((Signal::Logs, route, body, None));
        }
        let send = !requests.is_empty();
        let tx = self
            .sql
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if keys.traces.is_some() || keys.logs.is_some() {
            checkpoint(&tx, owner, &batch)?;
        }
        let mut live_rows = Vec::new();
        for (signal, route, bytes, live) in requests {
            let id = enqueue(&tx, owner, signal, &route, now, &bytes)?;
            if let Some(body) = live {
                live_rows.push((id, body));
            }
        }
        let removed = if send { trim(&tx)? } else { 0 };
        tx.commit()?;
        for (id, body) in live_rows {
            self.live.insert(id, body);
        }
        self.stats.evicted_batches.add(removed);
        Ok(send)
    }

    pub fn head(&mut self, key: Route) -> Result<Head> {
        let now = signals::now();
        let mut query = self.sql.prepare_cached(
            "SELECT id,retry_at,body FROM outbox
            WHERE owner=? AND route=? AND created>=? ORDER BY id LIMIT 1",
        )?;
        let row = query
            .query_row(
                params![self.lease.slot, key, now.saturating_sub(TTL)],
                |r| {
                    let id: i64 = r.get(0)?;
                    let retry_at: u64 = r.get(1)?;
                    if retry_at > now {
                        return Ok(Head::Wait(Duration::from_nanos(retry_at - now)));
                    }
                    let body = if self.keys.traces == Some(key) {
                        self.live.take(id)
                    } else {
                        None
                    };
                    Ok(Head::Batch(
                        id,
                        match body {
                            Some(b) => b,
                            None => r.get(2)?,
                        },
                    ))
                },
            )
            .optional()?;
        Ok(row.unwrap_or(Head::Empty))
    }

    pub fn settle(&mut self, key: Route, id: i64, retry: Option<Duration>) -> Result<()> {
        if let Some(delay) = retry {
            let at = signals::now().saturating_add(delay.as_nanos().min(TTL as u128) as u64);
            self.sql.execute(
                "UPDATE outbox SET retry_at=? WHERE owner=? AND route=? AND id=?",
                params![at, self.lease.slot, key, id],
            )?;
        } else {
            self.sql.execute(
                "DELETE FROM outbox WHERE owner=? AND route=? AND id=?",
                params![self.lease.slot, key, id],
            )?;
        }
        Ok(())
    }
}

fn live_copy(spans: &mut Vec<Span>) -> Option<Vec<u8>> {
    if !spans
        .iter()
        .any(|s| s.attributes.iter().any(|a| a.key.starts_with("langfuse.")))
    {
        return None;
    }
    let body = wire::encode_buffer(spans, wire::identity());
    for span in spans {
        let before = span.attributes.len();
        span.attributes.retain(|a| !a.key.starts_with("langfuse."));
        if before != span.attributes.len() {
            span.attributes
                .push(wire::text("codeagent.body.omitted", "persistence"));
        }
    }
    Some(body)
}

// One transaction covers both sides of the transition. A restart can see an
// unfinished operation or its committed signal batches, never both.
fn checkpoint(tx: &Transaction<'_>, owner: i64, batch: &Batch) -> Result<()> {
    use std::collections::HashMap;
    let mut insert = tx.prepare_cached(
        "INSERT INTO open_spans(owner,trace,span,observed,body) VALUES(?,?,?,?,?)",
    )?;
    let mut remove =
        tx.prepare_cached("DELETE FROM open_spans WHERE owner=? AND trace=? AND span=?")?;
    let mut latest = HashMap::<&[u8], u64>::new();
    // Most short operations start and finish within one commit window.
    // There is no need to write and delete their start records.
    let mut pending: HashMap<_, _> = batch
        .starts
        .iter()
        .map(|s| ((&s.trace_id, &s.span_id), s))
        .collect();
    for s in batch.finished.iter().flatten() {
        if pending.remove(&(&s.trace_id, &s.span_id)).is_none() {
            remove.execute(params![owner, s.trace_id, s.span_id])?;
        }
    }
    for s in pending.into_values() {
        insert.execute(params![
            owner,
            s.trace_id,
            s.span_id,
            s.start_time_unix_nano,
            s.encode_to_vec()
        ])?;
    }
    for s in batch.starts.iter().chain(batch.finished.iter().flatten()) {
        let at = latest.entry(&s.trace_id).or_default();
        *at = (*at).max(s.start_time_unix_nano).max(s.end_time_unix_nano);
    }
    let mut mark = tx.prepare_cached(
        "UPDATE open_spans SET observed=? WHERE owner=? AND trace=? AND observed<?",
    )?;
    for (trace, at) in latest {
        mark.execute(params![at, owner, trace, at])?;
    }
    Ok(())
}
