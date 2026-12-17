//! Local handoff for paired devices. The activation is scoped to one host boot and
//! device credential. Work-item execution and ordinary recovery share a transaction.
use agent_runtime_contracts::services::execution_and_scheduling::RecoveryError as Error;
use core_runtime_services::recovery::work_item_turn;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use crate::journal::Journal;

type BindingGuard = dyn Fn(&str, &str, &str) -> bool + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct WorkItems {
    enabled: Arc<AtomicBool>,
    guard: Arc<OnceLock<Arc<BindingGuard>>>,
    availability: Arc<
        OnceLock<Arc<dyn Fn(&dyn std::any::Any) -> Option<String> + Send + Sync>>,
    >,
    writes: Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
}

pub(crate) struct Grant {
    id: String,
    session: String,
    workspace: String,
    title: String,
    revision: i64,
    activation: String,
    digest: String,
    boot: String,
}

/// Keep the old activation current through the actual approval decision or abort.
pub struct MutationLease(WorkItems, String);

impl MutationLease {
    pub(crate) fn new(items: WorkItems, session: String) -> Self {
        {
            let mut writes = items.writes.lock().unwrap_or_else(|e| e.into_inner());
            *writes.entry(session.clone()).or_default() += 1;
        }
        Self(items, session)
    }
}

impl Drop for MutationLease {
    fn drop(&mut self) {
        let mut writes = self.0.writes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = writes.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                writes.remove(&self.1);
            }
        }
    }
}

fn unavailable(_: rusqlite::Error) -> Error {
    Error::Unavailable
}

pub(crate) fn init(db: &Connection) -> Result<WorkItems, rusqlite::Error> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS local_work_items (
        id TEXT PRIMARY KEY,session TEXT NOT NULL UNIQUE,workspace TEXT NOT NULL,title TEXT NOT NULL,
        revision INTEGER NOT NULL,activation TEXT NOT NULL UNIQUE,digest TEXT NOT NULL,boot TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS local_work_requests (
            session TEXT NOT NULL,request_key TEXT NOT NULL,activation TEXT NOT NULL,
            body_digest TEXT NOT NULL,submission TEXT NOT NULL,
            PRIMARY KEY(session,request_key),UNIQUE(session,submission));
        CREATE TABLE IF NOT EXISTS local_work_effects (
            session TEXT NOT NULL,activation TEXT NOT NULL,run TEXT NOT NULL,call TEXT NOT NULL,
            operation_digest TEXT NOT NULL,PRIMARY KEY(session,run,call));")?;
    let active: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM local_work_items)", [], |r| {
        r.get(0)
    })?;
    Ok(WorkItems {
        enabled: Arc::new(AtomicBool::new(active)),
        ..Default::default()
    })
}

pub(crate) fn grant(db: &Connection, sid: &str) -> Result<Option<Grant>, Error> {
    db.query_row(
        "SELECT id,session,workspace,title,revision,activation,digest,boot
         FROM local_work_items WHERE session=?",
        [sid],
        |r| {
            Ok(Grant {
                id: r.get(0)?,
                session: r.get(1)?,
                workspace: r.get(2)?,
                title: r.get(3)?,
                revision: r.get(4)?,
                activation: r.get(5)?,
                digest: r.get(6)?,
                boot: r.get(7)?,
            })
        },
    )
    .optional()
    .map_err(unavailable)
}

pub(crate) fn snapshot(db: &Connection, item: &Grant) -> Result<Value, Error> {
    let last = db
        .query_row(
            "SELECT i.submission,i.run,i.phase FROM inputs i
         JOIN local_work_requests r USING(session,submission)
         WHERE i.session=? ORDER BY i.seq DESC LIMIT 1",
            [&item.session],
            |r| {
                Ok(json!({
                    "submission":r.get::<_,String>(0)?,
                    "run":r.get::<_,Option<String>>(1)?,
                    "phase":r.get::<_,String>(2)?
                }))
            },
        )
        .optional()
        .map_err(unavailable)?;
    Ok(json!({
        "id":item.id, "session_id":item.session,"title":item.title,
        "revision":item.revision, "execution":last
    }))
}

