//! 档案层：`team.json` 的读、列、带版本校验的原子写与删。
//!
//! 档案是"成员是否在册"的唯一事实源，因此这一层的每条路径都按"宁可不写，也不破坏已有档案"
//! 设计：
//!
//! - **不存在与损坏严格分开**：`stat` 说没有就是 [`AgentTeamError::TeamNotFound`]；
//!   文件在、但解析不出 [`TeamManifest`] 是 [`AgentTeamError::ArchiveCorrupt`]，此时
//!   **不覆盖**文件——损坏的档案是运维唯一能拿到的证据，覆盖它就等于销毁证据。
//! - **写入带版本校验**：写入用 [`FsWriteIntent::ReplaceIfVersion`]，版本取自同一次读取，因此
//!   两个写者不会互相静默覆盖；版本冲突时按"磁盘优先"合并后**重试一次**。
//! - **`detail` 不带路径**：日志与错误表都禁止把本机绝对路径带进对外载荷，而 fs 插件的错误
//!   文案会把 `path.display()` 拼进 message，因此这里只保留稳定的错误码
//!   （[`FsErrorCode::as_str`]），不转发上游 `Display`。
//!
//! # 写入前建团队目录
//!
//! `team.json` 所在的目录必须先存在（真实 provider 在父目录里暂存后发布），而契约没有建目录
//! 能力。因此 [`TeamArchive::save`] 在**写**之前调 [`TeamPaths::ensure_team_dir`]（裁决 53 的
//! 第三个 `std::fs` 允许点），把 `{root}/<team>` 建出来；建目录失败按
//! [`AgentTeamError::Archive`] 报出。读取路径不建目录：读一份不存在的档案就该得到
//! [`AgentTeamError::TeamNotFound`]。
//!
//! # 删除只删档案
//!
//! [`TeamArchive::delete`] 只删 `team.json`：整个团队目录的删除（连同邮箱分片）属于孤儿回收与
//! 解散团队，由 [`TeamPaths::remove_team_dir`]（裁决 53 的第四个 `std::fs` 允许点）承担。删掉
//! 档案之后这支团队就不再可读，但目录与邮箱分片会留在磁盘上，直到回收层整目录删除。

use std::path::PathBuf;
use std::sync::Arc;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::TeamManifest;
use chrono::Utc;
use core_contracts::CancellationToken;
use fs_contracts::{
    FileSystemService, FsEntryType, FsError, FsErrorCode, FsMutationGuard, FsTarget, FsVersion,
    FsWriteIntent,
};
use subagent_contracts::BoxFuture;

use super::observe;
use super::state::{MemberTrigger, transition};

use super::types::{TeamPaths, directory_missing, is_single_segment};

/// 一次团队根目录扫描的结果。
///
/// 与 [`TeamArchive::list`] 的区别是**损坏的档案也在结果里**：回收层必须能区分"没有这支团队"、
/// "档案可解析"与"档案损坏"三种情况，才谈得上"损坏的档案保留且绝不删除"。[`manifest`] 为
/// `None` 表示这份档案读不出来或解析失败（`Unreadable`），目录本身仍然存在。
///
/// [`manifest`]: TeamScanEntry::manifest
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeamScanEntry {
    /// 目录名，也就是团队名。
    pub team_name: String,
    /// 可解析的档案；`None` 表示档案存在但读不出来或解析失败。
    pub manifest: Option<TeamManifest>,
}

/// 档案层端口：档案的读、列、写、删，以及供回收层用的整目录扫描。
///
/// 五条方法都返回 [`BoxFuture`]，因此实现可以放进 `Arc<dyn TeamArchive>`；端口自身不保存
/// 调用方身份，也不需要——档案按团队名定位，归属校验在协调器。
pub trait TeamArchive: Send + Sync {
    /// 读取一支团队的档案。
    ///
    /// # 错误
    ///
    /// 档案不存在返回 [`AgentTeamError::TeamNotFound`]；文件在但解析失败返回
    /// [`AgentTeamError::ArchiveCorrupt`]（**不覆盖**文件）；读失败返回
    /// [`AgentTeamError::Archive`]。
    fn load<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>>;

