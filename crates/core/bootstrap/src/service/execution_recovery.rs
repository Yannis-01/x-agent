//! 受理确认、执行许可及工具证据共用事务边界。只有未交给 Loop 的输入能自动重放。
use agent_runtime_contracts::execution_and_scheduling::{
    RecoveryKey as Key, RecoveryOperation as Op, RecoveryPhase as Phase, RecoveryReceipt,
    RunAgentRequest, SubmissionId, ToolEvidence,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRecoveryApi, AgentRuntimeService, RecoveryError as Error,
};
use core_contracts::SessionId;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

type JournalState = (String, String, Option<String>, String, bool);
const WINDOW: i64 = 1800;
fn unavailable(_: rusqlite::Error) -> Error {
    Error::Unavailable
}

#[derive(Clone)]
pub(crate) struct Journal {
    db: Arc<Mutex<Connection>>,
    boot: String,
    window: i64,
}

impl Journal {
    pub(super) fn open(dir: &Path) -> io::Result<Self> {
        let window = match std::fs::read(dir.join("host.json")) {
            Ok(bytes) => {
                let config: serde_json::Value = serde_json::from_slice(&bytes)?;
                match config.pointer("/recovery/max_auto_resume_age_seconds") {
                    None => WINDOW,
                    Some(value) => value
                        .as_i64()
                        .filter(|age| (60..=86_400).contains(age))
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidInput, "invalid recovery window")
                        })?,
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => WINDOW,
            Err(err) => return Err(err),
        };
        let path = dir.join("execution-recovery.db");
        let mut file = std::fs::OpenOptions::new();
        file.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        file.open(&path)?;
        let db = Connection::open(path).map_err(io::Error::other)?;
        db.busy_timeout(Duration::from_secs(3))
            .map_err(io::Error::other)?;
        db.execute_batch("PRAGMA synchronous=FULL;
             PRAGMA secure_delete=ON;
             CREATE TABLE IF NOT EXISTS inputs( seq INTEGER PRIMARY KEY, session TEXT NOT NULL, submission TEXT NOT NULL, attempt INTEGER NOT NULL, boot TEXT NOT NULL, phase TEXT NOT NULL, run TEXT, workspace TEXT NOT NULL, payload BLOB, created INTEGER NOT NULL DEFAULT (unixepoch()), delivered INTEGER NOT NULL,
             UNIQUE(session,submission));
             CREATE TABLE IF NOT EXISTS evidence(session TEXT, submission TEXT, attempt INTEGER, run TEXT, call TEXT, state TEXT NOT NULL, PRIMARY KEY(session,submission,attempt,run,call));
             CREATE INDEX IF NOT EXISTS pending ON inputs(phase,workspace);").map_err(io::Error::other)?;
        let boot = db
            .query_row("SELECT hex(randomblob(16))", [], |r| r.get(0))
            .map_err(io::Error::other)?;
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            boot,
            window,
        })
    }

    fn transaction<T>(&self, f: impl FnOnce(&Connection) -> Result<T, Error>) -> Result<T, Error> {
        let mut db = self.db.lock().map_err(|_| Error::Unavailable)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let value = f(&tx)?;
        tx.commit().map_err(unavailable)?;
        Ok(value)
    }

    // 不在 SQLite 事务中调用执行器。领取后掉电仍可认领，开始执行后不可重投。
    fn candidates(&self) -> Result<Vec<Key>, Error> {
        self.transaction(|db| {
            db.execute(
                "UPDATE inputs SET phase='needs_review',payload=NULL,boot=''
                 WHERE boot<>? AND (phase IN ('running','consumed') OR (phase='queued' AND payload IS NULL))",
                [&self.boot],
            ).map_err(unavailable)?;
            db.execute(
                "UPDATE inputs SET phase='pending_manual',boot=''
                 WHERE boot<>? AND phase='queued' AND created NOT BETWEEN unixepoch()-? AND unixepoch()",
                params![self.boot, self.window],
            )
            .map_err(unavailable)?;
            let mut q = db
                .prepare(
                    "SELECT session,submission,attempt FROM inputs
             WHERE phase='queued'
             AND boot<>?
             ORDER BY seq",
                )
                .map_err(unavailable)?;
            q.query_map([&self.boot], |r| {
                Ok(Key {
                    session_id: SessionId::new(r.get::<_, String>(0)?),
                    submission_id: SubmissionId::new(r.get::<_, String>(1)?),
                    attempt: r.get(2)?,
                })
            })
            .map_err(unavailable)?
            .collect::<Result<_, _>>()
            .map_err(unavailable)
        })
    }

    fn request(&self, key: &Key) -> Result<RunAgentRequest, Error> {
        let bytes: Vec<u8> = self.transaction(|db| {
            db.query_row(
                "SELECT payload FROM inputs
             WHERE session=?
             AND submission=?
             AND attempt=?
             AND boot=?
             AND phase='queued'
             AND delivered=0",
                params![
                    key.session_id.to_string(),
                    key.submission_id.to_string(),
                    key.attempt,
                    self.boot
                ],
                |r| r.get(0),
            )
            .map_err(unavailable)
        })?;
        let req: RunAgentRequest =
            serde_json::from_slice(&bytes).map_err(|_| Error::UnsafeResume)?;
        if req.session_id != key.session_id {
            return Err(Error::UnsafeResume);
        }
        Ok(req)
    }

    pub(super) async fn resume(&self, service: &AgentRuntimeService) -> io::Result<()> {
        for key in self
            .candidates()
            .map_err(|_| io::Error::other("read recovery journal"))?
        {
            let ticket = match self.apply(Op::Claim { key }) {
                Ok(r) => r.key,
                Err(Error::StaleAttempt | Error::UnsafeResume) => continue,
                Err(_) => return Err(io::Error::other("claim recovery input")),
            };
            let accepted = match self.request(&ticket) {
                Ok(req) => core_runtime_services::recovery::with_claim(
                    ticket.clone(),
                    core_runtime_services::llm::with_model_route_principal(
                        Some(core_runtime_services::http_server::RequestPrincipal::Launcher),
                        service.api.run_agent(req),
                    ),
                )
                .await
                .is_ok(),
                Err(_) => false,
            };
            if !accepted {
                self.apply(Op::Checkpoint {
                    key: ticket,
                    phase: Phase::NeedsReview,
                    run_id: None,
                })
                .map_err(|_| io::Error::other("suspend recovery input"))?;
            }
        }
        Ok(())
    }
}

