//! `cd` 用的转录迁移：先落盘，再把会话主文件与会话目录搬到新项目目录，最后同步进程内登记与路径索引。
//!
//! 迁移目标 = 本 store 的布局用 `to_working_directory` 推出的项目目录：
//! `{projects}/{sanitize(to_working_directory)}/{sid}.jsonl` 与会话目录 `.../{sid}/`（子代理转录在
//! 会话目录下，随它一起搬）。
//!
//! 迁移顺序与失败语义：
//! 1. 取会话级迁移锁的**写锁**（与追加 / 创建 / flush 的读锁互斥，见下文锁序）；
//! 2. `flush` 达到耐久边界（迁移开始前已入队的批次都写进**旧**文件，随后随文件一起搬走）；
//! 3. 等在途写批次结束（写引擎单写者锁 `wait_active_drain`）；
//! 4. 目标位置已被占用 → `BackendError`，源文件原样留在原位；
//! 5. 主文件 `rename`，跨卷 / 目标项目目录不存在等失败回退 `copy + remove`；会话目录同样处理，
//!    失败时把已经搬走的主文件搬回来——不出现"主文件在新目录、会话目录在旧目录"的半迁移；
//! 6. 成功后才替换登记项（`file` / `dir`）与路径索引，后续 `append_entry` / `read_events` 落到新位置。
//!
//! 会话未登记或源转录不在盘上（没有转录）→ `BackendUnavailable`。
//!
//! # 与并发追加 / 创建 / flush 的互斥
//! 迁移与写入路径共用同一把会话级锁 `JsonlStore::relocate_locks`（每个会话一个 `tokio::sync::RwLock`）：
//! 追加、`create_transcripts`、`flush` 持**读锁**覆盖各自"解析写入目标 → 入队或落盘"的段落，迁移持
//! **写锁**覆盖"flush → 搬文件 → 换登记项"整段。原本"追加先解析到旧路径、迁移搬完后再按旧路径建文件"
//! 的窗口因此关闭：迁移期间不可能有追加入队到旧路径，迁移完成后的追加一定解析到新登记项。
//!
//! 锁序（单向，无环）：
//! - 写锁**只**由迁移获取，且是在不持有任何其他锁时获取；写锁内依次调用 `flush` 主体（`flush_queues`）
//!   与 `wait_active_drain`，二者只取写引擎的单写者锁，从不反过来要迁移锁；
//! - 追加的读锁在 `operation` / `uuid` 锁之后、`SessionState` / `engine.queues` 等同步锁之前获取；
//!   `create_transcripts` / `flush` 的读锁是各自校验之后的第一步。写引擎单写者锁与 `LoadCache` 内部
//!   从不获取迁移锁，因此"迁移锁 → 写引擎锁"这一方向不会成环；
//! - 追加在入队后立即释放读锁，写回执只等写引擎的 oneshot，不等迁移锁。
//!
//! 写锁必须跨 `.await` 持有到搬运动作结束：搬运本身在 `spawn_blocking` 上执行，且期间要保证没有
//! 追加能解析到旧路径。临界区内只包含磁盘搬运与已入队批次的排空，不额外等待其他调用方的锁。
//! 迁移失败（目标占用、io 错误）时源文件留在原位，登记项不动，`SessionState` 不换。
//!
//! `flush` 与 `create_transcripts` 的写入段落同样受读锁保护；迁移内部直接调用不取锁的 `flush_queues`：
//! 它已持写锁，再取读锁会自锁（`tokio::sync::RwLock` 写者优先，后来的读锁会排在写锁后面）。
//!
//! 删除侧（`store/delete.rs`）也在同一把锁上：删除先取会话级迁移锁的**写锁**，再解析待删路径并
//! unlink（后台删除把 owned 守卫移交进任务，活到 unlink 结束）。因此删除与搬运动作严格互斥：
//! 要么迁移先完成、删除按新位置删，要么删除先置栅栏、本模块在搬运前/后各查一次 `is_deleted` 后
//! 收手并保持登记项不动；不会出现"删除方按旧路径 unlink 落空、转录残留新目录"的窗口。

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::transcript::transcript::TranscriptError;
use core_contracts::SessionId;
use tokio::task::spawn_blocking;

use super::{JsonlStore, LOG_TARGET, SessionState, delete_fenced, unavailable};
use crate::codeagent::transcript_jsonl::layout::validate_session_id;
use crate::codeagent::transcript_jsonl::write_engine::create_private_dir_all;