    /// 列出根目录下所有可解析的团队档案。
    ///
    /// 根目录不存在时返回空列表（不是错误）；损坏或读不出来的档案跳过并记一次 WARN，不影响
    /// 其余档案；只有**根目录本身**列不出来才返回 [`AgentTeamError::Archive`]。顺序由
    /// `list_dir` 的稳定名字序决定。
    ///
    /// 需要看见损坏的档案时用 [`TeamArchive::scan`]：本方法按定义只返回可解析的那些。
    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamManifest>, AgentTeamError>>;

    /// 扫描根目录下每个带档案的团队目录，**包括**档案损坏或读不出来的那些。
    ///
    /// 与 [`TeamArchive::list`] 共用同一套目录遍历规则：根目录不存在返回空列表；目录名不是
    /// 单段路径名、目录里没有 `team.json`、或根目录里的条目不是目录，安静跳过；只有根目录本身
    /// 列不出来才返回 [`AgentTeamError::Archive`]。可解析的档案给出 `Some`，损坏或读
    /// 不出来的给出 `None`，后者由回收层保留并记 `Unreadable`。
    ///
    /// **没有 `team.json` 的目录刻意不出现**：它不是团队，回收层没有档案可判定，也不该凭目录名
    /// 做删除动作（释放这类残留是运维动作）。这条缺席是有意的，不是"漏扫"。
    ///
    /// 默认实现把 [`TeamArchive::list`] 的结果包成扫描项：替身与测试桩因此不必实现扫描，代价
    /// 是无法报告损坏的档案——只有真实档案层能给出 `None`（见 [`TeamScanEntry`]）。
    fn scan<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamScanEntry>, AgentTeamError>> {
        Box::pin(async move {
            Ok(self
                .list()
                .await?
                .into_iter()
                .map(|manifest| TeamScanEntry {
                    team_name: manifest.name.clone(),
                    manifest: Some(manifest),
                })
                .collect())
        })
    }

    /// 写入一份档案，返回落盘后的实际档案。
    ///
    /// `expected_revision` 是调用方读到的版本。**首次写入（磁盘上没有档案）落盘的就是调用方给的
    /// `revision`**——建队时是 0，不会被"递增"；之后的每一次写入（无论是同版本改写还是冲突合并）
    /// 才把 `revision` 提升到磁盘 + 1。成功返回的档案带落盘后的 `revision` 与
    /// `updated_at = now`，调用方必须用它更新自己的副本。
    ///
    /// 写入之前会先建出 `{root}/<team>`（裁决 53 的第三个 `std::fs` 允许点），因此**首次建队
    /// 不需要调用方预先建目录**；读取路径不建目录。
    ///
    /// # 错误
    ///
    /// 调用方预期某个版本、磁盘上却没有档案（团队已被删除）返回
    /// [`AgentTeamError::TeamNotFound`]；档案损坏返回
    /// [`AgentTeamError::ArchiveCorrupt`]（不覆盖）；建目录或写入失败返回
    /// [`AgentTeamError::Archive`]。
    fn save<'a>(
        &'a self,
        manifest: TeamManifest,
        expected_revision: u64,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>>;

    /// 删除一支团队的档案（只删 `team.json`，目录与邮箱分片保留）。
    ///
    /// # 错误
    ///
    /// 档案不存在返回 [`AgentTeamError::TeamNotFound`]；删除失败返回
    /// [`AgentTeamError::Archive`]。
    fn delete<'a>(&'a self, team_name: &'a str) -> BoxFuture<'a, Result<(), AgentTeamError>>;
}

/// 基于文件系统契约的档案层。
///
/// # 写入与冲突处理
///
/// 每次 [`TeamArchive::save`] 都是"读当前 → 决定目标状态 → 条件写"：
///
/// 1. 读当前档案与它对应的版本（不存在时走 `CreateIfAbsent`，沿用调用方给的 `revision`）。
/// 2. `expected_revision` 等于磁盘版本时，调用方就是基于当前档案改的：它的 `members` 等字段
///    **整体**就是目标状态，只把 `revision` 推进到磁盘 + 1。
/// 3. `expected_revision` 与磁盘不一致时是冲突：按**磁盘优先**合并——`team_id`、`created_at`、
///    `leader_id`、`leader_session` 与 `members` 取磁盘值，`revision` 取磁盘 + 1。调用方的
///    `name`、`description`、`allowed_paths`、`hidden_terminal_pages` 仍然生效。
/// 4. 用第 1 步读到的版本做 [`FsWriteIntent::ReplaceIfVersion`] 写入。
/// 5. 写入撞上版本冲突（读与写之间有别的写者）时重读一次、合并一次、再写一次——**只重试
///    一次**，第二次仍失败就如实报 [`AgentTeamError::Archive`]。
///
/// 第 3/5 步的取舍要说清楚：冲突时**丢弃调用方新增的成员**，因为磁盘上的成员表是更完整的
/// 事实。成员追加因此必须按"读档案 → 改 → 带 revision 保存 → 失败重读重试"的完整循环做
/// （协调器的职责），不能只调一次 `save`。
pub struct ArchiveLayer {
    /// 文件系统服务：档案的解析、读、写、删都经它。
    fs: Arc<FileSystemService>,
    /// 团队目录布局；档案路径由它算。
    paths: TeamPaths,
    /// 域内取消信号：装配在代次退出时先 `cancel` 再 drain，因此本层不持有代次令牌。
    signal: CancellationToken,
}