impl Journal {
    pub fn check_actor(&self, session: &str, workspace: &str, digest: &str) -> Result<(), Error> {
        let guard = self.work_items.guard.get().ok_or(Error::Unavailable)?;
        if !guard(session, workspace, digest) {
            return Err(Error::UnsafeResume);
        }
        Ok(())
    }

    pub(crate) fn resolve_binding(
        &self,
        item: &Grant,
        activation: &str,
        digest: &str,
    ) -> Result<(), Error> {
        if item.activation != activation || item.digest != digest || item.boot != self.boot {
            return Err(Error::StaleAttempt);
        }
        self.check_actor(&item.session, &item.workspace, digest)
    }

    fn issued(&self, db: &Connection, sid: &str, digest: &str) -> Result<Value, Error> {
        let item = grant(db, sid)?.ok_or(Error::Unavailable)?;
        self.resolve_binding(&item, &item.activation, digest)?;
        let mut view = snapshot(db, &item)?;
        view["activation"] = Value::String(item.activation);
        Ok(view)
    }

    // WebSocket command frames do not carry a per-operation activation.
    pub fn requires_activation(&self, session: &str) -> Result<bool, Error> {
        if !self.work_items.enabled.load(Ordering::Acquire) {
            return Ok(false);
        }
        self.transaction(|db| Ok(grant(db, session)?.is_some()))
    }

    pub fn work_items_enabled(&self) -> bool {
        self.work_items.enabled.load(Ordering::Acquire)
    }

    pub fn set_work_item_guard(
        &self,
        guard: impl Fn(&str, &str, &str) -> bool + Send + Sync + 'static,
    ) -> bool {
        self.work_items.guard.set(Arc::new(guard)).is_ok()
    }

    /// The handshake needs to inspect request headers, which belong to the host.
    /// The host installs that check once; the journal keeps the method shape that
    /// existing callers use.
    pub fn set_work_item_availability(
        &self,
        check: impl Fn(&dyn std::any::Any) -> Option<String> + Send + Sync + 'static,
    ) -> bool {
        self.work_items.availability.set(Arc::new(check)).is_ok()
    }

    pub fn work_items_available(&self, headers: &dyn std::any::Any) -> bool {
        self.work_items
            .availability
            .get()
            .and_then(|extract| extract(headers))
            .is_some_and(|digest| self.check_actor("", "", &digest).is_ok())
    }

    pub(crate) fn register_item(
        &self,
        digest: &str,
        session: &str,
        workspace: &str,
        title: &str,
    ) -> Result<Value, Error> {
        self.transaction(|db| {
            self.check_actor(session, workspace, digest)?;
            // Session creation publishes an ID before this transaction. A session
            // that already admitted unrelated input must never become managed.
            let count = db
                .execute(
                    "INSERT INTO local_work_items
                 SELECT hex(randomblob(16)),?1,?2,?3,1,hex(randomblob(16)),?4,?5
                 WHERE NOT EXISTS (SELECT 1 FROM inputs WHERE session=?1)",
                    params![session, workspace, title, digest, self.boot],
                )
                .map_err(unavailable)?;
            if count != 1 {
                return Err(Error::StaleAttempt);
            }
            self.work_items.enabled.store(true, Ordering::Release);
            self.issued(db, session, digest)
        })
    }

    pub(crate) fn transfer(
        &self,
        digest: &str,
        id: &str,
        sid: &str,
        revision: i64,
    ) -> Result<Value, Error> {
        self.transaction(|db| {
            let item = grant(db, sid)?.ok_or(Error::InvalidOperation)?;
            if item.id != id || item.revision != revision || revision == i64::MAX {
                return Err(Error::StaleAttempt);
            }
            self.check_actor(sid, &item.workspace, digest)?;
            if self
                .work_items
                .writes
                .lock()
                .map_err(|_| Error::Unavailable)?
                .contains_key(sid)
            {
                return Err(Error::StaleAttempt);
            }
            let count = db
                .execute(
                    "UPDATE local_work_items SET revision=revision+1,activation=hex(randomblob(16)),digest=?,boot=?
                     WHERE id=? AND session=? AND revision=? AND activation=?",
                    params![digest, self.boot, id, sid, revision, item.activation],
                )
                .map_err(unavailable)?;
            if count != 1 {
                return Err(Error::StaleAttempt);
            }
            self.issued(db, sid, digest)
        })
    }

