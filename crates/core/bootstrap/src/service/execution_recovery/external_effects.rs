//! External effects are reconciled independently of the session checkpoint.
//! Only the original provider can resolve or redeem its durable reservation.
use super::{
    Connection, Error, Journal, ReceiptLookup, SessionReceipts, ToolReceipt, io, params,
    unavailable,
};
use codeagent_plugin_mcp::receipts::{
    Channel, Operation, Outcome, Provider, ReceiptClient, ReceiptJournal,
};
use mcp_contracts::McpError;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    server: String,
    tool: String,
    authority: String,
    #[serde(default)]
    retry: bool,
}

#[derive(Default, Clone)]
pub(super) struct External {
    policies: Arc<BTreeMap<(String, String), Policy>>,
    client: Arc<Mutex<Option<ReceiptClient>>>,
}

impl External {
    pub(super) fn parse(config: &Value) -> io::Result<Self> {
        let Some(entries) = config.pointer("/recovery/mcp_receipts") else {
            return Ok(Self::default());
        };
        let mut policies = BTreeMap::new();
        for p in serde_json::from_value::<Vec<Policy>>(entries.clone())? {
            if [&p.server, &p.tool, &p.authority]
                .iter()
                .any(|s| s.trim().is_empty() || s.len() > 256)
                || policies
                    .insert((p.server.clone(), p.tool.clone()), p)
                    .is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid or duplicate MCP receipt policy",
                ));
            }
        }
        Ok(Self {
            policies: Arc::new(policies),
            ..Self::default()
        })
    }

    pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
        db.execute_batch("CREATE TABLE IF NOT EXISTS external_effects(
            session TEXT NOT NULL,submission TEXT NOT NULL,attempt INTEGER NOT NULL,run TEXT NOT NULL,
            call TEXT NOT NULL,op_key TEXT NOT NULL UNIQUE,digest TEXT NOT NULL,
            server TEXT NOT NULL,tool TEXT NOT NULL,authority TEXT NOT NULL,binding TEXT NOT NULL,
            retry INTEGER NOT NULL,principal TEXT NOT NULL,state TEXT NOT NULL,output TEXT,
            PRIMARY KEY(session,submission,attempt,run,call));
            CREATE TRIGGER IF NOT EXISTS finish_external AFTER UPDATE OF state ON evidence
            WHEN NEW.state IN ('completed','not_executed')
            BEGIN UPDATE external_effects SET state=NEW.state
            WHERE session=NEW.session AND submission=NEW.submission AND attempt=NEW.attempt
            AND run=NEW.run AND call=NEW.call; END;
            CREATE TRIGGER IF NOT EXISTS forget_external AFTER UPDATE OF phase ON inputs
            WHEN NEW.phase IN ('cancelled','finished')
            BEGIN DELETE FROM external_effects WHERE session=NEW.session AND submission=NEW.submission; END;")
    }

    fn policy(&self, p: &Provider<'_>) -> Option<&Policy> {
        self.policies
            .get(&(p.entry.name.clone(), p.tool.clone()))
            .filter(|rule| rule.authority == p.authority)
    }
}

fn hash(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}

// Include the effective transport and source, never persist credentials or raw arguments.
fn binding(p: &Provider<'_>) -> String {
    let e = p.entry;
    hash(&json!([
        e.name,
        e.scope,
        e.config_path,
        e.transport,
        e.tool_overrides,
        p.authority,
        p.tool,
        p.schema
    ]))
}

impl Journal {
    fn retry_principal(&self, db: &Connection, session: &str, sub: &str) -> Result<String, Error> {
        Ok(match self.device_for(db, session, sub)? {
            Some(actor) => hash(&json!([actor.owner, actor.digest])),
            None => "launcher".into(),
        })
    }
}

impl ReceiptJournal for Journal {
    fn attach(&self, client: ReceiptClient) {
        if let Ok(mut slot) = self.external.client.lock() {
            *slot = Some(client);
        }
    }

    fn prepare(
        &self,
        session: &str,
        run: &str,
        call: &str,
        p: &Provider<'_>,
        args: &Value,
    ) -> Result<Option<Operation>, McpError> {
        let Some(rule) = self.external.policy(p) else {
            return Ok(None);
        };
        let source = binding(p);
        self.transaction(|db| {
            self.check_effect_grant(db,session,run)?;
            let (sub, attempt, key): (String, u64, String) = db.query_row(
                "SELECT i.submission,i.attempt,lower(hex(randomblob(32))) FROM inputs i
                 JOIN evidence e USING(session,submission,attempt,run)
                 WHERE i.session=? AND i.run=? AND i.boot=? AND i.phase='running' AND e.call=? AND e.state='started'",
                 params![session,run,self.boot,call],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))
                 .map_err(unavailable)?;
            let principal = self.retry_principal(db,session,&sub)?;
            let digest = hash(&json!([key, session, sub, attempt, run, call, source, principal, args]));
            db.execute("INSERT INTO external_effects
                (session,submission,attempt,run,call,op_key,digest,server,tool,authority,binding,retry,principal,state)
                VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,'pending')",
                params![session,sub,attempt,run,call,key,digest,rule.server,p.tool,p.authority,source,
                    p.idempotent && rule.retry,principal]).map_err(unavailable)?;
            Ok(Some(Operation { key, digest, tool: p.tool.clone(), authority: p.authority.clone() }))
        }).map_err(|_|McpError::Unavailable("cannot reserve MCP operation identity".into()))
    }
}