impl ArchiveLayer {
    /// 用上游服务、目录布局与域内取消信号构造档案层。
    pub fn new(fs: Arc<FileSystemService>, paths: TeamPaths, signal: CancellationToken) -> Self {
        Self { fs, paths, signal }
    }

    /// 宿主在独占实例锁下、向外发布协作服务前核对上一代的进程内成员。
    /// 已知实例仍在或状态不确定时保留原状态。只回收执行占位，任务记录与邮箱继续保留。
    pub async fn reconcile_in_process_members(
        &self,
        runtime: &agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService,
        protected: impl Fn(&core_contracts::SessionId) -> bool,
    ) -> Result<usize, AgentTeamError> {
        use agent_runtime_contracts::execution_and_scheduling::AgentError;
        use agent_team_contracts::team::{MemberStatus, TeamBackend};
        use core_contracts::SessionId;

        let mut released = 0;
        for entry in self.scan_all().await? {
            let Some(mut manifest) = entry.manifest else {
                continue;
            };
            if manifest.name != entry.team_name || manifest.revision == u64::MAX {
                continue;
            }
            let original = manifest.clone();
            let mut changed = 0;
            for member in &mut manifest.members {
                if member.backend != TeamBackend::InProcess || member.status == MemberStatus::Idle {
                    continue;
                }
                let sid = SessionId::from(member.member_agent_id.as_str());
                if !protected(&sid)
                    && matches!(
                        runtime.api.status(&sid),
                        Err(AgentError::NotFound | AgentError::Disposed)
                    )
                {
                    if transition(Some(member.status), MemberTrigger::OfflineRecovered).next
                        == Some(MemberStatus::Idle)
                    {
                        member.status = MemberStatus::Idle;
                    }
                    member.updated_at = Utc::now();
                    changed += 1;
                }
            }
            if changed == 0 {
                continue;
            }
            // 只替换扫描时的那一版。并发更新、移除和同名重建都不能被旧扫描结果覆盖。
            let target = self
                .resolve(self.paths.manifest_path(&entry.team_name))
                .await?;
            let Some((current, version)) = self.read_current(&entry.team_name, &target).await?
            else {
                continue;
            };
            if current != original {
                continue;
            }
            let text = serialise(&stamped(advance(manifest, current.revision)))?;
            match self
                .fs
                .write_text(
                    &target,
                    &text,
                    FsWriteIntent::ReplaceIfVersion { version },
                    &self.signal,
                )
                .await
            {
                Ok(_) => released += changed,
                Err(e) if e.code == FsErrorCode::StaleVersion => continue,
                Err(e) => return Err(archive_error(&e)),
            }
        }
        Ok(released)
    }

    /// 解析一个绝对路径；失败按 [`AgentTeamError::Archive`] 报出。
    async fn resolve(&self, path: PathBuf) -> Result<FsTarget, AgentTeamError> {
        self.fs
            .resolve(&path, None, &self.signal)
            .await
            .map_err(|error| archive_error(&error))
    }

    /// 建出 `{root}/<team>`；建不出来按 [`AgentTeamError::Archive`] 报出。
    ///
    /// 只在写路径上调用（见模块文档）；`detail` 只保留 `io::ErrorKind`，不带路径。
    fn ensure_team_dir(&self, team_name: &str) -> Result<(), AgentTeamError> {
        self.paths
            .ensure_team_dir(team_name)
            .map_err(|error| directory_error(&error))
    }

