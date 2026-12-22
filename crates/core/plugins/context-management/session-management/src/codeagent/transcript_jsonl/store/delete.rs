//! 删除事务：先置不可逆栅栏并清空队列，再完成文件与会话目录清除。

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use context_management_contracts::transcript::transcript::{DeleteReport, TranscriptError};
use core_contracts::SessionId;
use tokio::task::spawn_blocking;

use super::{JsonlStore, LOG_TARGET, session_dir_of};
use crate::codeagent::transcript_jsonl::layout::validate_session_id;
use crate::codeagent::transcript_jsonl::load::LoadCache;
use crate::codeagent::transcript_jsonl::write_engine::WriteEngine;

pub(super) struct DeletePlan {
    /// 会话主文件（为 `None` 时只清数据目录，例如会话没有主转录文件），后续是已知的子代理文件。
    files: Vec<PathBuf>,
    dir: PathBuf,
    unflushed_count: u32,
}

impl JsonlStore {
    pub(super) async fn delete_inner(
        &self,
        session_id: &SessionId,
        await_deletion: bool,
    ) -> Result<DeleteReport, TranscriptError> {
        validate_session_id(session_id)?;
        let report = |unflushed_count, file_removed| DeleteReport {
            session_id: session_id.as_str().to_owned(),
            unflushed_count,
            file_removed,
            awaited: await_deletion,
        };
        // 与迁移互斥：先拿会话级迁移锁的写锁，再解析待删路径。这样并发 `cd` 迁移要么已经完成
        // （这里按新位置删），要么被删除栅栏挡住（迁移侧看到 `is_deleted` 就收手），不会出现
        // "删除方按旧路径 unlink 落空、转录残留在新目录"的窗口。
        let relocation = self.relocation_lock(session_id).write_owned().await;
        let Some(plan) = self.plan_deletion(session_id) else {
            return Ok(report(0, await_deletion.then_some(false)));
        };
        if await_deletion {
            let _relocation = relocation;
            let removed = finish_deletion(
                self.engine.clone(),
                Arc::clone(&self.cache),
                plan.files,
                plan.dir,
                Arc::clone(&self.pending_deletions),
                session_id.clone(),
                plan.unflushed_count,
            )
            .await;
            return Ok(report(plan.unflushed_count, Some(removed)));
        }
        let engine = self.engine.clone();
        let cache = Arc::clone(&self.cache);
        let pending = Arc::clone(&self.pending_deletions);
        let session = session_id.clone();
        tokio::spawn(async move {
            // 迁移锁随即将 unlink 的后台任务一起活到结束。
            let _relocation = relocation;
            finish_deletion(
                engine,
                cache,
                plan.files,
                plan.dir,
                pending,
                session,
                plan.unflushed_count,
            )
            .await;
        });
        Ok(report(plan.unflushed_count, None))
    }

    /// 栅栏先于路径查找；pending_count 在队列被栅栏清除前读取。
    ///
    /// 主转录文件找不到时回退到会话数据目录：禁用持久化的会话不写转录，主转录先被清掉的会话
    /// 也只剩目录，两者的 `media/`、`subagents/` 仍要随删除一起清掉。目录也找不到才是真的没有
    /// 东西可删。
    fn plan_deletion(&self, session_id: &SessionId) -> Option<DeletePlan> {
        self.deleted.write().unwrap().insert(session_id.clone());
        if let Some(plan) = self.pending_deletions.lock().unwrap().remove(session_id) {
            return Some(plan);
        }
        let state = self.sessions.lock().unwrap().remove(session_id);
        let cached = self.path_cache.lock().unwrap().remove(session_id);
        let (file, dir) = match &state {
            Some(state) => (Some(state.file.clone()), state.dir.clone()),
            None => match cached
                .or_else(|| self.layout.find_session_file(session_id.as_str()))
                // 子代理会话没有自己的主文件：按「父目录 + 精确文件名」两级反查。
                .or_else(|| self.layout.find_session_agent_file(session_id.as_str()))
            {
                Some(file) => {
                    let dir = session_dir_of(&file, session_id);
                    (Some(file), dir)
                }
                // 没有主转录文件：会话仍可能留有数据目录（媒体、子代理记录）。
                None => (None, self.layout.find_session_dir(session_id.as_str())?),
            },
        };
        let mut files: Vec<PathBuf> = file.into_iter().collect();
        if let Some(state) = &state {
            files.extend(
                state
                    .sidechains
                    .lock()
                    .unwrap()
                    .values()
                    .map(|agent| agent.file.clone()),
            );
        }
        let count = files
            .iter()
            .map(|path| self.engine.pending_count(path))
            .sum::<usize>();
        // 主文件不在会话目录下，两者都须栅栏。
        if let Some(file) = files.first() {
            self.engine.fence_dir(file.clone());
        }
        self.engine.fence_dir(dir.clone());
        Some(DeletePlan {
            files,
            dir,
            unflushed_count: u32::try_from(count).unwrap_or(u32::MAX),
        })
    }
}