/// 磁盘搬运的结果：区分"迁移成功"与各类可上报的失败，避免把路径写进错误原因。
enum MoveOutcome {
    /// 主文件（与会话目录）都已搬到新项目目录。
    Moved,
    /// 目标位置已有该会话的转录或会话目录。
    TargetOccupied,
    /// 源转录不在盘上：没有可迁移的转录。
    SourceMissing,
    /// io 失败；`rollback_failed` 表示主文件已搬走且回滚失败（半迁移）。
    Failed {
        reason: String,
        rollback_failed: bool,
    },
}

impl JsonlStore {
    pub(super) async fn relocate_inner(
        &self,
        session_id: &SessionId,
        to_working_directory: &Path,
    ) -> Result<(), TranscriptError> {
        validate_session_id(session_id)?;
        // 0. 会话级写锁：与追加 / 创建 / flush 的读锁互斥（锁序见模块文档）。取锁前不持任何其他锁，
        //    因此不存在反向等待。
        let relocation = self.relocation_lock(session_id);
        let _relocation = relocation.write().await;
        // 1. 先落盘：与 flush 同语义的耐久边界。这里用不取锁的主体，否则读锁重入会自锁。
        self.flush_queues(session_id).await?;
        if self.is_deleted(session_id) {
            return Err(delete_fenced(session_id));
        }
        // 2. 没有登记项就没有转录可迁移。
        let Some(state) = self.registered(session_id) else {
            return Err(unavailable(session_id));
        };
        let source_file = state.file.clone();
        let source_dir = state.dir.clone();
        let target_file = self
            .layout
            .session_file(to_working_directory, session_id.as_str());
        let target_dir = self
            .layout
            .session_dir(to_working_directory, session_id.as_str());
        // 目标项目目录与当前项目目录相同：幂等成功，不搬文件。
        if target_file == source_file {
            return Ok(());
        }
        // 3. 等在途写批次结束再搬：写锁已排除"解析目标 → 入队"的后来者，这里只需保证已取出的批次
        //    不会在搬动文件的同一时刻写旧路径。
        self.engine.wait_active_drain().await;
        let plan = MovePlan {
            source_file: source_file.clone(),
            source_dir: source_dir.clone(),
            target_file: target_file.clone(),
            target_dir: target_dir.clone(),
        };
        let outcome = spawn_blocking(move || move_transcripts(&plan))
            .await
            .map_err(|error| {
                io_error(
                    session_id,
                    format!("transcript relocation task failed: {error}"),
                )
            })?;
        match outcome {
            MoveOutcome::Moved => {}
            MoveOutcome::TargetOccupied => {
                return Err(TranscriptError::BackendError {
                    session_id: session_id.as_str().to_owned(),
                    reason: "target transcript already exists".to_owned(),
                });
            }
            MoveOutcome::SourceMissing => return Err(unavailable(session_id)),
            MoveOutcome::Failed {
                reason,
                rollback_failed,
            } => {
                if rollback_failed {
                    // 主文件已在新项目目录、会话目录仍在旧目录：上报迁移失败并保留现场，供人工诊断。
                    agent_telemetry::event!(
                        Error,
                        "transcript_relocation_partially_applied",
                        session_id = session_id.as_str(),
                    );
                    tracing::error!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        rollback_failed,
                        "transcript_relocation_partially_applied"
                    );
                }
                return Err(io_error(session_id, reason));
            }
        }
        // 迁移期间被删除：登记项已被删除事务摘掉，本次迁移结果按已删除处理（不重新登记）。
        if self.is_deleted(session_id) {
            return Err(delete_fenced(session_id));
        }
        // 4. 替换登记项：会话的全部路径都从这里派生，换掉它之后写入与读取都落到新位置。
        let replacement = Arc::new(SessionState::new(target_file.clone(), target_dir.clone()));
        let old_agents = {
            let mut sessions = self.sessions.lock().unwrap();
            match sessions.get(session_id) {
                // 迁移期间登记项被换掉（并发迁移/重建）：不动新登记项，按后端内部冲突上报。
                Some(current) if !Arc::ptr_eq(current, &state) => {
                    agent_telemetry::event!(
                        Warn,
                        "transcript_relocation_registration_changed",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        "transcript_relocation_registration_changed"
                    );
                    return Err(TranscriptError::BackendError {
                        session_id: session_id.as_str().to_owned(),
                        reason: "session registration changed during relocation".to_owned(),
                    });
                }
                _ => {}
            }
            sessions.insert(session_id.clone(), replacement);
            state
                .sidechains
                .lock()
                .unwrap()
                .values()
                .map(|agent| agent.file.clone())
                .collect::<Vec<_>>()
        };
        self.path_cache
            .lock()
            .unwrap()
            .insert(session_id.clone(), target_file.clone());
        // 旧路径的读取缓存必须先失效：否则读路径可能把旧文件内容当成当前转录（新文件尚未加载过，
        // 但同一会话以前在新项目目录里待过时可能留有旧缓存）。
        self.cache.invalidate(&source_file);
        self.cache.invalidate(&target_file);
        for agent in old_agents {
            self.cache.invalidate(&agent);
            if let Some(target_agent) = agent_target(&agent, &source_dir, &target_dir) {
                self.cache.invalidate(&target_agent);
            }
        }
        agent_telemetry::event!(
            Info,
            "transcript_relocated",
            session_id = session_id.as_str()
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "transcript_relocated"
        );
        Ok(())
    }
}