    /// 读当前档案与其版本；不存在返回 `None`。
    ///
    /// 解析失败返回 [`AgentTeamError::ArchiveCorrupt`]，调用方据此**不得**写入。
    async fn read_current(
        &self,
        team_name: &str,
        target: &FsTarget,
    ) -> Result<Option<(TeamManifest, FsVersion)>, AgentTeamError> {
        match self.fs.stat(target, &self.signal).await {
            Ok(None) => Ok(None),
            Ok(Some(_)) => {
                let read = self
                    .fs
                    .read_text(target, &self.signal)
                    .await
                    .map_err(|error| archive_error(&error))?;
                let manifest = serde_json::from_str::<TeamManifest>(&read.text).map_err(|_| {
                    AgentTeamError::ArchiveCorrupt {
                        team_name: team_name.to_owned(),
                    }
                })?;
                Ok(Some((manifest, read.version)))
            }
            Err(error) => Err(archive_error(&error)),
        }
    }

    /// 版本冲突后的一次重试：重读磁盘档案、重新决定目标状态、用**新**版本再写一次。
    ///
    /// 显式拆成一个函数，是为了让"只重试一次"这件事在代码里就是一个入口而不是循环变量。
    /// 重试仍然走 [`prepare`]：如果这次冲突只是版本令牌变了（档案内容与版本号都没变），调用方
    /// 依旧是"基于当前 revision"的写者，它的成员表照旧生效；只有磁盘上的 `revision` 真的变了
    /// 才按磁盘优先合并。
    async fn retry_once(
        &self,
        target: FsTarget,
        desired: TeamManifest,
        expected_revision: u64,
        team_name: &str,
    ) -> Result<TeamManifest, AgentTeamError> {
        let current = self.read_current(team_name, &target).await?;
        let (next, intent) = prepare(desired, current, expected_revision, team_name)?;
        let stored = stamped(next);
        let text = serialise(&stored)?;
        self.fs
            .write_text(&target, &text, intent, &self.signal)
            .await
            .map_err(|error| archive_error(&error))?;
        Ok(stored)
    }

    /// 扫描根目录下的所有团队目录：损坏与不可读的条目给出 `None`，其余给出档案。
    async fn scan_all(&self) -> Result<Vec<TeamScanEntry>, AgentTeamError> {
        let target = self.resolve(self.paths.root().to_path_buf()).await?;
        let entries = match self.fs.list_dir(&target, &self.signal).await {
            Ok(entries) => entries,
            // 根目录还不存在：一支团队也没有，这不是错误。
            Err(error) if directory_missing(&error) => return Ok(Vec::new()),
            Err(error) => return Err(archive_error(&error)),
        };
        let mut scanned = Vec::new();
        for entry in entries {
            if entry.kind != FsEntryType::Directory {
                continue;
            }
            let Some(team_name) = entry.name.to_str() else {
                agent_telemetry::event!(
                    Warn,
                    "a team directory whose name is not UTF-8 was skipped",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,"a team directory whose name is not UTF-8 was skipped");
                continue;
            };
            // 目录名是磁盘上的既有数据，可能是任何东西；`manifest_path` 的断言只覆盖本进程自己
            // 拼的名字，所以这里先按同一条规则跳过怪名字，读路径不会因为别人写的目录名而 panic。
            if !is_single_segment(team_name) {
                agent_telemetry::event!(
                    Warn,
                    "a team directory whose name is not one path segment was skipped",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    team_name,
                    "a team directory whose name is not one path segment was skipped"
                );
                continue;
            }
            let target = match self.resolve(self.paths.manifest_path(team_name)).await {
                Ok(target) => target,
                Err(error) => {
                    warn_skipped(team_name, &error);
                    scanned.push(TeamScanEntry {
                        team_name: team_name.to_owned(),
                        manifest: None,
                    });
                    continue;
                }
            };
            match self.read_current(team_name, &target).await {
                Ok(Some((manifest, _))) => scanned.push(TeamScanEntry {
                    team_name: team_name.to_owned(),
                    manifest: Some(manifest),
                }),
                // 目录里没有 `team.json`：它不是团队档案目录，安静跳过。
                Ok(None) => {}
                Err(error) => {
                    warn_skipped(team_name, &error);
                    scanned.push(TeamScanEntry {
                        team_name: team_name.to_owned(),
                        manifest: None,
                    });
                }
            }
        }
        Ok(scanned)
    }
}