/// 等待在途 drain → unlink 主文件 → 删除会话目录 → 失效主/侧链读取缓存。
async fn finish_deletion(
    engine: WriteEngine,
    cache: Arc<LoadCache>,
    files: Vec<PathBuf>,
    dir: PathBuf,
    pending: Arc<Mutex<HashMap<SessionId, DeletePlan>>>,
    session_id: SessionId,
    unflushed_count: u32,
) -> bool {
    engine.wait_active_drain().await;
    let retry_files = files.clone();
    let retry_dir = dir.clone();
    let (main, agents) = split_main_file(&files);
    let removed = match main {
        Some(main) => unlink_transcript(main).await,
        // 没有主转录文件：这次删除只清数据目录。
        None => false,
    };
    let dir_removed = remove_session_dir(&dir).await;
    if let Some(main) = main {
        cache.invalidate(main);
    }
    for agent in agents {
        cache.invalidate(agent);
    }
    if !dir_removed {
        pending.lock().unwrap().insert(
            session_id,
            DeletePlan {
                files: retry_files,
                dir: retry_dir,
                unflushed_count,
            },
        );
        return false;
    }
    removed
}

/// 待删文件列表按「主文件在首位、其后是子代理文件」拆开；只清数据目录时主文件为 `None`。
fn split_main_file(files: &[PathBuf]) -> (Option<&PathBuf>, &[PathBuf]) {
    match files.split_first() {
        Some((main, agents)) => (Some(main), agents),
        None => (None, &[]),
    }
}

async fn unlink_transcript(main: &Path) -> bool {
    match spawn_blocking({
        let main = main.to_path_buf();
        move || fs::remove_file(&main)
    })
    .await
    {
        Ok(Ok(())) => true,
        Ok(Err(error)) if error.kind() == ErrorKind::NotFound => {
            agent_telemetry::event!(Debug, "transcript file already absent");
            tracing::debug!(target: LOG_TARGET, "transcript file already absent");
            false
        }
        Ok(Err(error)) => {
            agent_telemetry::event!(Warn, "unlink transcript failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = crate::diagnostics::io_error_type(&error) }, "unlink transcript failed");
            false
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "unlink task failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = crate::diagnostics::join_error_type(&error) }, "unlink task failed");
            false
        }
    }
}

async fn remove_session_dir(dir: &Path) -> bool {
    match spawn_blocking({
        let dir = dir.to_path_buf();
        move || fs::remove_dir_all(&dir)
    })
    .await
    {
        Ok(Ok(())) => return true,
        Ok(Err(error)) if error.kind() == ErrorKind::NotFound => {
            agent_telemetry::event!(Debug, "session dir already absent");
            tracing::debug!(target: LOG_TARGET, "session dir already absent");
            return true;
        }
        Ok(Err(error)) => {
            agent_telemetry::event!(Warn, "remove session dir failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = crate::diagnostics::io_error_type(&error) }, "remove session dir failed");
            return false;
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "remove session dir task failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = crate::diagnostics::join_error_type(&error) }, "remove session dir task failed");
            return false;
        }
    }
}