fn blocked(db: &Connection, workspace: &str) -> Result<bool, Error> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM inputs
             WHERE workspace=?
             AND phase='needs_review')",
        [workspace],
        |r| r.get(0),
    )
    .map_err(unavailable)
}

impl AgentRecoveryApi for Journal {
    fn admit(
        &self,
        request: &RunAgentRequest,
        submission: &SubmissionId,
        workspace: Option<&str>,
        resumable: bool,
        claim: Option<&Key>,
    ) -> Result<Key, Error> {
        let session = request.session_id.to_string();
        let workspace = workspace
            .map(str::to_owned)
            .unwrap_or_else(|| format!("session:{session}"));
        let payload = if resumable {
            Some(serde_json::to_vec(request).map_err(|_| Error::InvalidOperation)?)
        } else {
            None
        };
        self.transaction(|db| {
            if blocked(db, &workspace)? {
                return Err(Error::UnsafeResume);
            }
            if let Some(key) = claim {
                if key.session_id != request.session_id
                    || key.submission_id != *submission
                    || payload.is_none()
                {
                    return Err(Error::StaleAttempt);
                }
                let saved: Option<Vec<u8>> = db
                    .query_row(
                        "SELECT payload FROM inputs
             WHERE session=?
             AND submission=?
             AND attempt=?
             AND boot=?
             AND phase='queued'
             AND delivered=0
             AND workspace=?",
                        params![
                            session,
                            submission.to_string(),
                            key.attempt,
                            self.boot,
                            workspace
                        ],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(unavailable)?;
                let saved = saved.ok_or(Error::StaleAttempt)?;
                let admitted: RunAgentRequest =
                    serde_json::from_slice(&saved).map_err(|_| Error::UnsafeResume)?;
                if &admitted != request {
                    return Err(Error::UnsafeResume);
                }
                let updated = db
                    .execute(
                        "UPDATE inputs
             SET delivered=1
             WHERE session=?
             AND submission=?
             AND attempt=?
             AND boot=?
             AND delivered=0",
                        params![session, submission.to_string(), key.attempt, self.boot],
                    )
                    .map_err(unavailable)?;
                return if updated == 1 {
                    Ok(key.clone())
                } else {
                    Err(Error::StaleAttempt)
                };
            }
            let inserted = db
                .execute(
                    "INSERT INTO inputs(session,submission,attempt,boot,phase,workspace,payload,delivered)
             VALUES(?,?,1,?,'queued',?,?,1)
             ON CONFLICT(session,submission) DO NOTHING",
                    params![
                        session,
                        submission.to_string(),
                        self.boot,
                        workspace,
                        payload
                    ],
                )
                .map_err(unavailable)?;
            if inserted != 1 {
                return Err(Error::StaleAttempt);
            }
            Ok(Key {
                session_id: request.session_id.clone(),
                submission_id: submission.clone(),
                attempt: 1,
            })
        })
    }

    fn owned(&self, session: &SessionId, submission: &SubmissionId) -> Result<Option<Key>, Error> {
        let db = self.db.lock().map_err(|_| Error::Unavailable)?;
        let row: Option<(String, u64)> = db
            .query_row(
                "SELECT boot,attempt FROM inputs WHERE session=? AND submission=?",
                params![session.to_string(), submission.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(unavailable)?;
        match row {
            None => Ok(None),
            Some((owner, attempt)) if owner == self.boot => Ok(Some(Key {
                session_id: session.clone(),
                submission_id: submission.clone(),
                attempt,
            })),
            _ => Err(Error::StaleAttempt),
        }
    }

    fn protects(&self, session: &SessionId) -> Result<bool, Error> {
        self.db
            .lock()
            .map_err(|_| Error::Unavailable)?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM inputs
             WHERE session=?
             AND phase NOT IN ('finished','cancelled'))",
                [session.to_string()],
                |r| r.get(0),
            )
            .map_err(unavailable)
    }
    fn apply(&self, op: Op) -> Result<RecoveryReceipt, Error> {
        let key = match &op {
            Op::Claim { key } | Op::Checkpoint { key, .. } | Op::Reconcile { key, .. } => {
                key.clone()
            }
        };
        let session = key.session_id.to_string();
        let sub = key.submission_id.to_string();
        self.transaction(|db| {
            let (owner, old, run, workspace, delivered): JournalState = db
                .query_row(
                    "SELECT boot,phase,run,workspace,delivered FROM inputs
             WHERE session=?
             AND submission=?
             AND attempt=?",
                    params![session, sub, key.attempt],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .map_err(unavailable)?
                .ok_or(Error::StaleAttempt)?;
            if matches!(op, Op::Claim { .. }) {
                if owner == self.boot {
                    return Err(Error::StaleAttempt);
                }
                if old != "queued" || blocked(db, &workspace)? {
                    return Err(Error::UnsafeResume);
                }
                let updated = db
                    .execute(
                        "UPDATE inputs
             SET attempt=attempt+1,boot=?,delivered=0
             WHERE session=?
             AND submission=?
             AND attempt=?
             AND phase='queued'
             AND boot<>?
             AND payload IS NOT NULL
             AND created BETWEEN unixepoch()-?
             AND unixepoch()",
                        params![self.boot, session, sub, key.attempt, self.boot, self.window],
                    )
                    .map_err(unavailable)?;
                if updated != 1 {
                    return Err(Error::UnsafeResume);
                }
                return Ok(RecoveryReceipt {
                    key: Key {
                        attempt: key.attempt + 1,
                        ..key
                    },
                    phase: Phase::Queued,
                });
            }
            if owner != self.boot {
                return Err(Error::StaleAttempt);
            }
            let outstanding = || {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM evidence
             WHERE session=?
             AND submission=?
             AND attempt=?
             AND state IN ('started','unknown'))",
                    params![session, sub, key.attempt],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(unavailable)
            };
            let (phase, run) = match op {
                Op::Checkpoint { phase, run_id, .. } => {
                    let id = run_id.map(|id| id.to_string());
                    if run.is_some() && run != id {
                        return Err(Error::StaleAttempt);
                    }
                    match (old.as_str(), phase) {
                        ("queued", Phase::Queued) if id.is_none() => {
                            return Ok(RecoveryReceipt { key, phase });
                        }
                        ("queued", Phase::Running | Phase::Consumed)
                            if id.is_some() && delivered && !blocked(db, &workspace)? => {}
                        ("queued", Phase::Cancelled | Phase::NeedsReview) if id.is_none() => {}
                        (
                            "running" | "consumed",
                            Phase::Waiting
                            | Phase::Finished
                            | Phase::Cancelled
                            | Phase::NeedsReview,
                        ) => {}
                        ("waiting", Phase::Cancelled | Phase::NeedsReview) => {}
                        ("needs_review", _) => return Err(Error::UnsafeResume),
                        _ => return Err(Error::InvalidOperation),
                    }
                    (
                        if outstanding()? {
                            Phase::NeedsReview
                        } else {
                            phase
                        },
                        id,
                    )
                }
                Op::Reconcile {
                    run_id,
                    call_id,
                    evidence,
                    ..
                } => {
                    let id = run_id.to_string();
                    if run.as_ref() != Some(&id)
                        || !matches!(old.as_str(), "running" | "needs_review")
                    {
                        return Err(Error::StaleAttempt);
                    }
                    if call_id.trim().is_empty() {
                        return Err(Error::InvalidOperation);
                    }
                    let state = match evidence {
                        ToolEvidence::Started => "started",
                        ToolEvidence::Completed => "completed",
                        ToolEvidence::Unknown => "unknown",
                        ToolEvidence::NotExecuted => "not_executed",
                    };
                    let changed = if evidence == ToolEvidence::Started {
                        if old != "running" || blocked(db, &workspace)? {
                            return Err(Error::UnsafeResume);
                        }
                        db.execute(
                            "INSERT INTO evidence(session,submission,attempt,run,call,state)
             VALUES(?,?,?,?,?,'started')
             ON CONFLICT DO NOTHING",
                            params![session, sub, key.attempt, id, call_id],
                        )
                    } else {
                        db.execute(
                            "UPDATE evidence
             SET state=?
             WHERE session=?
             AND submission=?
             AND attempt=?
             AND run=?
             AND call=?
             AND (state='started' OR (state='unknown'
             AND ? IN ('completed','not_executed')))",
                            params![state, session, sub, key.attempt, id, call_id, state],
                        )
                    }
                    .map_err(unavailable)?;
                    if changed != 1 {
                        return Err(Error::StaleAttempt);
                    }
                    (
                        if evidence == ToolEvidence::Unknown || old == "needs_review" {
                            Phase::NeedsReview
                        } else {
                            Phase::Running
                        },
                        run,
                    )
                }
                Op::Claim { .. } => unreachable!(),
            };
            let state = match phase {
                Phase::Running => "running",
                Phase::Consumed => "consumed",
                Phase::Waiting => "waiting",
                Phase::Finished => "finished",
                Phase::Cancelled => "cancelled",
                Phase::NeedsReview => "needs_review",
                Phase::Queued => return Err(Error::InvalidOperation),
            };
            db.execute(
                "UPDATE inputs
             SET phase=?,run=?,payload=NULL
             WHERE session=?
             AND submission=?
             AND attempt=?
             AND boot=?",
                params![state, run, session, sub, key.attempt, self.boot],
            )
            .map_err(unavailable)?;
            Ok(RecoveryReceipt { key, phase })
        })
    }
}

/// 超过时限的未执行输入仍有完整私有载荷。一次确认只允许重新排队一条，不能重放已启动的任务。
pub(crate) fn manual_resume(
    dir: &Path,
    workspace: &str,
    revision: u64,
) -> io::Result<serde_json::Value> {
    if !dir.join("execution-recovery.db").is_file() || workspace.trim().is_empty() {
        return Err(io::Error::other("recovery journal or workspace missing"));
    }
    let _guard = super::lock_data_dir(dir)?;
    let mut db = Connection::open_with_flags(
        dir.join("execution-recovery.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .map_err(io::Error::other)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    if blocked(&tx, workspace).map_err(|_| io::Error::other("check workspace"))? {
        return Err(io::Error::other("workspace still quarantined"));
    }
    let count=tx.execute("UPDATE inputs SET phase='queued',created=unixepoch(),seq=(SELECT max(seq)+1 FROM inputs)
        WHERE seq=? AND workspace=? AND phase='pending_manual' AND payload IS NOT NULL AND run IS NULL",params![revision,workspace]).map_err(io::Error::other)?;
    if count != 1 {
        return Err(io::Error::other("manual resume revision changed"));
    }
    tx.commit().map_err(io::Error::other)?;
    Ok(serde_json::json!({"queued":1}))
}

/// 离线核对时只列出标识和尝试号。解封只关闭已核对的提交，不重新派发工具。
pub(crate) fn quarantine(
    dir: &Path,
    workspace: &str,
    expected: Option<u64>,
) -> io::Result<serde_json::Value> {
    if workspace.trim().is_empty() || !dir.join("execution-recovery.db").is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "workspace or recovery journal missing",
        ));
    }
    let _guard = if expected.is_some() {
        Some(super::lock_data_dir(dir)?)
    } else {
        None
    };
    let flags = if expected.is_some() {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let mut db = Connection::open_with_flags(dir.join("execution-recovery.db"), flags)
        .map_err(io::Error::other)?;
    let tx = db
        .transaction_with_behavior(if expected.is_some() {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })
        .map_err(io::Error::other)?;
    let rows = {
        let mut q = tx
            .prepare(
                "SELECT seq,session,submission,attempt FROM inputs
             WHERE workspace=?
             AND phase='needs_review'
             ORDER BY seq",
            )
            .map_err(io::Error::other)?;
        q.query_map([workspace], |row| {
            Ok((
                row.get::<_, u64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, u64>(3)?,
            ))
        })
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?
    };
    let revision = rows.last().map(|row| row.0);
    if let Some(rev) = expected {
        if revision != Some(rev) {
            return Err(io::Error::other("quarantine revision changed"));
        }
        let count = tx
            .execute(
                "UPDATE inputs
             SET phase='cancelled',payload=NULL
             WHERE workspace=?
             AND phase='needs_review'",
                [workspace],
            )
            .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        return Ok(serde_json::json!({"cleared":count,"revision":rev}));
    }
    let pending:Vec<_>=rows.into_iter().map(|(_,session,submission,attempt)|serde_json::json!({"session":session,"submission":submission,"attempt":attempt})).collect();
    let mut q=tx.prepare("SELECT seq,session,submission,attempt FROM inputs WHERE workspace=? AND phase='pending_manual' ORDER BY seq").map_err(io::Error::other)?;
    let manual = q
        .query_map([workspace], |row| {
            Ok(serde_json::json!({
                "revision":row.get::<_,u64>(0)?,"session":row.get::<_,String>(1)?,
                "submission":row.get::<_,String>(2)?,"attempt":row.get::<_,u64>(3)?
            }))
        })
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    Ok(serde_json::json!({"revision":revision,"pending":pending,"pending_manual":manual}))
}

#[cfg(test)]
#[path = "../../tests/unit/service/execution_recovery.rs"]
mod tests;
