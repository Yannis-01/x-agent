//! 中断的输入不能重放。只有工具仍可能产生未核实的副作用时，才需要隔离整个工作区。
use super::{Error, external_effects, unavailable};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io, path::Path};

impl core_runtime_services::recovery::WorkspaceReview for super::Journal {
    fn quarantined(&self, workspace: &str) -> Result<bool, Error> {
        let db = self.db.lock().map_err(|_| Error::Unavailable)?;
        blocked(&db, workspace)
    }
}

// 运行时和离线命令共用同一个实时投影，旧日志不迁移、不清表。awaiting 尚未通过审批。
// 未识别的工具状态按未核实处理，不能用上一尝试或其他调用的回执解除隔离。
pub(super) fn install(db: &Connection) -> io::Result<()> {
    db.execute_batch(
        "CREATE TEMP VIEW recovery_review AS
         SELECT i.seq,i.session,i.submission,i.attempt,i.workspace,
                (SELECT count(*) FROM evidence e
                 WHERE e.session=i.session AND e.submission=i.submission
                   AND e.attempt=i.attempt AND e.run=i.run
                   AND e.state NOT IN ('completed','not_executed','awaiting')) AS unresolved
         FROM inputs i WHERE i.phase='needs_review'",
    )
    .map_err(io::Error::other)
}

pub(super) fn blocked(db: &Connection, workspace: &str) -> Result<bool, Error> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_review WHERE workspace=? AND unresolved>0)",
        [workspace],
        |row| row.get(0),
    )
    .map_err(unavailable)
}

fn inspect_or_update(
    dir: &Path,
    workspace: &str,
    update: bool,
    action: impl FnOnce(&Connection) -> io::Result<Value>,
) -> io::Result<Value> {
    let path = dir.join("execution-recovery.db");
    if workspace.trim().is_empty() || !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "workspace or recovery journal missing",
        ));
    }
    let _guard = update
        .then(|| super::super::lock_data_dir(dir))
        .transpose()?;
    let (flags, behavior) = if update {
        (
            OpenFlags::SQLITE_OPEN_READ_WRITE,
            TransactionBehavior::Immediate,
        )
    } else {
        (
            OpenFlags::SQLITE_OPEN_READ_ONLY,
            TransactionBehavior::Deferred,
        )
    };
    let mut db = Connection::open_with_flags(path, flags).map_err(io::Error::other)?;
    install(&db)?;
    let tx = db
        .transaction_with_behavior(behavior)
        .map_err(io::Error::other)?;
    let result = action(&tx)?;
    tx.commit().map_err(io::Error::other)?;
    Ok(result)
}

/// 仅超时未执行、仍持有完整输入的记录允许逐条重排。
pub(crate) fn manual_resume(dir: &Path, workspace: &str, revision: u64) -> io::Result<Value> {
    inspect_or_update(dir, workspace, true, |db| {
        if blocked(db, workspace).map_err(|_| io::Error::other("check workspace"))? {
            return Err(io::Error::other("workspace still quarantined"));
        }
        let count = db.execute(
            "UPDATE inputs SET phase='queued',created=unixepoch(),seq=(SELECT max(seq)+1 FROM inputs)
             WHERE seq=? AND workspace=? AND phase='pending_manual' AND payload IS NOT NULL AND run IS NULL",
            params![revision,workspace],
        ).map_err(io::Error::other)?;
        if count != 1 {
            return Err(io::Error::other("manual resume revision changed"));
        }
        Ok(json!({"queued":1}))
    })
}

/// 已开始的任务只能在核对后关闭，不能重新提交原始提示词。
pub(crate) fn dismiss(dir: &Path, workspace: &str, revision: u64) -> io::Result<Value> {
    inspect_or_update(dir, workspace, true, |db| {
        let count = db
            .execute(
                "UPDATE inputs SET phase='cancelled',payload=NULL WHERE seq IN
                (SELECT seq FROM recovery_review WHERE workspace=? AND seq=? AND unresolved=0)",
                params![workspace, revision],
            )
            .map_err(io::Error::other)?;
        if count != 1 {
            return Err(io::Error::other("paused task revision changed"));
        }
        Ok(json!({"dismissed":1,"revision":revision}))
    })
}

// 隔离集合可能因旧记录补齐回执而缩小，最大序号不一定变化。版本绑定整个集合，
// 并限制到 JSON 客户端可以无损表示的整数范围。
fn revision(workspace: &str, blockers: &[Value]) -> Option<u64> {
    if blockers.is_empty() {
        return None;
    }
    let digest = Sha256::digest(json!([workspace, blockers]).to_string().as_bytes());
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&digest[..8]);
    Some((u64::from_be_bytes(bytes) >> 11).max(1))
}

pub(crate) fn quarantine(dir: &Path, workspace: &str, expected: Option<u64>) -> io::Result<Value> {
    inspect_or_update(dir, workspace, expected.is_some(), |db| {
        let mut query = db
            .prepare(
                "SELECT seq,session,submission,attempt,unresolved FROM recovery_review
             WHERE workspace=? ORDER BY seq",
            )
            .map_err(io::Error::other)?;
        let rows = query
            .query_map([workspace], |row| {
                Ok((
                    row.get::<_, u64>(0)?,
                    row.get::<_, u64>(4)?,
                    json!({
                        "session":row.get::<_,String>(1)?, "submission":row.get::<_,String>(2)?,
                        "attempt":row.get::<_,u64>(3)?
                    }),
                ))
            })
            .map_err(io::Error::other)?;
        let (mut pending, mut paused, mut blockers) = (Vec::new(), Vec::new(), Vec::new());
        for row in rows {
            let (seq, unresolved, mut record) = row.map_err(io::Error::other)?;
            if unresolved == 0 {
                record["revision"] = json!(seq);
                paused.push(record);
            } else {
                blockers.push(json!([seq, unresolved, record]));
                pending.push(record);
            }
        }
        let revision = revision(workspace, &blockers);
        if let Some(rev) = expected {
            if revision != Some(rev) {
                return Err(io::Error::other("quarantine revision changed"));
            }
            let count = db
                .execute(
                    "UPDATE inputs SET phase='cancelled',payload=NULL WHERE seq IN
                    (SELECT seq FROM recovery_review WHERE workspace=? AND unresolved>0)",
                    [workspace],
                )
                .map_err(io::Error::other)?;
            if count != pending.len() {
                return Err(io::Error::other("quarantine revision changed"));
            }
            return Ok(json!({"cleared":count,"revision":rev}));
        }
        let mut query = db
            .prepare(
                "SELECT seq,session,submission,attempt FROM inputs
             WHERE workspace=? AND phase='pending_manual' ORDER BY seq",
            )
            .map_err(io::Error::other)?;
        let manual = query
            .query_map([workspace], |row| {
                Ok(json!({
                    "revision":row.get::<_,u64>(0)?, "session":row.get::<_,String>(1)?,
                    "submission":row.get::<_,String>(2)?, "attempt":row.get::<_,u64>(3)?
                }))
            })
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        let external = external_effects::inspect(db, workspace)?;
        Ok(
            json!({"revision":revision,"pending":pending,"paused":paused,
                 "pending_manual":manual,"external_effects":external}),
        )
    })
}