    pub(crate) fn check_work_item_execution(
        &self,
        db: &Connection,
        sid: &str,
        sub: &str,
    ) -> Result<(), Error> {
        if !self.work_items.enabled.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(item) = grant(db, sid)? else {
            return Ok(());
        };
        let activation: String = db
            .query_row(
                "SELECT activation FROM local_work_requests WHERE session=? AND submission=?",
                params![sid, sub],
                |r| r.get(0),
            )
            .optional()
            .map_err(unavailable)?
            .ok_or(Error::StaleAttempt)?;
        self.resolve_binding(&item, &activation, &item.digest)
    }

    pub(crate) fn report_execution(
        &self,
        db: &Connection,
        session: &str,
        submission: &str,
        restoring: bool,
    ) -> Result<(), Error> {
        if !self.work_items.enabled.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(item) = grant(db, session)? else {
            return Ok(());
        };
        // A paired device grant can never be replayed under a launcher identity.
        if restoring {
            return Err(Error::UnsafeResume);
        }
        let turn = work_item_turn().ok_or(Error::UnsafeResume)?;
        if turn.session != session {
            return Err(Error::UnsafeResume);
        }
        self.resolve_binding(&item, &turn.activation, &turn.credential_digest)?;
        let count = db
            .execute(
                "INSERT INTO local_work_requests VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![
                    session,
                    turn.request_id,
                    turn.activation,
                    turn.body_digest,
                    submission
                ],
            )
            .map_err(unavailable)?;
        if count != 1 {
            return Err(Error::StaleAttempt);
        }
        Ok(())
    }

    pub fn admit_effect(
        &self,
        sid: &str,
        run: &str,
        call: &str,
        name: &str,
        args: &Value,
    ) -> bool {
        self.transaction(|db| {
            self.check_effect_grant(db, sid, run)?;
            if !self.work_items.enabled.load(Ordering::Acquire) {
                return Ok(());
            }
            let Some(item) = grant(db, sid)? else {
                return Ok(());
            };
            let activation: String = db
                .query_row(
                    "SELECT r.activation FROM local_work_requests r JOIN inputs i USING(session,submission)
                     WHERE i.session=? AND i.run=? AND i.boot=? AND i.phase='running'",
                    params![sid, run, self.boot],
                    |r| r.get(0),
                )
                .optional()
                .map_err(unavailable)?
                .ok_or(Error::StaleAttempt)?;
            self.resolve_binding(&item, &activation, &item.digest)?;
            let operation = serde_json::to_vec(&(name, args)).map_err(|_| Error::InvalidOperation)?;
            let digest = format!("{:x}", Sha256::digest(operation));
            let count = db
                .execute(
                    "INSERT INTO local_work_effects VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",
                    params![sid, activation, run, call, digest],
                )
                .map_err(unavailable)?;
            if count != 1 {
                return Err(Error::StaleAttempt);
            }
            Ok(())
        })
        .is_ok()
    }

    /// The read route carries the work-item id, which is not the session id.
    pub fn work_item_by_id(&self, id: &str) -> Result<Option<Value>, Error> {
        self.transaction(|db| {
            let Some(session) = db
                .query_row(
                    "SELECT session FROM local_work_items WHERE id=? LIMIT 1",
                    [id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(unavailable)?
            else {
                return Ok(None);
            };
            Ok(grant(db, &session)?
                .map(|item| snapshot(db, &item))
                .transpose()?)
        })
    }

    pub fn work_item_request(
        &self,
        session: &str,
        activation: &str,
        digest: &str,
        key: &str,
    ) -> Result<Option<Value>, Error> {
        self.transaction(|db| {
            let current = grant(db, session)?.ok_or(Error::StaleAttempt)?;
            self.resolve_binding(&current, activation, digest)?;
            Ok(db
                .query_row(
                    "SELECT activation,body_digest,submission FROM local_work_requests
                     WHERE session=? AND request_key=?",
                    params![session, key],
                    |r| {
                        Ok(json!({
                            "activation":r.get::<_,String>(0)?,
                            "body_digest":r.get::<_,String>(1)?,
                            "submission":r.get::<_,String>(2)?,
                        }))
                    },
                )
                .optional()
                .map_err(unavailable)?)
        })
    }
}

#[cfg(test)]
#[path = "../tests/unit/work_items.rs"]
mod tests;
