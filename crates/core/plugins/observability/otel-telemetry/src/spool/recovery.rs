//! Recover stale leases, preserving the producing build, trace context and
//! destination. Never project a synthetic metric delta for an unfinished span.
use super::{
    Result, Route,
    db::{Db, TTL, enqueue, trim},
    lease::Lease,
};
use crate::{
    export::Signal,
    signals::{self, Encoder},
    wire::{self, OpenSpan, Span},
};
use prost::Message;
use rusqlite::{Transaction, TransactionBehavior, params};

impl Db {
    pub fn sweep(&mut self, startup: bool) -> Result<bool> {
        let slot = self.lease.slot;
        let tx = self
            .sql
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cutoff = signals::now().saturating_sub(TTL);
        let mut removed = tx.execute("DELETE FROM outbox WHERE created<?", [cutoff])?;
        let owners = tx
            .prepare("SELECT slot FROM writers")?
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut recovered = 0;
        for old in owners {
            // We already hold our own lock. All other leases require a positive
            // lock acquisition, even if the writer has been quiet for hours.
            let _guard = if old == slot {
                if !startup {
                    continue;
                }
                None
            } else if let Some(lock) = Lease::claim(&self.dir, old)? {
                Some(lock)
            } else {
                continue;
            };
            recovered += restore(&tx, old, cutoff, &mut removed)?;
            // A restart typically reuses the same slot and routes. Avoid
            // rewriting the entire offline queue in that common case.
            if old == slot {
                tx.execute(
                    "UPDATE outbox SET owner=0 WHERE owner=? AND route NOT IN (?,?,?)",
                    params![
                        old,
                        self.keys.traces.unwrap_or_default(),
                        self.keys.logs.unwrap_or_default(),
                        self.keys.metrics.unwrap_or_default()
                    ],
                )?;
            } else {
                tx.execute("UPDATE outbox SET owner=0 WHERE owner=?", [old])?;
            }
            tx.execute("DELETE FROM writers WHERE slot=?", [old])?;
        }
        if startup {
            tx.execute(
                "INSERT INTO writers(slot,traces,logs,resource,scope) VALUES(?,?,?,?,?)",
                params![
                    slot,
                    self.keys.traces,
                    self.keys.logs,
                    self.encoder.id.0.encode_to_vec(),
                    self.encoder.id.1.encode_to_vec()
                ],
            )?;
        }
        let mut claimed = 0;
        for key in [self.keys.traces, self.keys.logs, self.keys.metrics]
            .into_iter()
            .flatten()
        {
            claimed += tx.execute(
                "UPDATE outbox SET owner=? WHERE owner=0 AND route=?",
                params![slot, key],
            )?;
        }
        removed += trim(&tx)?;
        tx.commit()?;
        self.stats.evicted_batches.add(removed);
        self.stats.recovered_spans.add(recovered);
        Ok(claimed > 0)
    }
}

fn restore(tx: &Transaction<'_>, slot: i64, cutoff: u64, removed: &mut usize) -> Result<usize> {
    let (traces, logs, resource, scope): (Option<Route>, Option<Route>, Vec<u8>, Vec<u8>) = tx
        .query_row(
            "SELECT traces,logs,resource,scope FROM writers WHERE slot=?",
            [slot],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let encoder = Encoder {
        id: (
            Message::decode(resource.as_slice())?,
            Message::decode(scope.as_slice())?,
        ),
        start: 0,
    };
    // Reuse freed pages as we recover. Holding all the old checkpoints and
    // both new signal queues at once can exhaust the database page limit.
    tx.execute(
        "DELETE FROM open_spans WHERE owner=? AND observed<?",
        params![slot, cutoff],
    )?;
    let mut query = tx.prepare(
        "DELETE FROM open_spans WHERE (owner,trace,span) IN (
        SELECT owner,trace,span FROM open_spans WHERE owner=? LIMIT 64
    ) RETURNING observed,body",
    )?;
    let mut count = 0;
    loop {
        let mut batch = Vec::with_capacity(64);
        let mut latest = 0;
        let mut rows = query.query([slot])?;
        while let Some(r) = rows.next()? {
            let seen: u64 = r.get(0)?;
            latest = latest.max(seen);
            batch.push(OpenSpan::interrupted(
                Span::decode(r.get_ref(1)?.as_blob()?)?,
                seen,
            ));
        }
        if batch.is_empty() {
            break;
        }
        count += batch.len();
        if let Some(route) = &logs
            && let Some(body) = encoder.logs(&batch, Vec::new())
        {
            enqueue(tx, 0, Signal::Logs, route, latest, &body)?;
        }
        if let Some(route) = &traces {
            let mut id = encoder.id.clone();
            id.0.attributes.retain(|a| a.key != "service.instance.id");
            enqueue(
                tx,
                0,
                Signal::Trace,
                route,
                latest,
                &wire::encode_with(batch, id),
            )?;
        }
        *removed += trim(tx)?;
    }
    Ok(count)
}