/// 一次迁移涉及的四个路径。
struct MovePlan {
    source_file: PathBuf,
    source_dir: PathBuf,
    target_file: PathBuf,
    target_dir: PathBuf,
}

/// 在线程池上执行的真实搬运：先查目标占用，再搬主文件，最后搬会话目录；会话目录失败时回滚主文件。
fn move_transcripts(plan: &MovePlan) -> MoveOutcome {
    // 目标已被占用：不动源文件，直接上报冲突。
    if plan.target_file.exists() || plan.target_dir.exists() {
        return MoveOutcome::TargetOccupied;
    }
    // 源转录不在盘上：没有可迁移的转录。
    match fs::metadata(&plan.source_file) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) | Err(_) => return MoveOutcome::SourceMissing,
    }
    if let Some(project_dir) = plan.target_file.parent()
        && let Err(error) = create_private_dir_all(project_dir)
    {
        return MoveOutcome::Failed {
            reason: format!("transcript relocation failed: {error}"),
            rollback_failed: false,
        };
    }
    if let Err(error) = move_path(&plan.source_file, &plan.target_file) {
        return MoveOutcome::Failed {
            reason: format!("transcript relocation failed: {error}"),
            rollback_failed: false,
        };
    }
    // 主文件已搬到新项目目录；会话目录（子代理转录）搬不动时把它搬回去，避免半迁移。
    if plan.source_dir.is_dir()
        && let Err(error) = move_path(&plan.source_dir, &plan.target_dir)
    {
        let rollback_failed = move_path(&plan.target_file, &plan.source_file).is_err();
        return MoveOutcome::Failed {
            reason: format!("session directory relocation failed: {error}"),
            rollback_failed,
        };
    }
    MoveOutcome::Moved
}

/// 搬运一个文件或目录：先 `rename`，失败（跨卷 EXDEV、目标项目目录不存在、权限差异等）回退
/// `copy + remove`。回退路径本身失败时才把错误交给调用方。
fn move_path(source: &Path, target: &Path) -> std::io::Result<()> {
    if fs::rename(source, target).is_ok() {
        return Ok(());
    }
    copy_path(source, target)?;
    remove_path(source)
}

/// 复制文件或目录（递归）；目标父目录不存在时先创建。
fn copy_path(source: &Path, target: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if let Some(parent) = target.parent() {
        create_private_dir_all(parent)?;
    }
    if metadata.is_dir() {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_path(&entry.path(), &target.join(entry.file_name()))?;
        }
        return Ok(());
    }
    // 目标已存在时先清掉：回退路径要求"覆盖式复制"，否则 Windows 上必然失败。
    if target.exists() {
        fs::remove_file(target)?;
    }
    let mut reader = fs::File::open(source)?;
    let mut writer = fs::File::create(target)?;
    std::io::copy(&mut reader, &mut writer)?;
    writer.flush()
}

/// 删除文件或目录（递归）；源已不存在视为成功。
fn remove_path(source: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(source) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(source),
        Ok(_) => fs::remove_file(source),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// 子代理文件在目标项目目录里的对应路径（`agent_file` 恒在会话目录下）。
fn agent_target(file: &Path, source_dir: &Path, target_dir: &Path) -> Option<PathBuf> {
    let relative = file.strip_prefix(source_dir).ok()?;
    Some(target_dir.join(relative))
}

fn io_error(session_id: &SessionId, reason: impl std::fmt::Display) -> TranscriptError {
    TranscriptError::IoError {
        session_id: session_id.as_str().to_owned(),
        reason: reason.to_string(),
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/codeagent/transcript_jsonl/store/relocate/tests.rs"]
mod tests;