impl TeamArchive for ArchiveLayer {
    /// 见 [`TeamArchive::load`]：`stat` 分"不存在"与"读失败"，解析失败单独报损坏。
    fn load<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>> {
        Box::pin(async move {
            let target = self.resolve(self.paths.manifest_path(team_name)).await?;
            match self.read_current(team_name, &target).await? {
                Some((manifest, _)) => Ok(manifest),
                None => Err(AgentTeamError::TeamNotFound {
                    team_name: team_name.to_owned(),
                }),
            }
        })
    }

    /// 见 [`TeamArchive::list`]：只降级单份档案，根目录级的失败照实报错。
    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamManifest>, AgentTeamError>> {
        Box::pin(async move {
            Ok(self
                .scan_all()
                .await?
                .into_iter()
                .filter_map(|entry| entry.manifest)
                .collect())
        })
    }

    /// 见 [`TeamArchive::scan`]：同一套遍历规则，损坏的条目保留目录名并给出 `None`。
    fn scan<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamScanEntry>, AgentTeamError>> {
        Box::pin(self.scan_all())
    }

    /// 见 [`TeamArchive::save`] 与 [`ArchiveLayer`] 的冲突处理说明。
    fn save<'a>(
        &'a self,
        manifest: TeamManifest,
        expected_revision: u64,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>> {
        Box::pin(async move {
            let team_name = manifest.name.clone();
            let target = self.resolve(self.paths.manifest_path(&team_name)).await?;
            let current = self.read_current(&team_name, &target).await?;
            let (desired, intent) = prepare(manifest, current, expected_revision, &team_name)?;
            let stored = stamped(desired);
            let text = serialise(&stored)?;
            // 写之前先建目录（只在这一条路径上，读取不建）：契约没有建目录能力。
            self.ensure_team_dir(&team_name)?;
            match self
                .fs
                .write_text(&target, &text, intent, &self.signal)
                .await
            {
                Ok(_) => Ok(stored),
                // 读与写之间有别的写者：重读、重新决定目标状态、再写一次（只一次）。
                Err(error) if retryable(&error) => {
                    self.retry_once(target, stored, expected_revision, &team_name)
                        .await
                }
                Err(error) => Err(archive_error(&error)),
            }
        })
    }

    /// 见 [`TeamArchive::delete`]：先确认档案在，再按 `Any` 守卫删文件。
    fn delete<'a>(&'a self, team_name: &'a str) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(async move {
            let target = self.resolve(self.paths.manifest_path(team_name)).await?;
            match self.fs.stat(&target, &self.signal).await {
                Ok(None) => {
                    return Err(AgentTeamError::TeamNotFound {
                        team_name: team_name.to_owned(),
                    });
                }
                Ok(Some(_)) => {}
                Err(error) => return Err(archive_error(&error)),
            }
            self.fs
                .delete_file(&target, FsMutationGuard::Any, &self.signal)
                .await
                .map(|_| ())
                .map_err(|error| archive_error(&error))
        })
    }
}

/// 序列化一份档案；`detail` 不含文件内容。
fn serialise(manifest: &TeamManifest) -> Result<String, AgentTeamError> {
    serde_json::to_string_pretty(manifest).map_err(|_| AgentTeamError::Archive {
        detail: "the team archive could not be serialised".to_owned(),
    })
}

/// 决定这一次要写的档案与写入意图。
///
/// 两种情况分开处理：
/// - `expected_revision` 等于磁盘档案的 `revision`：调用方就是基于当前档案改的，它的字段整体
///   是目标状态，只把 `revision` 推进到磁盘 + 1（[`advance`]）。
/// - 与磁盘 `revision` 不一致：是冲突，按磁盘优先合并（[`merge_manifest`]）。
///
/// 磁盘上没有档案时只有 `expected_revision == 0` 是合法的创建；其余情况说明团队已经不在，
/// 重写会伪造历史，因此报 [`AgentTeamError::TeamNotFound`]。
fn prepare(
    manifest: TeamManifest,
    current: Option<(TeamManifest, FsVersion)>,
    expected_revision: u64,
    team_name: &str,
) -> Result<(TeamManifest, FsWriteIntent), AgentTeamError> {
    match current {
        Some((current, version)) => {
            let desired = if current.revision == expected_revision {
                advance(manifest, current.revision)
            } else {
                merge_manifest(manifest, &current)
            };
            Ok((desired, FsWriteIntent::ReplaceIfVersion { version }))
        }
        // 首次写入沿用调用方给的 `revision`（建队为 0）。
        None if expected_revision == 0 => Ok((manifest, FsWriteIntent::CreateIfAbsent)),
        None => Err(AgentTeamError::TeamNotFound {
            team_name: team_name.to_owned(),
        }),
    }
}

