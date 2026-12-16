//! 受理确认、执行许可及工具证据共用事务边界。安全点仅在下一次付费调用提交前有效。
use agent_runtime_contracts::execution_and_scheduling::{
    RecoveryKey as Key, RecoveryOperation as Op, RecoveryPhase as Phase, RecoveryReceipt,
    RunAgentRequest, SubmissionId, ToolEvidence,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRecoveryApi, AgentRuntimeService, RecoveryError as Error,
};
use codeagent_plugin_agent_runtime::{DeviceAdmission, device_admission, with_device_admission};
use core_contracts::SessionId;
use core_runtime_services::recovery::{TurnBoundary, current_turn_boundary};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[path = "external_effects.rs"]
mod external_effects;
#[path = "approvals.rs"]
mod approvals;
#[path = "tool_receipts.rs"]
mod tool_receipts;
use crate::work_items;
use tool_receipts::{ReceiptLookup, SessionReceipts, ToolReceipt};

type JournalState = (String, String, Option<String>, String, bool);
const WINDOW: i64 = 1800;
// Older journals stored model and tool policy directly on AgentOptions. Reading
// them with the new defaults would silently drop restrictions on a resumed run.
fn decode_request(payload: &[u8]) -> Result<RunAgentRequest, Error> {
    let mut input: serde_json::Value =
        serde_json::from_slice(payload).map_err(|_| Error::UnsafeResume)?;
    let options = input
        .get_mut("agent_options")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(Error::UnsafeResume)?;
    let layout = (
        options.contains_key("presenter"),
        options.remove("model"),
        options.remove("tool_policy"),
    );
    let mut request: RunAgentRequest =
        serde_json::from_value(input).map_err(|_| Error::UnsafeResume)?;
    match layout {
        (true, None, None) => {}
        (false, Some(model), Some(tool_policy)) => {
            let presenter = &mut request.agent_options.presenter;
            presenter.model = serde_json::from_value(model).map_err(|_| Error::UnsafeResume)?;
            presenter.tool_policy =
                serde_json::from_value(tool_policy).map_err(|_| Error::UnsafeResume)?;
        }
        _ => return Err(Error::UnsafeResume),
    }
    Ok(request)
}

fn unavailable(_: rusqlite::Error) -> Error {
    Error::Unavailable
}

#[derive(Clone)]
pub struct Journal {
    external: external_effects::External,
    pub(crate) work_items: work_items::WorkItems,
    device_store: Option<codeagent_plugin_session_management::storage::SqliteStore>,
    db: Arc<Mutex<Connection>>,
    pub(crate) boot: String,
    window: i64,
    previous_shutdown_unconfirmed: bool,
    handoff_until: Arc<Mutex<Option<tokio::time::Instant>>>,
    requirements: crate::workspace_requirements::WorkspaceRequirements,
}