pub(super) struct Attempt<'a> {
    pub session: &'a str,
    pub sub: &'a str,
    pub attempt: u64,
    pub run: &'a str,
    pub workspace: &'a str,
}

struct Pending {
    call: String,
    op: Operation,
    server: String,
    binding: String,
    state: String,
    retry: bool,
}

impl Pending {
    fn matches(&self, channel: &Channel, external: &External) -> bool {
        channel
            .provider()
            .is_some_and(|p| external.policy(&p).is_some() && binding(&p) == self.binding)
    }
}

impl Journal {
    pub(in crate::service) fn bind_receipts(
        &self,
        config: codeagent_plugin_mcp::McpConfig,
    ) -> codeagent_plugin_mcp::McpConfig {
        if self.external.policies.is_empty() {
            config
        } else {
            config.with_receipts(Arc::new(self.clone()))
        }
    }

    /// Reserve the sole retry before sending anything. A crash in retrying
    /// permits another lookup only. Never borrow a device or team grant.
    fn reserve_retry(&self, effect: &Pending, workspace: &str) -> bool {
        self.transaction(|db| {
            let (session, sub): (String, String) = db.query_row(
                "SELECT session,submission FROM external_effects WHERE op_key=?",
                [&effect.op.key],|row|Ok((row.get(0)?,row.get(1)?))).map_err(unavailable)?;
            let principal = self.retry_principal(db, &session, &sub)?;
            db.execute("UPDATE external_effects AS x SET state='retrying'
                WHERE op_key=? AND digest=? AND binding=? AND retry=1 AND principal=? AND state='pending'
                AND EXISTS(SELECT 1 FROM inputs i JOIN evidence e USING(session,submission,attempt,run)
                  WHERE i.session=x.session AND i.submission=x.submission AND i.attempt=x.attempt
                  AND i.run=x.run AND i.workspace=? AND i.boot<>? AND i.phase='running'
                  AND e.call=x.call AND e.state='started' AND i.created BETWEEN unixepoch()-? AND unixepoch()
                  AND NOT EXISTS(SELECT 1 FROM local_work_items w WHERE w.session=i.session)
                  AND NOT EXISTS(SELECT 1 FROM inputs other
                    WHERE other.workspace=i.workspace AND other.phase='needs_review')
                  AND NOT EXISTS(SELECT 1 FROM inputs y JOIN evidence z USING(session,submission,attempt,run)
                    WHERE y.workspace=i.workspace AND y.phase NOT IN ('finished','cancelled')
                    AND z.state IN ('started','unknown') AND (y.seq<>i.seq OR z.call<>e.call)))",
                params![effect.op.key,effect.op.digest,effect.binding,principal,workspace,self.boot,self.window])
                .map(|n| n==1).map_err(unavailable)
        }).unwrap_or(false)
    }

    fn finish_effect(&self, effect: &Pending, outcome: Outcome) -> io::Result<()> {
        let (state, output) = match outcome {
            Outcome::Completed(out) => ("completed", Some(out)),
            Outcome::NotExecuted => ("not_executed", None),
            Outcome::Unknown => ("unknown", None),
        };
        self.transaction(|db| {
            let n=db.execute("UPDATE external_effects AS x SET state=?,output=?
                WHERE op_key=? AND digest=? AND binding=? AND state=?
                AND EXISTS(SELECT 1 FROM inputs i WHERE i.session=x.session AND i.submission=x.submission
                  AND i.attempt=x.attempt AND i.run=x.run AND i.phase IN ('running','needs_review') AND i.boot<>?)",
                 params![state,output,effect.op.key,effect.op.digest,effect.binding,effect.state,self.boot]).map_err(unavailable)?;
            if n==0 {return Ok(())}
            let n=db.execute("UPDATE evidence AS e SET state=? FROM external_effects x
                WHERE x.op_key=? AND e.session=x.session AND e.submission=x.submission AND e.attempt=x.attempt
                AND e.run=x.run AND e.call=x.call AND e.state IN ('started','unknown')",
                params![state,effect.op.key]).map_err(unavailable)?;
            if n!=1 {return Err(Error::StaleAttempt)}
            Ok(())
        }).map_err(|_|io::Error::other("reconcile MCP operation"))
    }