/// 版本一致时的目标状态：调用方的字段整体生效，只把 `revision` 推进到磁盘 + 1。
fn advance(mut desired: TeamManifest, current_revision: u64) -> TeamManifest {
    desired.revision = current_revision.saturating_add(1);
    desired
}

/// 合并调用方的目标状态与磁盘上的当前档案：磁盘的成员表与来历字段优先。
///
/// 采用**磁盘优先**的字段集合（`team_id`、`created_at`、`leader_id`、`leader_session`、
/// `members`），因为并发写入方的成员表是更完整的事实；调用方的目标状态只覆盖名字、描述、
/// 路径白名单与隐藏页。`revision` 取磁盘 + 1，`updated_at` 由写入方在落盘前重取。
fn merge_manifest(desired: TeamManifest, current: &TeamManifest) -> TeamManifest {
    TeamManifest {
        team_id: current.team_id.clone(),
        name: desired.name,
        description: desired.description,
        created_at: current.created_at,
        updated_at: desired.updated_at,
        leader_id: current.leader_id.clone(),
        leader_session: current.leader_session.clone(),
        allowed_paths: desired.allowed_paths,
        hidden_terminal_pages: desired.hidden_terminal_pages,
        // 建档时定稿的配置快照以磁盘为准：并发写入方不能凭一次旧读改写团队模型与后端。
        teammate_default_model: current.teammate_default_model.clone(),
        teammate_backend: current.teammate_backend,
        revision: current.revision.saturating_add(1),
        members: current.members.clone(),
    }
}

/// 落盘前统一取一次时间：`updated_at` 是"这份档案最后一次写入的时间"，由本层决定。
fn stamped(mut manifest: TeamManifest) -> TeamManifest {
    manifest.updated_at = Utc::now();
    manifest
}

/// 判断一次写失败是不是"读与写之间有别的写者"：版本冲突与创建冲突都算。
///
/// 只有这两种可以安全重试——重试会重读磁盘；其余失败（权限、I/O、取消）重试也不会变好，
/// 而且可能把一次已经处于未知状态的写入再叠加一次。
fn retryable(error: &FsError) -> bool {
    matches!(
        error.code,
        FsErrorCode::StaleVersion | FsErrorCode::AlreadyExists
    )
}

/// 把上游 fs 失败压成一句**路径无关**的诊断。
///
/// fs 插件的错误文案会把 `path.display()` 拼进 message，而错误对象可能进入工具载荷与日志；
/// 这里只保留稳定的错误码（[`FsErrorCode::as_str`]），文案本身是固定的一句话。
fn archive_error(error: &FsError) -> AgentTeamError {
    observe::storage_operation_failed("archive", error.code.as_str());
    AgentTeamError::Archive {
        detail: format!("the team archive operation failed: {}", error.code.as_str()),
    }
}

/// 把建目录失败压成 [`AgentTeamError::Archive`]。
///
/// `std::io::Error` 的 `Display` 在部分平台会带上路径，因此只保留 `io::ErrorKind` 的调试名
/// （`PermissionDenied`、`NotFound` 之类），文案是固定的一句话。
fn directory_error(error: &std::io::Error) -> AgentTeamError {
    AgentTeamError::Archive {
        detail: format!(
            "the team directory could not be created: {:?}",
            error.kind()
        ),
    }
}

/// 记录一次"单份档案被跳过"的诊断：只带团队名与稳定错误码，不带路径。
fn warn_skipped(team_name: &str, error: &AgentTeamError) {
    agent_telemetry::event!(
        Warn,
        "a team archive was skipped while listing the teams root"
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name,
        code = error.code(),
        "a team archive was skipped while listing the teams root"
    );
}

#[cfg(test)]
#[path = "../../tests/unit/team/archive/tests.rs"]
mod tests;