impl Journal {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let mut requirements = crate::workspace_requirements::WorkspaceRequirements::default();
        let mut external = external_effects::External::default();
        let window = match std::fs::read(dir.join("host.json")) {
            Ok(bytes) => {
                let config: serde_json::Value = serde_json::from_slice(&bytes)?;
                external = external_effects::External::parse(&config)?;
                requirements =
                    crate::workspace_requirements::WorkspaceRequirements::from_config(&config)?;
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
             CREATE TABLE IF NOT EXISTS device_admission(
                 session TEXT NOT NULL,submission TEXT NOT NULL,owner TEXT NOT NULL,digest TEXT NOT NULL,
                 PRIMARY KEY(session,submission));
             CREATE TRIGGER IF NOT EXISTS drop_device_admission AFTER UPDATE OF phase ON inputs
                 WHEN NEW.phase IN ('finished','cancelled')
                 BEGIN DELETE FROM device_admission WHERE session=NEW.session AND submission=NEW.submission; END;
             CREATE TABLE IF NOT EXISTS handoff_decision(
                 slot INTEGER PRIMARY KEY CHECK(slot=1), boot TEXT NOT NULL,
                 ticket BLOB NOT NULL CHECK(length(ticket)=32), committed INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS turn_points(
                 session TEXT NOT NULL, submission TEXT NOT NULL, attempt INTEGER NOT NULL,
                 run TEXT NOT NULL, digest TEXT NOT NULL, remaining BLOB NOT NULL,
                 PRIMARY KEY(session,submission));
             CREATE TABLE IF NOT EXISTS approval_points(
                 session TEXT NOT NULL, submission TEXT NOT NULL, call TEXT NOT NULL,
                 proof BLOB NOT NULL, PRIMARY KEY(session,submission));
             CREATE TRIGGER IF NOT EXISTS drop_approval_point AFTER DELETE ON turn_points
                 BEGIN DELETE FROM approval_points WHERE session=OLD.session AND submission=OLD.submission; END;
             CREATE TRIGGER IF NOT EXISTS drop_terminal_point AFTER UPDATE OF phase ON inputs
                 WHEN NEW.phase IN ('finished','needs_review','cancelled')
                 BEGIN DELETE FROM turn_points WHERE session=NEW.session AND submission=NEW.submission; END;
             CREATE INDEX IF NOT EXISTS pending ON inputs(phase,workspace);
             CREATE TABLE IF NOT EXISTS execution_owner(slot INTEGER PRIMARY KEY CHECK(slot=1),boot TEXT NOT NULL);").map_err(io::Error::other)?;
        external_effects::External::init(&db).map_err(io::Error::other)?;
        let boot: String = db
            .query_row("SELECT hex(randomblob(16))", [], |r| r.get(0))
            .map_err(io::Error::other)?;
        let previous_shutdown_unconfirmed = db
            .query_row("SELECT EXISTS(SELECT 1 FROM execution_owner)", [], |row| {
                row.get(0)
            })
            .map_err(io::Error::other)?;
        db.execute(
            "INSERT INTO execution_owner(slot,boot) VALUES(1,?1)
         ON CONFLICT(slot) DO UPDATE SET boot=excluded.boot",
            [&boot],
        )
        .map_err(io::Error::other)?;
        Ok(Self {
            external,
            work_items: work_items::init(&db).map_err(io::Error::other)?,
            device_store: None,
            previous_shutdown_unconfirmed,
            handoff_until: Arc::default(),
            requirements,
            db: Arc::new(Mutex::new(db)),
            boot,
            window,
        })
    }

    pub fn with_device_store(
        mut self,
        store: codeagent_plugin_session_management::storage::SqliteStore,
    ) -> Self {
        self.device_store = Some(store);
        self
    }

    fn verify_device(&self, device: &DeviceAdmission) -> Result<(), Error> {
        if device.owner != "local-user"
            || !self
                .device_store
                .as_ref()
                .ok_or(Error::Unavailable)?
                .admitted_device_active(&device.owner, &device.digest)
                .map_err(|_| Error::Unavailable)?
        {
            return Err(Error::UnsafeResume);
        }
        Ok(())
    }

    fn device_for(
        &self,
        db: &Connection,
        session: &str,
        sub: &str,
    ) -> Result<Option<DeviceAdmission>, Error> {
        let device = db
            .query_row(
                "SELECT owner,digest FROM device_admission WHERE session=? AND submission=?",
                params![session, sub],
                |row| {
                    Ok(DeviceAdmission {
                        owner: row.get(0)?,
                        digest: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(unavailable)?;
        if let Some(device) = &device {
            self.verify_device(device)?;
        }
        Ok(device)
    }

    // A permission dialog may outlive the original token. Check again at the
    // actual tool boundary, after approval and immediately before execution.
    pub(crate) fn check_effect_grant(&self, db: &Connection, sid: &str, run: &str) -> Result<(), Error> {
        let submitted=db.query_row(
            "SELECT submission FROM inputs WHERE session=? AND run=? AND boot=? AND phase='running'",
            params![sid,run,self.boot], |row|row.get::<_,String>(0)).optional().map_err(unavailable)?;
        match submitted {
            Some(submission) => {
                // A restored Ask still owns its sealed proof until a fresh
                // permission store entry replaces it in the same transaction.
                if db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM approval_points
                    WHERE session=? AND submission=?)",
                        params![sid, submission],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(unavailable)?
                {
                    return Err(Error::UnsafeResume);
                }
                self.device_for(db, sid, &submission)?;
            }
            None if db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM inputs WHERE session=?1 AND run=?2)
                     OR EXISTS(SELECT 1 FROM device_admission WHERE session=?1)
                     OR EXISTS(SELECT 1 FROM handoff_decision WHERE boot=?3 AND committed=1)",
                    params![sid, run, self.boot],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(unavailable)? =>
            {
                return Err(Error::StaleAttempt);
            }
            None => {}
        }
        Ok(())
    }

    pub fn request_handoff(&self, deadline: Option<tokio::time::Instant>) {
        if let Ok(mut until) = self.handoff_until.lock() {
            *until = deadline;
        }
    }

    fn draining(&self) -> bool {
        self.handoff_until
            .lock()
            .ok()
            .and_then(|until| *until)
            .is_some_and(|deadline| tokio::time::Instant::now() < deadline)
    }

    /// Serialize the final comparison with provider dispatch, tool starts, new
    /// admissions and cancellation. Nothing has been detached before COMMIT.
    pub fn commit_handoff(
        &self,
        busy: &[String],
        ticket: &[u8; 32],
        still_requested: impl FnOnce() -> bool,
    ) -> bool {
        self.transaction(|db| {
            if !self.draining(){return Ok(false);}
            let unsafe_work = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM inputs AS i
                    WHERE i.boot=?1 AND i.phase NOT IN ('finished','cancelled')
                      AND (i.phase NOT IN ('parked','queued','approval') OR i.payload IS NULL
                       OR i.created NOT BETWEEN unixepoch()-?2 AND unixepoch()
                       OR (i.phase='approval' AND NOT EXISTS(
                         SELECT 1 FROM approval_points AS a JOIN evidence AS e USING(session,submission,call)
                         WHERE e.session=i.session AND e.submission=i.submission AND e.attempt=i.attempt
                            AND e.run=i.run AND e.state='awaiting' AND length(a.proof)>0))
                       OR (i.phase IN ('parked','approval') AND NOT EXISTS(
                         SELECT 1 FROM turn_points AS p WHERE p.session=i.session AND p.submission=i.submission
                          AND p.attempt=i.attempt AND p.run=i.run AND length(p.digest)>0))))
                 OR EXISTS(SELECT 1 FROM evidence AS e JOIN inputs AS i USING(session,submission,attempt,run)
                    WHERE e.state IN ('started','unknown') AND i.phase NOT IN ('finished','cancelled'))",
                params![self.boot,self.window], |row|row.get::<_,bool>(0)).map_err(unavailable)?;
            if unsafe_work {return Ok(false);}
            let mut parked = db.prepare("SELECT session FROM inputs WHERE boot=? AND phase IN ('parked','approval') ORDER BY session")
                .map_err(unavailable)?;
            let sessions = parked.query_map([&self.boot],|row|row.get::<_,String>(0)).map_err(unavailable)?
                .collect::<Result<Vec<_>,_>>().map_err(unavailable)?;
            let mut expected=busy.to_vec();
            expected.sort();
            if expected!=sessions || sessions.windows(2).any(|pair|pair[0]==pair[1]){return Ok(false);}
            self.seal_approvals(db)?;
            db.execute("UPDATE inputs SET phase=CASE phase WHEN 'queued' THEN 'suspended_queue' ELSE 'suspended' END
                WHERE boot=? AND phase IN ('parked','queued','approval')",[&self.boot]).map_err(unavailable)?;
            let decided=db.execute(
                "INSERT INTO handoff_decision(slot,boot,ticket,committed) VALUES(1,?1,?2,1)
                 ON CONFLICT(slot) DO UPDATE SET boot=excluded.boot,ticket=excluded.ticket,committed=1
                 WHERE boot<>?1 OR (committed=0 AND ticket<>?2)",
                params![self.boot,ticket.as_slice()]).map_err(unavailable)?;
            if decided!=1 { return Err(Error::UnsafeResume); }
            if !self.draining() || !still_requested() {return Err(Error::UnsafeResume);}
            Ok(true)
        }).unwrap_or(false)
    }

    /// Only the generation that actually drained may confirm its own shutdown.
    pub fn confirm_shutdown(&self) -> io::Result<()> {
        let db = self
            .db
            .lock()
            .map_err(|_| io::Error::other("execution journal unavailable"))?;
        if db
            .execute(
                "DELETE FROM execution_owner WHERE slot=1 AND boot=?",
                [&self.boot],
            )
            .map_err(io::Error::other)?
            != 1
        {
            return Err(io::Error::other("execution owner changed"));
        }
        Ok(())
    }

    pub fn recovery_status(&self) -> io::Result<serde_json::Value> {
        let db = self
            .db
            .lock()
            .map_err(|_| io::Error::other("execution journal unavailable"))?;
        let (review, manual, tools): (u64, u64, u64) = db
            .query_row(
                "
            SELECT (SELECT count(*) FROM inputs WHERE phase='needs_review'),
                   (SELECT count(*) FROM inputs WHERE phase='pending_manual'),
                   (SELECT count(*) FROM evidence e JOIN inputs i
                    USING(session,submission,attempt,run)
                    WHERE e.state IN ('started','unknown') AND i.phase='needs_review')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(io::Error::other)?;
        Ok(serde_json::json!({
            "unavailable_workspaces":self.requirements.unavailable(),
            "previous_shutdown_unconfirmed":self.previous_shutdown_unconfirmed,
            "needs_review":review,"pending_manual":manual,"unresolved_tools":tools
        }))
    }

    pub(crate) fn transaction<T>(&self, f: impl FnOnce(&Connection) -> Result<T, Error>) -> Result<T, Error> {
        let mut db = self.db.lock().map_err(|_| Error::Unavailable)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let owner = tx
            .query_row("SELECT boot FROM execution_owner WHERE slot=1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(unavailable)?;
        if owner.as_deref() != Some(&self.boot) {
            return Err(Error::StaleAttempt);
        }
        let value = f(&tx)?;
        tx.commit().map_err(unavailable)?;
        Ok(value)
    }

    // Only a pre-dispatch checkpoint can become queued again. A crash during
    // claim leaves the already-debited payload and original digest intact.
    fn candidates(&self) -> Result<Vec<Key>, Error> {
        self.transaction(|db| {
            db.execute("UPDATE inputs SET phase='queued' WHERE phase='suspended_queue' AND boot<>?",
                [&self.boot]).map_err(unavailable)?;
            db.execute(
                "UPDATE inputs AS i SET phase='queued',delivered=0,run=NULL,payload=p.remaining
                 FROM turn_points AS p
                 WHERE i.session=p.session AND i.submission=p.submission
                   AND i.attempt=p.attempt AND i.run=p.run AND i.phase IN ('waiting','parked','suspended')
                   AND i.boot<>? AND i.created BETWEEN unixepoch()-? AND unixepoch()
                   AND NOT EXISTS(SELECT 1 FROM evidence e WHERE e.session=i.session AND
                      e.submission=i.submission AND e.state IN ('started','unknown'))",
                 params![self.boot,self.window]).map_err(unavailable)?;
            db.execute(
                "UPDATE inputs SET phase='needs_review',payload=NULL,boot=''
                 WHERE boot<>? AND (phase IN ('running','consumed','waiting','parked','suspended','approval') OR (phase='queued' AND payload IS NULL))",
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

    pub fn request(&self, key: &Key) -> Result<RunAgentRequest, Error> {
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
        let req = decode_request(&bytes)?;
        if req.session_id != key.session_id {
            return Err(Error::UnsafeResume);
        }
        Ok(req)
    }

    async fn open_recorded_session(
        &self,
        sessions: &context_management_contracts::session::service::SessionService,
        sid: &SessionId,
        workspace: &str,
    ) -> bool {
        self.requirements.ready_for(workspace, sid.as_str())
            && sessions.api.open_session(sid, None, None).await.is_ok()
            && sessions
                .api
                .get_cwd(sid)
                .ok()
                .and_then(|cwd| {
                    core_runtime_services::event_scopes::normalize_workspace(&cwd.to_string_lossy())
                        .ok()
                })
                .as_deref()
                == Some(workspace)
    }

    // A crash can leave a successful result in the session but no matching
    // journal acknowledgement. Only missing receipts can consult an enrolled
    // provider. A result never releases the workspace quarantine.
    async fn reconcile_tools(
        &self,
        sessions: &context_management_contracts::session::service::SessionService,
    ) -> io::Result<()> {
        let pending = self.transaction(|db| {
            let mut q=db.prepare(
                "SELECT i.session,i.submission,i.attempt,i.run,i.workspace FROM inputs AS i
                 WHERE i.boot<>? AND i.phase IN ('running','needs_review') AND EXISTS (
                    SELECT 1 FROM evidence AS e WHERE e.session=i.session AND e.submission=i.submission
                    AND e.attempt=i.attempt AND e.run=i.run AND e.state IN ('started','unknown'))"
            ).map_err(unavailable)?;
            q.query_map([&self.boot], |row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,
                row.get::<_,u64>(2)?,row.get::<_,String>(3)?,row.get::<_,String>(4)?)))
                .map_err(unavailable)?.collect::<Result<Vec<_>,_>>().map_err(unavailable)
        }).map_err(|_|io::Error::other("read unconfirmed tool calls"))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        for (session, sub, attempt, run, workspace) in pending {
            let sid = SessionId::new(session.clone());
            if !self.open_recorded_session(sessions, &sid, &workspace).await {
                continue;
            }
            let Ok(view) = sessions.api.get_session_messages(&sid, None) else {
                continue;
            };
            let receipts =
                SessionReceipts::for_attempt(&view.messages, &session, &sub, attempt, &run);
            let identity = external_effects::Attempt {
                session: &session,
                sub: &sub,
                attempt,
                run: &run,
                workspace: &workspace,
            };
            self.reconcile_external(identity, &receipts, deadline)
                .await?;
            self.transaction(|db| {
                let mut pending = db.prepare(
                    "SELECT call FROM evidence WHERE session=? AND submission=? AND attempt=? AND run=?
                     AND state IN ('started','unknown')",
                ).map_err(unavailable)?;
                let calls = pending.query_map(params![session,sub,attempt,run],|row|row.get::<_,String>(0))
                    .map_err(unavailable)?.collect::<Result<Vec<_>,_>>().map_err(unavailable)?;
                for call in calls {
                    let state = match receipts.lookup(&call) {
                        ToolReceipt::Confirmed => "completed",
                        ToolReceipt::Conflict => "unknown",
                        ToolReceipt::Missing => continue,
                    };
                    db.execute(
                        "UPDATE evidence SET state=?
                        WHERE session=? AND submission=? AND attempt=? AND run=? AND call=?
                        AND state IN ('started','unknown') AND EXISTS(SELECT 1 FROM inputs AS i
                            WHERE i.session=evidence.session AND i.submission=evidence.submission
                            AND i.attempt=evidence.attempt AND i.run=evidence.run AND i.boot<>?
                            AND i.phase IN ('running','needs_review'))",
                        params![state, session, sub, attempt, run, call, self.boot],
                    )
                    .map_err(unavailable)?;
                }
                Ok(())
            })
            .map_err(|_| io::Error::other("acknowledge persisted tool results"))?;
        }
        Ok(())
    }

    // The transcript is the commit record. A crash after append but before
    // the journal acknowledgement must not create another attachment.
    pub async fn reconcile_attachments(
        &self,
        sessions: &context_management_contracts::session::service::SessionService,
    ) -> io::Result<()> {
        use context_management_contracts::context::context_attachments::attachment_subtype;
        use context_management_contracts::session::{
            AttachmentMessage, AttachmentMessageExt, Message,
        };
        self.reconcile_tools(sessions).await?;
        let mut cursor = 0i64;
        loop {
            let pending = self
                .transaction(|db| {
                    let mut q = db
                        .prepare(
                            "SELECT session,submission,attempt,payload,seq,workspace FROM inputs AS pending
                WHERE (phase='consumed' OR (phase='queued' AND EXISTS (
                    SELECT 1 FROM inputs AS active WHERE active.session=pending.session AND active.workspace=pending.workspace
                     AND active.boot=pending.boot AND active.phase='running' AND active.seq<pending.seq)))
                AND boot<>? AND payload IS NOT NULL
                AND created BETWEEN unixepoch()-? AND unixepoch() AND seq>? ORDER BY seq LIMIT 16",
                        )
                        .map_err(unavailable)?;
                    q.query_map(params![self.boot, self.window, cursor], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, u64>(2)?,
                            row.get::<_, Vec<u8>>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    })
                    .map_err(unavailable)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(unavailable)
                })
                .map_err(|_| io::Error::other("read pending session attachments"))?;
            if pending.is_empty() {
                break;
            }
            for (id, sub, attempt, payload, seq, workspace) in pending {
                cursor = seq;
                let Ok(input) = decode_request(&payload) else {
                    continue;
                };
                let sid = &input.session_id;
                if sid.as_str() != id
                    || input.steer != Some(true)
                    || input.agent_options.parent_agent_id.is_some()
                    || input.agent_options.agent_kind.is_some()
                    || !plain_text(&input.prompt)
                    || input.prompt.text.is_empty()
                {
                    continue;
                }
                if self
                    .transaction(|db| {
                        self.device_for(db, &id, &sub)?;
                        self.report_execution(db, &id, &sub, true)
                    })
                    .is_err()
                {
                    continue;
                }
                // Never create a missing session or execute a historical model/tool call.
                if !self.open_recorded_session(sessions, sid, &workspace).await {
                    continue;
                }
                let Ok(view) = sessions.api.get_session_messages(sid, None) else {
                    continue;
                };
                let mute = core_runtime_services::recovery::is_notification(&sub);
                let existing = view.messages.iter().find_map(|msg| match msg {
                    Message::Attachment(a) if a.head.id.0 == sub => Some(a),
                    _ => None,
                });
                if let Some(saved) = existing {
                    if saved.subtype != attachment_subtype::STEER
                        || saved.head.is_mute != mute
                        || saved.content.as_str() != Some(input.prompt.text.as_str())
                    {
                        continue;
                    }
                } else {
                    let mut attachment =
                        AttachmentMessage::text(attachment_subtype::STEER, input.prompt.text);
                    attachment.head.id.0 = sub.clone();
                    let msg = Message::Attachment(attachment.with_is_mute(mute));
                    if sessions
                        .api
                        .append_message(sid, msg, Some(view.revision))
                        .await
                        .is_err()
                    {
                        continue;
                    }
                }
                self.transaction(|db| {
                db.execute("UPDATE inputs SET phase='finished',payload=NULL,boot=''
                    WHERE session=? AND submission=? AND attempt=? AND phase IN ('consumed','queued') AND boot<>?",
                    params![id,sub,attempt,self.boot]).map_err(unavailable)?;
                Ok(())
            }).map_err(|_| io::Error::other("confirm applied session attachment"))?;
            }
        }
        Ok(())
    }

    pub async fn resume(&self, service: &AgentRuntimeService) -> io::Result<()> {
        for key in self
            .candidates()
            .map_err(|_| io::Error::other("read recovery journal"))?
        {
            let ticket = match self.apply(Op::Claim { key }) {
                Ok(r) => r.key,
                Err(Error::StaleAttempt | Error::UnsafeResume) => continue,
                Err(_) => return Err(io::Error::other("claim recovery input")),
            };
            let device = self.transaction(|db| {
                self.device_for(
                    db,
                    ticket.session_id.as_str(),
                    &ticket.submission_id.to_string(),
                )
            });
            let accepted = match (self.request(&ticket), device) {
                (Ok(req), Ok(device)) => {
                    use core_runtime_services::http_server::RequestPrincipal;
                    let principal = match &device {
                        Some(d) => Some(RequestPrincipal::Device {
                            owner_id: d.owner.clone(),
                        }),
                        None if core_runtime_services::recovery::is_notification(
                            &ticket.submission_id.to_string(),
                        ) =>
                        {
                            None
                        }
                        None => Some(RequestPrincipal::Launcher),
                    };
                    with_device_admission(
                        device,
                        core_runtime_services::recovery::with_claim(
                            ticket.clone(),
                            core_runtime_services::llm::with_model_route_principal(
                                principal,
                                service.api.run_agent(req),
                            ),
                        ),
                    )
                    .await
                    .is_ok()
                }
                _ => false,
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

    pub fn requirements(&self) -> &crate::workspace_requirements::WorkspaceRequirements {
        &self.requirements
    }

    pub fn work_item(&self, session: &str) -> Result<Option<serde_json::Value>, Error> {
        self.transaction(|db| {
            let Some(item) = work_items::grant(db, session)? else {
                return Ok(None);
            };
            let mut view = work_items::snapshot(db, &item)?;
            let activation: String = db
                .query_row(
                    "SELECT activation FROM local_work_items WHERE session=?",
                    [session],
                    |row| row.get(0),
                )
                .map_err(unavailable)?;
            view["activation"] = serde_json::Value::String(activation);
            Ok(Some(view))
        })
    }

    pub fn resolve_work_item(
        &self,
        session: &str,
        activation: &str,
        digest: &str,
    ) -> Result<(), Error> {
        self.transaction(|db| {
            let item = work_items::grant(db, session)?.ok_or(Error::StaleAttempt)?;
            self.resolve_binding(&item, activation, digest)
        })
    }

    pub fn acquire_mutation_lease(
        &self,
        session: &str,
        activation: &str,
        digest: &str,
    ) -> Result<std::sync::Arc<work_items::MutationLease>, Error> {
        self.transaction(|db| {
            let item = work_items::grant(db, session)?.ok_or(Error::StaleAttempt)?;
            self.resolve_binding(&item, activation, digest)?;
            Ok(std::sync::Arc::new(work_items::MutationLease::new(
                self.work_items.clone(),
                session.to_owned(),
            )))
        })
    }

    pub fn register_work_item(
        &self,
        session: &str,
        workspace: &str,
        title: &str,
        digest: &str,
    ) -> Result<serde_json::Value, Error> {
        self.register_item(digest, session, workspace, title)
    }

    pub fn transfer_work_item(
        &self,
        id: &str,
        session: &str,
        revision: i64,
        digest: &str,
    ) -> Result<serde_json::Value, Error> {
        self.transfer(digest, id, session, revision)
    }

    pub fn work_item_snapshot(&self, session: &str) -> Result<Option<serde_json::Value>, Error> {
        self.transaction(|db| {
            Ok(
                work_items::grant(db, session)?
                    .map(|item| work_items::snapshot(db, &item))
                    .transpose()?,
            )
        })
    }
}

/// Capture the journal generation before publishing a ticket. Older hosts
/// have no acknowledgement table and keep their original drain protocol.
pub fn handoff_owner(dir: &Path) -> io::Result<Option<String>> {
    let path = dir.join("execution-recovery.db");
    if !path.try_exists()? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(io::Error::other)?;
    db.busy_timeout(Duration::from_secs(3))
        .map_err(io::Error::other)?;
    let modern=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='handoff_decision')",
        [],|row|row.get::<_,bool>(0)).map_err(io::Error::other)?;
    if !modern {
        return Ok(None);
    }
    db.query_row("SELECT boot FROM execution_owner WHERE slot=1", [], |row| {
        row.get(0)
    })
    .optional()
    .map_err(io::Error::other)
}

/// Decide the launcher's timeout under the same SQLite write lock as the
/// host's final checkpoint. Only the matching boot and ticket can extend it.
pub fn committed_or_withdraw(
    dir: &Path,
    owner: &str,
    ticket: &[u8; 32],
) -> io::Result<bool> {
    let mut db = Connection::open_with_flags(
        dir.join("execution-recovery.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .map_err(io::Error::other)?;
    db.busy_timeout(Duration::from_secs(3))
        .map_err(io::Error::other)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    let current: Option<String> = tx
        .query_row("SELECT boot FROM execution_owner WHERE slot=1", [], |row| {
            row.get(0)
        })
        .optional()
        .map_err(io::Error::other)?;
    if current.as_deref().is_some_and(|active| active != owner) {
        return Ok(false);
    }
    let committed=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM handoff_decision WHERE slot=1 AND boot=? AND ticket=? AND committed=1)",
        params![owner,ticket.as_slice()],|row|row.get::<_,bool>(0)).map_err(io::Error::other)?;
    if !committed && current.is_some() {
        tx.execute(
            "INSERT INTO handoff_decision(slot,boot,ticket,committed) VALUES(1,?1,?2,0)
             ON CONFLICT(slot) DO UPDATE SET boot=excluded.boot,ticket=excluded.ticket,committed=0
             WHERE boot<>?1 OR committed=0",
            params![owner, ticket.as_slice()],
        )
        .map_err(io::Error::other)?;
    }
    tx.commit().map_err(io::Error::other)?;
    Ok(committed)
}

fn plain_text(prompt: &agent_runtime_contracts::execution_and_scheduling::Prompt) -> bool {
    use agent_runtime_contracts::execution_and_scheduling::PromptPart;
    if prompt.parts.is_empty() {
        return true;
    }
    let mut fragments = Vec::new();
    for part in &prompt.parts {
        let PromptPart::Text { text } = part else {
            return false;
        };
        if !text.trim().is_empty() {
            fragments.push(text.as_str());
        }
    }
    !fragments.is_empty() && fragments.join("\n") == prompt.text
}

// Keep the original request until dispatch. A later checkpoint in the same
// attempt must debit cumulative usage exactly once, even after repeated boots.
fn save_turn(
    db: &Connection,
    key: &Key,
    run: &str,
    point: core_runtime_services::recovery::TurnPoint,
    pending: Option<&str>,
) -> Result<(), Error> {
    let session = key.session_id.to_string();
    let sub = key.submission_id.to_string();
    let bytes = db
        .query_row(
            "SELECT payload FROM inputs WHERE session=? AND submission=? AND attempt=?",
            params![session, sub, key.attempt],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .map_err(unavailable)?
        .ok_or(Error::UnsafeResume)?;
    let mut req = decode_request(&bytes)?;
    if req.session_id != key.session_id
        || point.digest.is_empty()
        || !plain_text(&req.prompt)
        || req.agent_options.parent_agent_id.is_some()
        || req.agent_options.agent_kind.is_some()
        || core_runtime_services::recovery::is_notification(&sub)
    {
        return Err(Error::UnsafeResume);
    }
    // An in-progress run always resumes as its own run. Reusing the original
    // steer flag could otherwise consume it as an attachment of another input.
    req.steer = Some(false);
    let limits = &mut req.limits;
    if let Some(n) = &mut limits.max_turns {
        *n = n
            .checked_sub(point.turns)
            .filter(|n| *n > 0)
            .ok_or(Error::UnsafeResume)?;
    }
    if let Some(n) = &mut limits.max_continuations {
        *n = n.checked_sub(point.turns).ok_or(Error::UnsafeResume)?;
    }
    if let Some(n) = &mut limits.max_tokens {
        *n = n
            .checked_sub(point.tokens)
            .filter(|n| *n > 0)
            .ok_or(Error::UnsafeResume)?;
    }
    if let Some(n) = &mut limits.max_tool_calls {
        *n = n.checked_sub(point.tools).ok_or(Error::UnsafeResume)?;
    }
    // If the result append committed while its journal acknowledgement failed,
    // the unique successful transcript receipt can settle this exact invocation.
    let mut rows=db.prepare("SELECT call,state FROM evidence WHERE session=? AND submission=? AND attempt=? AND run=?").map_err(unavailable)?;
    let calls = rows
        .query_map(params![session, sub, key.attempt, run], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(unavailable)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(unavailable)?;
    if calls.len() != point.tools as usize + usize::from(pending.is_some()) {
        return Err(Error::UnsafeResume);
    }
    let confirmed = point
        .completed_calls
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    for (call, state) in calls {
        if pending == Some(call.as_str()) {
            if state != "started" || confirmed.contains(&call) {
                return Err(Error::UnsafeResume);
            }
            continue;
        }
        if !confirmed.contains(&call) || !matches!(state.as_str(), "started" | "completed") {
            return Err(Error::UnsafeResume);
        }
        if state == "started" {
            db.execute("UPDATE evidence SET state='completed' WHERE session=? AND submission=? AND attempt=? AND run=? AND call=? AND state='started'",
                params![session,sub,key.attempt,run,call]).map_err(unavailable)?;
        }
    }
    let remaining = serde_json::to_vec(&req).map_err(|_| Error::UnsafeResume)?;
    db.execute("INSERT INTO turn_points(session,submission,attempt,run,digest,remaining) VALUES(?,?,?,?,?,?)",
        params![session,sub,key.attempt,run,point.digest,remaining]).map_err(unavailable)?;
    Ok(())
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
        if workspace.is_some_and(|w| !self.requirements.ready_for(w, request.session_id.as_str())) {
            return Err(Error::Unavailable);
        }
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
            if db.query_row("SELECT EXISTS(SELECT 1 FROM handoff_decision WHERE boot=? AND committed=1)",[&self.boot],|row|row.get::<_,bool>(0)).map_err(unavailable)?
                || blocked(db, &workspace)? {
                return Err(Error::UnsafeResume);
            }
            self.report_execution(db,&session,&submission.to_string(),claim.is_some())?;
            let device=device_admission();
            if claim.is_some() {
                if self.device_for(db,&session,&submission.to_string())? != device {
                    return Err(Error::UnsafeResume);
                }
            } else if let Some(device)=device {
                self.verify_device(&device)?;
                db.execute("INSERT INTO device_admission(session,submission,owner,digest) VALUES(?,?,?,?)",
                    params![session,submission.to_string(),device.owner,device.digest]).map_err(unavailable)?;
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
                let admitted = decode_request(&saved)?;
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
             WHERE session=?1
             AND phase NOT IN ('finished','cancelled'))
             OR EXISTS(SELECT 1 FROM local_work_items WHERE session=?1)",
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
                if old != "queued"
                    || !self.requirements.ready_for(&workspace, key.session_id.as_str())
                    || blocked(db, &workspace)?
                {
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
                    if phase == Phase::Running && !matches!(old.as_str(),"suspended"|"approval") {
                        self.check_work_item_execution(db, &session, &sub)?;
                        self.device_for(db,&session,&sub)?;
                    }
                    if let Some(boundary @ (TurnBoundary::AwaitApproval { .. }
                        | TurnBoundary::ResolveApproval(_) | TurnBoundary::VerifyApproval { .. })) = current_turn_boundary() {
                        let result = self.approval_transition(db, &key, &old, phase,
                            id.as_deref().ok_or(Error::InvalidOperation)?, &workspace, boundary)?;
                        return Ok(RecoveryReceipt { key, phase: result });
                    }
                    if matches!(current_turn_boundary(), Some(TurnBoundary::Dispatch)) {
                        // An acknowledged handoff wins over a late shutdown abort.
                        if old == "suspended" {
                            return Ok(RecoveryReceipt { key,phase:Phase::Queued });
                        }
                        if matches!(old.as_str(),"waiting"|"parked") && phase == Phase::Running && self.draining() {
                            if old == "waiting" {
                                db.execute("UPDATE inputs SET phase='parked' WHERE session=? AND submission=?",
                                    params![session,sub]).map_err(unavailable)?;
                            }
                            return Ok(RecoveryReceipt {key,phase:Phase::Waiting});
                        }
                    }
                    if phase == Phase::Running && old == "running" {
                        let saved = db.query_row(
                            "SELECT digest FROM turn_points WHERE session=? AND submission=?",
                            params![session,sub], |r| r.get::<_,String>(0)).optional().map_err(unavailable)?;
                        let observed = match current_turn_boundary() {
                            Some(TurnBoundary::Verify(digest)) => digest,
                            Some(TurnBoundary::Dispatch) => None,
                            _ => return Err(Error::InvalidOperation),
                        };
                        if saved != observed || outstanding()? || blocked(db, &workspace)? {
                            db.execute("UPDATE inputs SET phase='needs_review',payload=NULL WHERE session=? AND submission=?",
                                params![session,sub]).map_err(unavailable)?;
                            return Ok(RecoveryReceipt {key, phase:Phase::NeedsReview});
                        }
                        db.execute("DELETE FROM turn_points WHERE session=? AND submission=?",
                            params![session,sub]).map_err(unavailable)?;
                        return Ok(RecoveryReceipt {key,phase});
                    }
                    // A failed transcript read can settle the loop early. The
                    // pending digest proves that verification never completed.
                    if old == "running" && phase == Phase::Finished && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM turn_points WHERE session=? AND submission=?)",
                        params![session,sub], |row|row.get::<_,bool>(0)).map_err(unavailable)? {
                        db.execute("UPDATE inputs SET phase='needs_review',payload=NULL WHERE session=? AND submission=?",
                            params![session,sub]).map_err(unavailable)?;
                        return Ok(RecoveryReceipt {key,phase:Phase::NeedsReview});
                    }
                    if old == "running" && phase == Phase::Waiting
                        && let Some(TurnBoundary::Prepare(point)) = current_turn_boundary()
                    {
                        self.report_execution(db,&session,&sub,true)?;
                        save_turn(db, &key, id.as_deref().ok_or(Error::InvalidOperation)?, point, None)?;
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
                        ("waiting"|"parked", Phase::Running) if matches!(current_turn_boundary(), Some(TurnBoundary::Dispatch)) && !blocked(db, &workspace)? => {
                            let changed = db.execute("DELETE FROM turn_points WHERE session=? AND submission=? AND attempt=? AND run=?",
                                params![session,sub,key.attempt,id]).map_err(unavailable)?;
                            if changed != 1 { return Err(Error::UnsafeResume); }
                        }
                        ("waiting"|"parked", Phase::Cancelled | Phase::Finished | Phase::NeedsReview) => {}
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
                        self.device_for(db,&session,&sub)?;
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
             SET phase=?1,run=?2,payload=CASE WHEN ?1 IN ('running','waiting','consumed') THEN payload ELSE NULL END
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
pub fn manual_resume(
    dir: &Path,
    workspace: &str,
    revision: u64,
) -> io::Result<serde_json::Value> {
    if !dir.join("execution-recovery.db").is_file() || workspace.trim().is_empty() {
        return Err(io::Error::other("recovery journal or workspace missing"));
    }
    let _guard = crate::paths::lock_data_dir(dir)?;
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
pub fn quarantine(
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
        Some(crate::paths::lock_data_dir(dir)?)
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
    let external = external_effects::inspect(&tx, workspace)?;
    Ok(
        serde_json::json!({"revision":revision,"pending":pending,"pending_manual":manual,"external_effects":external}),
    )
}

#[cfg(test)]
#[path = "../tests/unit/journal.rs"]
mod tests;