    async fn resolve_one(
        &self,
        client: &ReceiptClient,
        effect: &mut Pending,
        workspace: &str,
    ) -> Outcome {
        // Startup connects configured servers asynchronously. Wait only for
        // registration, never retry a lookup RPC with an ambiguous outcome.
        let channel = loop {
            if let Some(channel) = client.open(&effect.server, &effect.op.tool).await {
                break channel;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        if !effect.matches(&channel, &self.external) {
            return Outcome::Unknown;
        }
        let outcome = channel.lookup(&effect.op).await;
        if outcome != Outcome::NotExecuted || !effect.retry || effect.state != "pending" {
            return outcome;
        }
        let allowed = channel.provider().is_some_and(|p| {
            p.idempotent
                && binding(&p) == effect.binding
                && self.external.policy(&p).is_some_and(|policy| policy.retry)
        });
        if !allowed || !self.reserve_retry(effect, workspace) {
            return Outcome::NotExecuted;
        }
        effect.state = "retrying".into();
        channel.retry_reserved(&effect.op).await
    }

    pub(super) async fn reconcile_external(
        &self,
        identity: Attempt<'_>,
        receipts: &SessionReceipts<'_>,
        deadline: Instant,
    ) -> io::Result<()> {
        let Attempt {
            session,
            sub,
            attempt,
            run,
            workspace,
        } = identity;
        let Some(client) = self.external.client.lock().ok().and_then(|s| s.clone()) else {
            return Ok(());
        };
        let pending = self.transaction(|db| {
            let mut q=db.prepare("SELECT x.call,x.op_key,x.digest,x.authority,x.tool,x.server,x.binding,x.state,x.retry
                FROM external_effects x JOIN evidence e USING(session,submission,attempt,run,call)
                WHERE x.session=? AND x.submission=? AND x.attempt=? AND x.run=?
                AND x.state IN ('pending','retrying','unknown') AND e.state IN ('started','unknown')")
                .map_err(unavailable)?;
            q.query_map(params![session,sub,attempt,run],|r|Ok(Pending{
                call:r.get(0)?,op:Operation{key:r.get(1)?,digest:r.get(2)?,authority:r.get(3)?,tool:r.get(4)?},
                server:r.get(5)?, binding:r.get(6)?,state:r.get(7)?, retry:r.get(8)?,
            })).map_err(unavailable)?.collect::<Result<Vec<_>,_>>().map_err(unavailable)
        }).map_err(|_|io::Error::other("read MCP operation identities"))?;
        for mut effect in pending {
            let result = match receipts.lookup(&effect.call) {
                ToolReceipt::Confirmed => continue,
                ToolReceipt::Conflict => Outcome::Unknown,
                ToolReceipt::Missing if Instant::now() >= deadline => Outcome::Unknown,
                ToolReceipt::Missing => {
                    let limit = deadline.min(Instant::now() + Duration::from_secs(2));
                    timeout_at(limit, self.resolve_one(&client, &mut effect, workspace))
                        .await
                        .unwrap_or(Outcome::Unknown)
                }
            };
            self.finish_effect(&effect, result)?;
        }
        Ok(())
    }
}

// Only the local quarantine inspection command returns the recovered result.
// Older journals can still be inspected without starting a new kernel.
pub(super) fn inspect(db: &Connection, workspace: &str) -> io::Result<Vec<Value>> {
    let exists:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='external_effects')",
        [],|r|r.get(0)).map_err(io::Error::other)?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut q = db
        .prepare(
            "SELECT x.session,x.submission,x.attempt,x.call,x.server,x.tool,x.state,x.output
        FROM external_effects x JOIN inputs i USING(session,submission,attempt,run)
        WHERE i.phase='needs_review' AND i.workspace=? ORDER BY i.seq,x.call",
        )
        .map_err(io::Error::other)?;
    q.query_map([workspace],|r|Ok(json!({
        "session":r.get::<_,String>(0)?,"submission":r.get::<_,String>(1)?,"attempt":r.get::<_,u64>(2)?,
        "call":r.get::<_,String>(3)?,"server":r.get::<_,String>(4)?,"tool":r.get::<_,String>(5)?,
        "state":r.get::<_,String>(6)?,"output":r.get::<_,Option<String>>(7)?
    }))).map_err(io::Error::other)?.collect::<Result<Vec<_>,_>>().map_err(io::Error::other)
}

#[cfg(test)]
#[path = "../../../tests/unit/service/execution_recovery/external_effects.rs"]
mod tests;
