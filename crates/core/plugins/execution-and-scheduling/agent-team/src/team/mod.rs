//! 团队的进程侧基础设施：目录布局、团队档案、成员消息箱、身份解析、运行位置、存活判定，成员
//! 台账、生命周期层、关闭收敛、审批桥接，以及孤儿回收与 leader 的上下文静态段。
//!
//! 本模块交付**基础设施、单轮执行与协调器**：[`types::TeamPaths`] 只管算路径（`std::fs` 只在
//! 它的三个 `ensure_*` 方法与 [`types::TeamPaths::remove_team_dir`] 里出现），
//! [`archive::ArchiveLayer`] 只管 `team.json` 的读、列、扫描、条件写与删，
//! [`mailbox::MailboxLayer`] 只管 `mailbox/<recipient>/<sender>.jsonl` 的追加、扫描与游标，
//! [`identity::IdentityLayer`] 只管"这个会话是谁"的反查与指针读写，
//! [`location::InProcessLocation`] 只管把请求的运行位置解析成本期唯一可用的后端，[`liveness`] 只管
//! 按运行时事实推导阶段并判定失联，[`members::MemberLedger`] 只管"哪些轮次还在后台跑"，
//! [`lifecycle::LifecycleLayer`] 只管"派生一轮 → 结算一轮 → 迁状态 → 唤醒 leader"，
//! [`shutdown::ShutdownCoordinator`] 只管"协商退出 → 关闭拒绝 → 强制终止 → 三处收敛"，
//! [`approval::ApprovalBridgeLayer`] 只管"审批卡片问的是谁、答复交给谁"，
//! [`recovery::OrphanSweeper`] 只管"哪些团队目录可以整目录删掉"，
//! [`attachments::TeamContextCache`] 只管"leader 每轮看到的成员名册快照"。谁建队、谁派生
//! 成员、谁推进游标、谁在身份不一致时拒绝注入、谁记录降级、谁在判死后收场、谁触发回收与刷新
//! 缓存，都是协调器 [`TeamCoordinator`] 的编排（见本模块末尾的"协调器"一节）。
//!
//! # 为什么各层都是 trait + 实现
//!
//! [`archive::TeamArchive`]、[`mailbox::Mailbox`]、[`identity::IdentityResolver`]、
//! [`location::LocationAdapter`] 与 [`attachments::TeamContextSource`] 都是对象安全的端口（方法
//! 返回 [`BoxFuture`] 或同步结果），协调器按
//! `Arc<dyn ..>` 持有它们，因此测试可以把任意一层换成替身，也可以直接拿真实实现打真实临时
//! 目录。[`lifecycle::MemberLifecycle`] 同样如此：[`lifecycle::LifecycleLayer`] 是它的唯一实现，
//! 协调器按 `Arc<dyn MemberLifecycle>` 注入。[`members::MemberLedger`] 例外——它不是端口而是
//! **状态**：轮次 future 的所有权在它手里，用 trait 抽象它只会让"谁在后台推进"变得含糊。
//! [`liveness`] 也例外：它的两个函数是纯函数（没有状态、没有 I/O），直接调用即可，不需要端口形态。
//! [`attachments::TeamContextCache`] 同理是**状态**（进程内快照），不是端口。
//!
//! # 上游失败一律路径无关
//!
//! fs 插件的错误文案会把 `path.display()` 拼进 message，存储契约的 `Display` 可能带路径，
//! session-meta 的错误则带着上游插件名与自由文本。因此档案层、邮箱层与身份层把 **fs、storage、
//! meta** 三类失败都压成**固定句子**（档案层附稳定错误码，邮箱层的游标失败只给一句固定说明，
//! 身份层的指针失败只给一句固定说明）：错误对象会进入工具载荷与日志，本机绝对路径与上游自由
//! 文本不能跟着走。
//!
//! 日志同样只放得住"类别"：fs 与 storage 记稳定错误码；邮箱层把 session-meta 的失败记成变体名
//! （`rejected`/`persist`/`stale`/`not_active`）；身份层**不额外记日志**——它的失败都已经由返回的
//! 错误对象表达。上游原文（`MetaError::Persist` 的 `reason` 之类）可能含本机路径，既进不了
//! `detail`，也进不了日志属性（裁决 58）。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{AgentError, VisibilityStatus};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    AgentTeam, AllowedPath, CreateMemberRequest, CreateTeamRequest, HeartbeatThresholds, Identity,
    LivenessReport, Member, MemberDetail, MemberInfo, MemberModeChange, MemberModel,
    MemberOperationResult, MemberOperationStatus, MemberStatus, ModeChangeResult, PathCapability,
    RuntimeBackend, RuntimeLocation, SendMessageRequest, SendMessageResult, SetMemberModesRequest,
    TeamBackend, TeamInfo, TeamManifest, TeamRole, TeamSummary,
};
use chrono::Utc;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{ConfigRead, WorkspaceBinding};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::parse_permission_mode;
use context_management_contracts::session::service::SessionService;
use core_contracts::{AgentId, SessionId};
use permission_contracts::{
    AddPermissionRuleRequest, EditPermissionRules, EditPermissionRulesService,
    PermissionRuleSource, PermissionRuleValue, RuleBehavior,
};
use subagent_contracts::{BoxFuture, CallerContext};
use uuid::Uuid;

use crate::config::{
    TEAMMATE_DEFAULT_MODEL_FIELD, TeammateDefaultModelParse, parse_teammate_default_model,
};

use self::lifecycle::{LEADER_MAILBOX, leader_options, remove_member};
use self::state::{MemberTrigger, transition};
use self::types::is_single_segment;

mod allowed_paths;
pub mod approval;
pub mod archive;
pub mod attachments;
pub mod events;
pub mod history;
pub mod identity;
pub mod launch;
pub mod lease;
pub mod lifecycle;
pub mod liveness;
pub mod location;
pub mod mailbox;
pub mod members;
pub mod mode;
pub(crate) mod observe;
pub(crate) mod plan;
pub mod probe;
pub mod progress;
pub mod recovery;
pub mod shutdown;
mod state;
pub mod types;

use self::events::DISBANDED_REASON;
pub use approval::{ApprovalBridge, ApprovalBridgeLayer, AskIdentity};
pub use archive::{ArchiveLayer, TeamArchive, TeamScanEntry};
pub use attachments::{
    CoordinatorTeamContext, MapperServices, TeamContextAttachment, TeamContextCache,
    TeamContextSource, TeammateHeartbeatAttachment, TeammateMailboxAttachment, member_line,
    register, register_mappers, unregister,
};
pub use events::TeamEventSink;
pub use history::{TaskHistoryLayer, TaskHistoryOutcome, TaskHistoryRecord};
pub use identity::{IdentityLayer, IdentityResolver, cross_check};
pub use launch::{
    LaunchFuture, LaunchSpec, LaunchedPane, PaneLauncher, SubprocessPaneLauncher, iterm2_script,
    shell_quote, tmux_argv, tmux_session_name,
};
pub use lease::{LeaseDeath, LeaseReport, MemberLease, OwnerFacts, evaluate_lease};
pub use lifecycle::{LifecycleLayer, MemberLifecycle, SpawnMember};
pub use liveness::{LivenessInput, derive_phase, evaluate};
pub use location::{LocationAdapter, ProbingLocation};
pub use mailbox::{Mailbox, MailboxLayer, NewMailboxEntry};
pub use members::{MemberLedger, MemberRound, SettleFuture};
pub use mode::{DEFAULT_TEAMMATE_MODE, parse_teammate_mode, teammate_mode_name};
pub use probe::{
    DegradeReason, HostEnvironment, HostOs, RuntimeProbe, Selection, StaticProbe, backend_name,
    current_os, select_backend,
};
pub use progress::TeamProgress;
pub use recovery::{OrphanSweeper, RetainReason, RetainedTeam};
pub use shutdown::{ConvergenceReport, ShutdownCoordinator};
pub use types::{TeamPaths, TeamSessionState};

/// 取锁；中毒后沿用内部数据。
///
/// 团队层里加锁保护的只是成员台账的计数器、轮次令牌表与按团队索引的选项表这类小结构：上一个
/// 持有者恐慌不会让它们停在半个状态，因此没必要把"别人恐慌过"放大成整场取消失败。台账、生命周期
/// 层与关闭协调器共用这一份实现，避免三处各写一遍同样的 `unwrap_or_else`。
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// 协调器
// ---------------------------------------------------------------------------

/// 识别色调色板：8 色轮转，第 9 个成员回到第一色。
///
/// 颜色只用于界面识别，不参与权限判定；取值是界面能直接渲染的颜色字面量，写进成员行与静态段的
/// 名册行。轮转由 [`TeamCoordinator`] 的计数器决定，因此同一支团队的成员按派生顺序取色。
pub const COLOR_PALETTE: [&str; 8] = [
    "#ef4444", "#f97316", "#eab308", "#22c55e", "#06b6d4", "#3b82f6", "#8b5cf6", "#ec4899",
];

/// 解散团队时等待成员收场的上限（设计约定 10s）。
const DISBAND_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
/// 解散团队时检查活跃成员的间隔（设计约定 500ms）。
const DISBAND_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 名册写的尝试次数：与生命周期层 [`write_member_status`](lifecycle::write_member_status) 同口径。
const ROSTER_ATTEMPTS: usize = 3;
/// 名册三次都没被确认时的固定说明。
const ROSTER_CONCURRENT: &str = "the member roster changed concurrently";
/// 团队名不是单段路径名时的固定说明：契约没有入参错误变体，因此走 `Internal`。
///
/// 对调用方而言它其实是入参错误，所以 HTTP 层把同一个失败翻译成 400 `validation` 时复用这句话
/// （见 `http::team::leader_caller`）：一个名字只有一个说法。
pub(crate) const INVALID_TEAM_NAME: &str = "invalid team name";
/// 非 leader 解散团队时的固定说明：裁决 93 把 disband 的归属失败定为 `Internal`，契约的
/// `disband_team` 文档（`team/api.rs`）已经按同一个变体写明。
const NOT_LEADER: &str = "only the team leader may disband the team";
/// 调用方不是本团队 leader 或成员时的固定说明（投递的归属校验，裁决 81）。
const NOT_A_MEMBER: &str = "only team members may message this team";
/// 调用方不是本团队 leader 时的固定说明（成员级变更的归属校验：关闭、终止、改档位）。
///
/// 风格与 [`NOT_A_MEMBER`] 一致：一句话、不点名任何成员、不区分"外人"与"别的团队的成员"。
/// 关闭与终止是 leader 的生命周期授权，改档位是 leader 的授权决定——成员之间互相关闭或互相
/// 提权会绕过 leader，因此这三个方法只接受 leader 会话。
const NOT_TEAM_LEADER: &str = "only the team leader may perform this operation";
/// 模型没有显式给出发送者时使用的发送者名。
const USER_SENDER: &str = "user";

/// 协调器的上游依赖：全部按 trait 注入，便于替换与测试。
///
/// 每一项都只做一件事（见各字段的说明）：档案是名册的唯一事实源，邮箱落投递，身份层做会话反查，
/// 生命周期层派生与结算轮次，关闭协调器做终止与收敛，回收器做启动期清理，运行时提供状态与存活
/// 事实，目录布局负责解散时的整目录删除。协调器本身不拥有这些层，只按端口组合它们。
pub struct TeamPorts {
    /// 团队档案层：名册的唯一事实源。
    pub archive: Arc<dyn TeamArchive>,
    /// 成员消息箱：投递成员消息。
    pub mailbox: Arc<dyn Mailbox>,
    /// 身份层：由**成员**会话反查团队身份（投递归属与身份视图）。
    ///
    /// 唤醒路径不经过它（裁决 96）：leader 会话由团队档案给出，`codeagent.team`/`membership`
    /// 指针是成员身份的唯一来路。
    pub identity: Arc<dyn IdentityResolver>,
    /// 运行位置适配器：派生成员时解析本期真实可用的后端。
    pub location: Arc<dyn LocationAdapter>,
    /// 成员生命周期层：派生一轮工作、结算与名册状态迁移。
    pub lifecycle: Arc<dyn MemberLifecycle>,
    /// 关闭协调器：协商退出、强制终止与三处收敛。
    pub shutdown: Arc<ShutdownCoordinator>,
    /// 孤儿团队回收器：启动期清理。
    pub sweeper: Arc<OrphanSweeper>,
    /// 团队事件的唯一发射出口：协调器在名册变化与解散之后用它发 `team.*` 事件。
    ///
    /// 装配时构造一次并克隆给生命周期层与关闭协调器：三条路径发出的事件因此共用同一个事件序号
    /// 计数器，同一支团队的连续事件不会撞号。
    pub events: TeamEventSink,
    /// 上下文附件服务的句柄（可选）。
    ///
    /// 静态段与序列化服务的注册由装配完成（契约同一代次只允许注册一次），协调器保留这份句柄，
    /// 让同一代次里的装配路径共用同一个服务实例；协调器自身不调用它。
    pub attachments: Option<Arc<ContextAttachmentsService>>,
    /// 团队上下文求值端口：把 leader 会话求值成一份名册快照，协调器据此刷新缓存。
    ///
    /// 生产实现是 [`CoordinatorTeamContext`]：它读档案与运行时完成求值，并把结果写进与协调器
    /// **共享**的那份 [`TeamContextCache`]；静态段注册的也是同一个实例（见 [`attachments`]）。
    pub team_context: Arc<dyn TeamContextSource>,
    /// 代理运行时服务：成员状态查询与存活巡检。
    pub runtime: Arc<AgentRuntimeService>,
    /// 会话服务：读 leader 会话的工作目录，用来绑定团队配置的工作区。
    pub session: Arc<SessionService>,
    /// 配置服务（可选）：建队时读一次 `teammateDefaultModel` 并快照进档案。
    pub settings: Option<Arc<SettingsProvider>>,
    /// 规则编辑服务（可选）：派生成员时把 `allowed_paths` 写成会话级 allow 规则。
    pub permission_rules: Option<Arc<EditPermissionRulesService>>,
    /// 成员进度表：存活超时判定读取最近阶段与进展时刻。
    pub progress: Arc<TeamProgress>,
    /// 任务历史层：每轮结算追加一条记录，按保留期清理。
    pub history: Arc<TaskHistoryLayer>,
    /// 团队目录布局：解散团队时整目录删除。
    pub paths: TeamPaths,
}

/// 一条实际生效的档位变更，名册写入之后逐条发 `team.member.mode.changed`。
///
/// 与公开结果里的 [`MemberModeChange`] 分开：那个类型只带成员名与目标档位（契约形状），事件还需要
/// 成员代理标识与变更前的档位，两者用途不同，不必为了发事件去扩大公开结果的形状。
struct AppliedModeChange {
    /// 成员名：团队内唯一。
    member_name: String,
    /// 成员的代理标识（等于成员会话标识）。
    member_agent_id: String,
    /// 变更前的档位；成员此前没有档位时缺省。
    previous_mode: Option<String>,
    /// 变更后的档位。
    current_mode: String,
}

/// 团队协调器：把团队各层聚合成 [`AgentTeam`] 端口。
///
/// # 调用方绑定
///
/// 端口存在两种形态，二者共享同一份端口、缓存与色板计数：
///
/// - **无绑定形态**（本类型自己实现 [`AgentTeam`]）：调用方身份来自请求。`create_team` 用
///   [`CreateTeamRequest`] 里的会话与 leader 标识，`create_member` 用
///   [`CreateMemberRequest::caller`]。工具在装配时登记一次、服务任意会话，用的就是它。
/// - **绑定形态**（`TeamCoordinator::with_caller` 返回 [`AgentTeamForCaller`]）：宿主在每次工具
///   调用前绑定调用方；`create_team`、`create_member` 与 `send_message` 的归属校验以绑定身份为准，
///   请求里的身份字段被忽略（两者来自同一个可信调用方，正常路径不会不一致）。
///
/// 其余方法本来就按参数里的会话或成员名定位，绑定不改变它们的行为。
///
/// # 缓存与色板
///
/// 协调器持有一份进程内的名册快照缓存与**按团队**的色板计数：建队、派生、改模式与恢复之后刷新
/// 缓存，每次派生成员按 [`COLOR_PALETTE`] 轮转取色（同一团队的成员按派生顺序取色，不同团队互不
/// 影响；取色与推进在同一把锁里完成，并发派生不会撞色）。解散团队时该团队的计数被移除。缓存与
/// 求值端口 [`CoordinatorTeamContext`] 共享同一个 `Arc`：静态段读到的就是协调器刷新的那份快照。
/// 两者都只是本代次的状态，代次退出时随协调器一起丢弃（装配的 defer 另外清空缓存，避免下一代读到
/// 上一代的名册）。
pub struct TeamCoordinator {
    /// 上游依赖。
    ports: TeamPorts,
    /// 名册快照缓存：静态段同步读取它。
    ///
    /// 与 [`CoordinatorTeamContext`] 共享同一个 `Arc`：求值端口写、静态段读，两边必须看到同一份
    /// 快照，否则静态段永远读到空缓存。
    cache: Arc<TeamContextCache>,
    /// 团队名 → 下一个识别色下标；取色时在同一把锁里推进，解散时移除该团队的条目。
    color_index: Mutex<BTreeMap<String, u32>>,
}

impl TeamCoordinator {
    /// 用上游依赖构造协调器；缓存为空、每个团队的色板都从第一色开始。
    ///
    /// 缓存由本构造新造一份；装配方要把它同时交给求值端口（[`CoordinatorTeamContext`]）时用
    /// [`TeamCoordinator::with_cache`]，让两边读写同一个实例。
    pub fn new(ports: TeamPorts) -> Self {
        Self::with_cache(ports, Arc::new(TeamContextCache::new()))
    }

    /// 用共享的缓存构造协调器：`cache` 必须与 `ports.team_context` 用的是同一个实例。
    ///
    /// 协调器在名册变化后往这份缓存里写，静态段从同一份缓存里读；分成两个实例会让静态段永远
    /// 读到空缓存（见 [`CoordinatorTeamContext`]）。
    pub fn with_cache(ports: TeamPorts, cache: Arc<TeamContextCache>) -> Self {
        Self {
            ports,
            cache,
            color_index: Mutex::new(BTreeMap::new()),
        }
    }

    /// 本协调器使用的名册快照缓存（与求值端口共享同一个实例）。
    ///
    /// 只读观察面：宿主（或诊断/用例）可以据此看到"下一次请求会注入什么名册"，也可以在需要时
    /// [`TeamContextCache::clear_all`]；协调器自己仍然是唯一的写入方（建队、派生、改模式、恢复之后
    /// 刷新）。
    pub fn context_cache(&self) -> Arc<TeamContextCache> {
        Arc::clone(&self.cache)
    }

    /// 成员进度表；存活巡检与诊断读同一份。
    pub fn progress(&self) -> Arc<TeamProgress> {
        Arc::clone(&self.ports.progress)
    }

    /// 绑定调用方，返回把"这次调用是谁"固定下来的视图。
    ///
    /// 视图借用协调器（不复制端口、缓存与计数），因此只能在本次调用的调用栈里使用；宿主在每次
    /// 工具调用前绑定一次。绑定语义见 [`TeamCoordinator`] 的"调用方绑定"。
    pub fn with_caller(&self, session_id: SessionId, agent_id: AgentId) -> AgentTeamForCaller<'_> {
        AgentTeamForCaller {
            coordinator: self,
            caller: CallerIdentity {
                session_id,
                agent_id,
            },
        }
    }

    /// 读一次全局 `cleanupPeriodDays`；缺失、非数字或非正数时按 30 天。
    async fn cleanup_period_days(&self, session_id: &SessionId) -> u64 {
        const FIELD: &str = "cleanupPeriodDays";
        const DEFAULT: u64 = 30;
        let Some(settings) = self.ports.settings.as_ref() else {
            return DEFAULT;
        };
        let Ok(cwd) = self.ports.session.api.get_cwd(session_id) else {
            return DEFAULT;
        };
        let Ok(workspace) = settings
            .bind_workspace(WorkspaceBinding {
                root: cwd.clone(),
                directory: cwd,
                enabled_sources: None,
                flag_document: None,
            })
            .await
        else {
            return DEFAULT;
        };
        let Ok(ConfigRead::Workspace(view)) = settings.read_config(&workspace, None).await else {
            return DEFAULT;
        };
        view.effective
            .get(FIELD)
            .and_then(|value| value.as_number())
            .and_then(|number| number.as_str().parse::<u64>().ok())
            .filter(|days| *days > 0)
            .unwrap_or(DEFAULT)
    }

    /// 按每支团队的全局保留期清理任务历史；单队失败只 WARN，继续下一队。
    pub async fn prune_task_history_as(&self) -> Result<(), AgentTeamError> {
        let manifests = self.ports.archive.list().await?;
        for manifest in manifests {
            let days = match &manifest.leader_session {
                Some(session) => self.cleanup_period_days(session).await,
                None => 30,
            };
            let cutoff = Utc::now() - chrono::Duration::days(i64::try_from(days).unwrap_or(30));
            if self
                .ports
                .history
                .prune(&manifest.name, cutoff)
                .await
                .is_err()
            {
                agent_telemetry::event!(Warn, "the task history could not be pruned");
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    team_name = %manifest.name,
                    "the task history could not be pruned"
                );
            }
        }
        Ok(())
    }

    /// 读一次 `teammateDefaultModel` 并解析成团队快照。
    ///
    /// 工作区由 leader 会话的当前工作目录决定：根与目录都取它，配置源与 Flag 文档用配置服务的
    /// 默认解析。配置服务缺席、工作区绑定失败或读不到工作区视图时按未配置处理，不阻断建队；
    /// 非法值按未配置处理并记一条 WARN（日志里只有配置项名与取值类别，不含路径）。
    async fn read_teammate_default_model(&self, session_id: &SessionId) -> Option<MemberModel> {
        let settings = self.ports.settings.as_ref()?;
        let cwd = self.ports.session.api.get_cwd(session_id).ok()?;
        let workspace = settings
            .bind_workspace(WorkspaceBinding {
                root: cwd.clone(),
                directory: cwd,
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .ok()?;
        let ConfigRead::Workspace(view) = settings.read_config(&workspace, None).await.ok()? else {
            return None;
        };
        let raw = view
            .effective
            .get(TEAMMATE_DEFAULT_MODEL_FIELD)
            .and_then(|value| value.as_str());
        match parse_teammate_default_model(raw) {
            TeammateDefaultModelParse::Unset => None,
            TeammateDefaultModelParse::Parsed(model) => Some(model),
            TeammateDefaultModelParse::Invalid => {
                agent_telemetry::event!(
                    Warn,
                    "the teammate default model is invalid and was ignored",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    field = TEAMMATE_DEFAULT_MODEL_FIELD,
                    "the teammate default model is invalid and was ignored"
                );
                None
            }
        }
    }

    /// 建队（身份由 `caller` 给出）。
    ///
    /// 步骤与失败点：
    ///
    /// 1. 团队名规整后必须是**单段路径名**，否则 [`AgentTeamError::Internal`]（固定说明
    ///    `invalid team name`）——名字会拼进团队目录，发布构建里路径层不拒绝 `..` 与分隔符。
    /// 2. **一个会话至多一支团队**：扫描档案，`leader_session` 等于调用方会话的团队已存在时返回
    ///    [`AgentTeamError::TeamExists`]（`team_name` 是既有团队名）。
    /// 3. **名字冲突不是错误**：磁盘上已有同名目录时依次尝试 `-2`、`-3`……直到空位。
    /// 4. 用 `expected_revision = 0` 写入档案（首次写入保留 `revision = 0`），返回写后的
    ///    [`TeamInfo`]。
    /// 5. **登记 leader 的冻结选项**：按新档案拼出 leader 的 `AgentOptions` 交给
    ///    [`MemberLifecycle::set_leader_options`]，成员轮次结算后唤醒 leader 用的是它。登记失败
    ///    只记 WARN，**不让建队失败**（档案已经落盘，唤醒只是后续尽力而为）；leader 不在名册里是
    ///    正常形状，此时按空成员标识与无颜色登记（不记日志）。
    /// 6. 刷新静态段缓存；刷新失败只记 WARN（档案已经落盘，下一次刷新会重新求值）。
    ///
    /// 失败路径不留下档案：校验与查重都在写之前完成。
    pub(crate) async fn create_team_as(
        &self,
        caller: &CallerIdentity,
        name: &str,
        description: Option<&str>,
        teammate_mode: Option<RuntimeLocation>,
        allowed_paths: Vec<AllowedPath>,
    ) -> Result<TeamInfo, AgentTeamError> {
        let started = Instant::now();
        let name = name.trim();
        validate_team_name(name)?;
        let entries = self.ports.archive.scan().await?;
        if let Some(existing) = entries.iter().find_map(|entry| {
            entry
                .manifest
                .as_ref()
                .filter(|manifest| manifest.leader_session.as_ref() == Some(&caller.session_id))
        }) {
            return Err(AgentTeamError::TeamExists {
                team_name: existing.name.clone(),
            });
        }
        let mut candidate = name.to_owned();
        let mut suffix = 2u32;
        while entries.iter().any(|entry| entry.team_name == candidate) {
            candidate = format!("{name}-{suffix}");
            suffix = suffix.saturating_add(1);
        }
        // 运行后端在建队时解析一次并快照进档案：派生只读档案，不再重新探测，环境变化不会让同一
        // 支团队前后两次派生落到不同后端。缺省值就是设计默认的 `auto`。
        let requested = teammate_mode.unwrap_or(DEFAULT_TEAMMATE_MODE);
        let selection = self
            .ports
            .location
            .resolve_location(requested, &TeamSessionState::default())?;
        if let Some(reason) = selection.degraded {
            agent_telemetry::event!(Warn, "the teammate mode was degraded to in-process");
            tracing::warn!(
                target: crate::LOG_TARGET,
                backend = probe::backend_name(selection.backend),
                reason = reason.as_str(),
                "the teammate mode was degraded to in-process"
            );
        }
        let teammate_backend = match selection.backend {
            RuntimeBackend::InProcess => TeamBackend::InProcess,
            RuntimeBackend::Tmux => TeamBackend::Tmux,
            RuntimeBackend::Iterm2 => TeamBackend::Iterm2,
        };
        let teammate_default_model = self.read_teammate_default_model(&caller.session_id).await;
        // 允许路径在建队时归一化并写入审计字段：相对路径按 leader 会话的团队工作目录展开。
        let cwd = self.ports.session.api.get_cwd(&caller.session_id).ok();
        let allowed_paths = allowed_paths::normalize(
            allowed_paths,
            cwd.as_deref(),
            caller.agent_id.as_str(),
            Utc::now(),
        );
        let now = Utc::now();
        let manifest = TeamManifest {
            team_id: Uuid::new_v4().to_string(),
            name: candidate,
            description: description.map(str::to_owned),
            created_at: now,
            updated_at: now,
            leader_id: caller.agent_id.clone(),
            leader_session: Some(caller.session_id.clone()),
            allowed_paths,
            hidden_terminal_pages: Vec::new(),
            teammate_default_model,
            teammate_backend,
            revision: 0,
            members: Vec::new(),
        };
        let stored = self.ports.archive.save(manifest, 0).await?;
        // 5. leader 的冻结选项：成员轮次结算后唤醒 leader 的唯一来路（裁决 95）。
        self.supply_leader_options(&stored);
        self.refresh_cache(&caller.session_id).await;
        observe::creation_finished(
            &stored.name,
            "succeeded",
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            0,
        );
        Ok(team_info(&stored))
    }

    /// 解散团队（`session_id` 必须是该团队的 leader 会话）。
    ///
    /// 1. 团队名必须是**单段路径名**，否则 [`AgentTeamError::Internal`]（固定说明
    ///    `invalid team name`）：名字会拼进要整目录删除的路径，发布构建里路径层只在
    ///    [`TeamPaths::remove_team_dir`](types::TeamPaths::remove_team_dir) 一处拒绝。
    /// 2. 档案不存在返回 [`AgentTeamError::TeamNotFound`]；`session_id` 不是 leader 会话
    ///    返回 `Internal`（固定说明 `only the team leader may disband the team`，裁决 93）。
    /// 3. **等待成员收场**：每 [`DISBAND_POLL_INTERVAL`] 检查一次"名册状态不是 `Idle`，或运行时
    ///    对外状态不是 `Idle`"的成员，最多等 [`DISBAND_WAIT_TIMEOUT`]；仍活跃时返回
    ///    [`AgentTeamError::MembersStillActive`] 并列出成员名，**不删除任何东西**。
    /// 4. 逐个 [`ShutdownCoordinator::terminate`]；成员已不在册时该调用幂等返回。**只有返回
    ///    [`MemberOperationStatus::Terminated`]**（名册里已经不再有它）才算收场：收敛失败时
    ///    `terminate` 会返回成员当前的名册状态，但仍然是 `Ok`。
    /// 5. 删除之前重读名册确认没有残留成员，再整目录删除（连同 `team.json` 与邮箱分片），最后清掉
    ///    leader 的静态段缓存条目与该团队的识别色计数。
    ///
    /// 第 4/5 步发现成员仍在名册上时返回 [`AgentTeamError::MembersStillActive`] 并**不删除
    /// 任何东西**；`terminate` 本身失败则照实上抛。删除是不可恢复的动作，因此在所有成员收场之后才
    /// 发生。
    pub(crate) async fn disband_team_as(
        &self,
        team_name: &str,
        session_id: &SessionId,
    ) -> Result<(), AgentTeamError> {
        validate_team_name(team_name)?;
        let manifest = self.ports.archive.load(team_name).await?;
        if manifest.leader_session.as_ref() != Some(session_id) {
            return Err(not_leader());
        }
        let deadline = tokio::time::Instant::now() + DISBAND_WAIT_TIMEOUT;
        loop {
            let current = self.ports.archive.load(team_name).await?;
            let active = self.active_member_names(&current);
            if active.is_empty() {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(AgentTeamError::MembersStillActive {
                    team_name: team_name.to_owned(),
                    active_members: active,
                });
            }
            tokio::time::sleep(DISBAND_POLL_INTERVAL).await;
        }
        // 2. 逐个强制终止；成员已经不在册时 terminate 幂等返回 Terminated。
        //
        //    只有 terminate 真的把成员收场（`Terminated`，也就是名册里没有它）才算数：收敛失败时它
        //    会返回成员当前的名册状态而**仍然是 `Ok`**，此时不能删目录。退出原因取解散取值：同一份
        //    `team.member.terminated` 在"用户点名终止"与"团队没了"两种情况下必须可区分。
        let current = self.ports.archive.load(team_name).await?;
        let mut active_members = Vec::new();
        for member in &current.members {
            let result = self
                .ports
                .shutdown
                .terminate_with_reason(team_name, &member.name, DISBANDED_REASON)
                .await?;
            if result.status != MemberOperationStatus::Terminated {
                active_members.push(member.name.clone());
            } else {
                self.ports
                    .progress
                    .forget(&SessionId::from(member.member_agent_id.as_str()));
            }
        }
        // 3. 删除之前再确认一次名册：还有成员就不删（删除不可恢复）。
        let stored = self.ports.archive.load(team_name).await?;
        for member in &stored.members {
            if !active_members.contains(&member.name) {
                active_members.push(member.name.clone());
            }
        }
        if !active_members.is_empty() {
            return Err(AgentTeamError::MembersStillActive {
                team_name: team_name.to_owned(),
                active_members,
            });
        }
        self.ports
            .paths
            .remove_team_dir(team_name)
            .map_err(directory_error)?;
        self.cache.clear(session_id);
        // 团队已经不在：leader 身份反查的缓存也必须丢掉，否则下一次反查还会回答"它是 leader"。
        self.cache.forget_leader_identity(session_id);
        // 团队已经不在了：识别色计数也没有意义，留着会让同名重建的团队接着上一支的颜色继续轮转。
        lock(&self.color_index).remove(team_name);

        // 目录与会话指针都删除之后才发 `team.deleted`：DTO 的 `sessionID` 可选，但删除之后不再
        // 依赖 leader 会话，这里保持缺省，事件按进程级全局流映射。
        self.ports.events.team_deleted(Some(team_name));
        Ok(())
    }

    /// 把团队允许路径写成成员会话的 allow 规则。
    ///
    /// 只追加 allow，不改既有 deny；单条失败或服务缺席只记 WARN，不阻断派生。相对路径按团队
    /// 工作目录展开，没有工作目录时跳过该条，避免把成员目录猜成本机根目录。
    async fn apply_allowed_paths(
        &self,
        manifest: &TeamManifest,
        member: &Member,
        leader_session: &SessionId,
    ) {
        if manifest.allowed_paths.is_empty() {
            return;
        }
        let Some(rules) = self.ports.permission_rules.as_ref() else {
            agent_telemetry::event!(
                Warn,
                "the permission rule service is absent; allowed paths were skipped",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name = %manifest.name,
                member_name = %member.name,
                "the permission rule service is absent; allowed paths were skipped"
            );
            return;
        };
        let cwd = self.ports.session.api.get_cwd(leader_session).ok();
        let session_id = member.member_agent_id.as_str().to_owned();
        for allowed in &manifest.allowed_paths {
            if !std::path::Path::new(&allowed.path).is_absolute() && cwd.is_none() {
                agent_telemetry::event!(
                    Warn,
                    "an allowed path is relative and the team working directory is unavailable",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    team_name = %manifest.name,
                    member_name = %member.name,
                    "an allowed path is relative and the team working directory is unavailable"
                );
                continue;
            }
            for template in allowed_paths::rules_for(allowed, cwd.as_deref()) {
                let request = AddPermissionRuleRequest {
                    source: PermissionRuleSource::Session,
                    behavior: RuleBehavior::Allow,
                    rule_value: PermissionRuleValue {
                        tool_name: template.tool.to_owned(),
                        rule_content: Some(template.content.clone()),
                    },
                    directory: None,
                    workspace: None,
                    session_id: Some(session_id.clone()),
                };
                if rules.add_permission_rule(request).await.is_err() {
                    agent_telemetry::event!(Warn, "an allowed-path session rule was not applied");
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        team_name = %manifest.name,
                        member_name = %member.name,
                        "an allowed-path session rule was not applied"
                    );
                } else {
                    let mut rules = BTreeMap::new();
                    rules.insert(
                        "content".to_owned(),
                        serde_json::Value::String(template.content.clone()),
                    );
                    self.ports.events.permission_update(
                        &manifest.name,
                        template.tool,
                        rules,
                        "allow",
                    );
                }
            }
        }
    }

    /// 派生一个团队成员（只允许 leader 调用）。
    ///
    /// 步骤与失败点：
    ///
    /// 1. 团队名必须是单段路径名，否则 [`AgentTeamError::Internal`]（固定说明
    ///    `invalid team name`）；成员名规整后同样必须是单段路径名（它同时是邮箱目录名），否则
    ///    [`AgentTeamError::MissingField`]（`field = "member_name"`）；权限模式名必须是契约
    ///    里的六个取值之一，否则 [`AgentTeamError::InvalidMode`]。
    /// 2. 档案不存在返回 [`AgentTeamError::TeamNotFound`]；调用方不是 leader 会话返回
    ///    [`AgentTeamError::NotOwner`]；同名成员在册返回
    ///    [`AgentTeamError::MemberExists`]（**不**静默改名）。
    /// 3. 分配成员标识、成员代理标识与识别色（**按团队**各有一份 [`COLOR_PALETTE`] 轮转；取色与
    ///    推进在同一把锁里完成，两个并发的派生因此不会拿到同一个下标），状态写 `Running`。
    /// 4. 按 CAS 循环把成员行追加进名册（[`TeamArchive::save`] 在版本冲突时按磁盘优先合并，会丢弃
    ///    本次新增的成员，因此必须"读 → 改 → 带 revision 写 → 重读确认"）。
    /// 5. [`MemberLifecycle::spawn`] 受理第一轮工作（任务运行时可用时同时为这一轮登记一条任务，
    ///    编号写回成员行）；失败时尽力把成员行撤掉再返回错误——调用方不会拿到成员视图，名册也不该
    ///    留下一个从没跑起来的成员。
    /// 6. 成功后刷新静态段缓存。
    ///
    /// 成员的 `cwd` 与 `initial_task` 只写进名册：生命周期层有意不用它们（成员与 leader 共用目录、
    /// 初始任务走本轮的 prompt），见 [`lifecycle`] 的模块文档。
    ///
    /// 已知缺口（装配侧）：第 5 步失败时撤掉的是名册行，**不关闭**生命周期层刚刚建好的成员会话——
    /// 本层没有关闭/删除会话的入口，收场属于成员终止与代次退出路径。因此"失败不留成员"成立，
    /// "失败不留会话"只对建会话本身失败的那条路径成立。
    pub(crate) async fn create_member_as(
        &self,
        request: CreateMemberRequest,
        caller: &CallerIdentity,
    ) -> Result<MemberInfo, AgentTeamError> {
        let team_name = request.team_name.clone();
        validate_team_name(&team_name)?;
        let name = request.member_name.trim().to_owned();
        if !is_single_segment(&name) {
            return Err(AgentTeamError::MissingField {
                field: "member_name".to_owned(),
            });
        }
        if let Some(mode) = request.permission_mode.as_deref()
            && parse_permission_mode(mode).is_none()
        {
            return Err(AgentTeamError::InvalidMode {
                mode: mode.to_owned(),
            });
        }
        let manifest = self.ports.archive.load(&team_name).await?;
        if manifest.leader_session.as_ref() != Some(&caller.session_id) {
            return Err(AgentTeamError::NotOwner {
                agent_id: caller.agent_id.as_str().to_owned(),
            });
        }
        if manifest.members.iter().any(|member| member.name == name) {
            return Err(AgentTeamError::MemberExists { member_name: name });
        }
        // 运行后端在建队时已经快照进档案：派生只读它，不再按当前环境重新探测。
        let backend = manifest.teammate_backend;
        // 成员宿主（独立进程 + 控制通道 + 租约）尚未接通：宁可拒绝派生，也不能在档案里写
        // `tmux` 而让进程内生命周期去跑这个成员——那会让名册与真实形态不一致。
        if backend != TeamBackend::InProcess {
            return Err(AgentTeamError::UnsupportedRuntime {
                location: match backend {
                    TeamBackend::InProcess => unreachable!(),
                    TeamBackend::Tmux => "tmux",
                    TeamBackend::Iterm2 => "iterm2",
                }
                .to_owned(),
                hint: Some(
                    "this build has no split-pane member host; use in-process teammates".to_owned(),
                ),
            });
        }
        let color = self.take_color(&team_name);
        let now = Utc::now();
        // 强制计划：成员会话直接进 `plan`，请求的权限模式先存进 `pre_plan_mode`；leader 批准后
        // 才可以切回它执行。非强制计划不占这个字段。
        let pre_plan_mode = request.force_plan.then(|| {
            request
                .permission_mode
                .clone()
                .unwrap_or_else(|| "auto".to_owned())
        });
        let member = Member {
            member_id: Uuid::new_v4().to_string(),
            name: name.clone(),
            member_agent_id: AgentId::from(Uuid::new_v4().to_string()),
            agent_type: None,
            backend,
            cwd: request.cwd.clone().unwrap_or_default(),
            initial_task: Some(request.task_prompt.clone()),
            model: request
                .model
                .clone()
                .or_else(|| manifest.teammate_default_model.clone()),
            color: Some(color),
            force_plan: request.force_plan,
            status: transition(None, MemberTrigger::Spawned)
                .next
                .unwrap_or(MemberStatus::Running),
            permission_mode: if request.force_plan {
                Some("plan".to_owned())
            } else {
                request.permission_mode.clone()
            },
            joined_at: now,
            updated_at: now,
            task_id: None,
            pre_plan_mode,
        };
        self.append_member(&team_name, member.clone()).await?;
        let progress_session = SessionId::from(member.member_agent_id.as_str());
        self.ports.progress.track(progress_session.clone());
        // 会话建好、首轮提交之前把团队允许路径转成该成员的会话规则；失败只告警，不阻断派生。
        self.apply_allowed_paths(&manifest, &member, &caller.session_id)
            .await;
        let spawned = self
            .ports
            .lifecycle
            .spawn(SpawnMember {
                team_name: team_name.clone(),
                member: member.clone(),
                task_prompt: request.task_prompt,
                caller_session: caller.session_id.clone(),
                caller_agent: caller.agent_id.clone(),
            })
            .await;
        match spawned {
            Ok(info) => {
                // 识别色在取色时已经推进（见 `take_color`）：并发派发的两个成员因此不会撞色。
                self.refresh_cache(&caller.session_id).await;
                Ok(info)
            }
            Err(error) => {
                self.ports.progress.forget(&progress_session);
                if let Err(cleanup) =
                    remove_member(&*self.ports.archive, &team_name, &member.name).await
                {
                    agent_telemetry::event!(
                        Warn,
                        "the roster row of a member that failed to start could not be removed",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        team_name = %team_name,
                        member_name = %member.name,
                        code = cleanup.code(),
                        "the roster row of a member that failed to start could not be removed"
                    );
                }
                // 失败路径也写了档案（追加后再撤掉）：leader 身份缓存按保守口径一起失效。
                self.cache.forget_leader_identity(&caller.session_id);
                Err(error)
            }
        }
    }

    /// 给一个在册成员投递一条纯文本消息。
    ///
    /// **团队名先校验**：团队名必须是单段路径名（它是邮箱目录的一层，也是档案路径的一层），否则
    /// 返回 [`AgentTeamError::Internal`]（固定说明 `invalid team name`），不碰磁盘。
    ///
    /// **归属校验**（裁决 81）：只有这支团队的 leader 会话，或由它反查得到的团队身份就是本团队的
    /// 会话，才能投递；否则返回 [`AgentTeamError::Internal`]（固定说明
    /// `only team members may message this team`），**不写邮箱**。没有这条校验，任何会话都能往
    /// 别人的团队邮箱里塞正文，而 leader 会把成员投递当作用户消息读。
    ///
    /// 收件人必须**在册**：`"user"`（人类用户）与任何不认识的名字都返回
    /// [`AgentTeamError::MemberNotFound`]，此时**不写邮箱**。发送者取请求里的
    /// [`SendMessageRequest::sender_name`]，缺省为 `"user"`；发送者名先去掉首尾空白，再按单段路径名
    /// 校验（它是邮箱分片文件名），空名或带分隔符返回 [`AgentTeamError::MissingField`]
    /// （`field = "sender_name"`）——否则 `" user "` 会变成另一个分片。
    ///
    /// 写入成功返回 [`SendMessageResult`]：`success` 只表示邮箱写入已确认，不表示收件人已经读过或
    /// 已经动手。
    pub(crate) async fn send_message_as(
        &self,
        request: SendMessageRequest,
        caller: &CallerIdentity,
    ) -> Result<SendMessageResult, AgentTeamError> {
        let team_name = request.team_name;
        validate_team_name(&team_name)?;
        let manifest = self.ports.archive.load(&team_name).await?;
        if !self.may_message(&manifest, caller).await? {
            return Err(not_a_member());
        }
        let recipient = request.recipient_name;
        if !manifest
            .members
            .iter()
            .any(|member| member.name == recipient)
        {
            return Err(AgentTeamError::MemberNotFound {
                team_name,
                member_name: recipient,
            });
        }
        let sender = request
            .sender_name
            .map(|name| name.trim().to_owned())
            .unwrap_or_else(|| USER_SENDER.to_owned());
        if !is_single_segment(&sender) {
            return Err(AgentTeamError::MissingField {
                field: "sender_name".to_owned(),
            });
        }
        // 事件正文要留一份：`request.message` 会随邮箱条目一起被移走。
        let message_text = request.message.clone();
        self.ports
            .mailbox
            .append(
                &team_name,
                &recipient,
                &sender,
                NewMailboxEntry {
                    sender: sender.clone(),
                    recipient: recipient.clone(),
                    body: Some(request.message),
                    structured: None,
                    request_id: None,
                    expires_at: None,
                },
            )
            .await?;
        // 邮箱写入确认之后才发 `team.inbox.message`（全局作用域，载荷没有会话标识）。
        self.ports.events.inbox_message(
            &team_name,
            &recipient,
            &sender,
            &message_text,
            &Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        );
        // 同进程成员：写邮箱后直接唤醒。分屏成员在各自进程里由 watcher 轮询自己的邮箱；
        // 这里失败或返回 false 都不影响消息已经写入邮箱。
        if let Err(error) = self
            .ports
            .lifecycle
            .wake_member(&team_name, &recipient)
            .await
        {
            agent_telemetry::event!(
                Warn,
                "the message was written but the member wake-up failed"
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name,
                member_name = %recipient,
                code = error.code(),
                "the message was written but the member wake-up failed"
            );
        }
        Ok(SendMessageResult {
            success: true,
            recipient_name: recipient,
        })
    }

    /// 调用方是否有权向这支团队投递：是 leader 会话，或反查得到的团队身份属于本团队。
    ///
    /// leader 会话不写归属指针（它由档案的 `leader_session` 认定），因此先按档案判断；其余会话走
    /// [`IdentityResolver::resolve`]。没有指针（`Ok(None)`）与"属于别的团队"同样回答 `false`；
    /// 身份层自身的失败（元数据或档案读不出来）照实上抛——那是可诊断的上游故障，不该被说成
    /// "你不是成员"。
    async fn may_message(
        &self,
        manifest: &TeamManifest,
        caller: &CallerIdentity,
    ) -> Result<bool, AgentTeamError> {
        if manifest.leader_session.as_ref() == Some(&caller.session_id) {
            return Ok(true);
        }
        let identity = self.ports.identity.resolve(&caller.session_id).await?;
        Ok(identity.is_some_and(|identity| identity.team_name == manifest.name))
    }

    /// 请求一个成员协商关闭；归属校验通过后转交 [`ShutdownCoordinator::request_shutdown`]（幂等）。
    ///
    /// 团队名先按单段路径名校验（关闭路径同样按它定位档案与邮箱），不合法返回
    /// `Internal { detail: "invalid team name" }`。随后读档案校验调用方是**本团队的 leader 会话**：
    /// 不是则返回固定说明的 `Internal`（[`NOT_TEAM_LEADER`]），不触达成员、不写邮箱。
    pub(crate) async fn shutdown_member_as(
        &self,
        caller: &CallerIdentity,
        team_name: &str,
        member_name: &str,
    ) -> Result<MemberOperationResult, AgentTeamError> {
        validate_team_name(team_name)?;
        let manifest = self.ports.archive.load(team_name).await?;
        ensure_leader(&manifest, caller)?;
        let result = self
            .ports
            .shutdown
            .request_shutdown(team_name, member_name)
            .await;
        // 关闭请求会写邮箱/名册：leader 身份缓存按保守口径失效（团队本身没变，代价是一次重扫）。
        self.cache.forget_leader_identity(&caller.session_id);
        result
    }

    /// 强制终止一个成员；归属校验通过后转交 [`ShutdownCoordinator::terminate`]（幂等）。
    ///
    /// 团队名先按单段路径名校验（终止路径同样按它定位档案与邮箱），不合法返回
    /// `Internal { detail: "invalid team name" }`。随后读档案校验调用方是**本团队的 leader 会话**：
    /// 不是则返回固定说明的 `Internal`（[`NOT_TEAM_LEADER`]），不中断任何运行。
    pub(crate) async fn terminate_member_as(
        &self,
        caller: &CallerIdentity,
        team_name: &str,
        member_name: &str,
    ) -> Result<MemberOperationResult, AgentTeamError> {
        validate_team_name(team_name)?;
        let manifest = self.ports.archive.load(team_name).await?;
        ensure_leader(&manifest, caller)?;
        let result = self.ports.shutdown.terminate(team_name, member_name).await;
        if let Ok(result) = &result
            && result.status == MemberOperationStatus::Terminated
            && let Some(member) = manifest
                .members
                .iter()
                .find(|member| member.name == member_name)
        {
            self.ports
                .progress
                .forget(&SessionId::from(member.member_agent_id.as_str()));
        }
        // 终止会写名册：leader 身份缓存按保守口径失效。
        self.cache.forget_leader_identity(&caller.session_id);
        result
    }

    /// 列出团队摘要：按会话收窄，或给出全部团队。
    ///
    /// `session` 是 `Some` 时只保留 `leader_session` 等于它的档案；`None` 时聚合档案里的每一支
    /// 团队（REST 的启动器全集作用域）。计数只统计成员，**不含 leader**：leader 是主会话本身，按
    /// 本设计的档案形状不登记为成员行，因此 `member_count` 等于名册长度。本期一个会话至多一支
    /// 团队，`Some` 的结果最多一项；没有团队时返回空列表，不返回错误。
    pub(crate) async fn list_teams_as(
        &self,
        session: Option<&SessionId>,
    ) -> Result<Vec<TeamSummary>, AgentTeamError> {
        let manifests = self.ports.archive.list().await?;
        Ok(manifests
            .into_iter()
            .filter(|manifest| match session {
                Some(session_id) => manifest.leader_session.as_ref() == Some(session_id),
                None => true,
            })
            .map(|manifest| summarize(&manifest))
            .collect())
    }

    /// 批量切换成员权限模式：**全有或全无**。
    ///
    /// 团队名先按单段路径名校验，不合法返回 `Internal { detail: "invalid team name" }`（不读档案）。
    /// 随后读档案校验调用方是**本团队的 leader 会话**：不是则返回固定说明的 `Internal`
    /// （[`NOT_TEAM_LEADER`]），整批不动。改档位是授权决定，成员之间互相提权会绕过 leader，
    /// 因此这里只接受 leader。
    ///
    /// 归属通过后校验全部成员名（任一不在册返回 [`AgentTeamError::MemberNotFound`]，整批失败）
    /// 与全部模式名（不在契约的六个取值里返回 [`AgentTeamError::InvalidMode`]），然后按 CAS
    /// 循环一次写入整批变更：读档案 → 逐条改 → 带读到的 revision 写 → 重读确认每条都已落到目标模式。
    ///
    /// `updated_count` 只统计**实际发生变化**的条目，`changes` 也只回填这些条目；一条变更都没有时
    /// 不写档案（不无谓地推高 revision）；确认通过后刷新静态段缓存。
    pub(crate) async fn set_member_modes_as(
        &self,
        request: SetMemberModesRequest,
        caller: &CallerIdentity,
    ) -> Result<ModeChangeResult, AgentTeamError> {
        let team_name = request.team_name.clone();
        validate_team_name(&team_name)?;
        let manifest = self.ports.archive.load(&team_name).await?;
        ensure_leader(&manifest, caller)?;
        // 事件作用域是 leader 会话：本方法只接受 leader，因此这里总是有值；先留一份，循环里读到的
        // 档案会被改档位本身推高 revision，但 leader 会话不随之改变。
        let leader_session = manifest.leader_session.clone();
        for change in &request.changes {
            if !manifest
                .members
                .iter()
                .any(|member| member.name == change.member_name)
            {
                return Err(member_not_found(&team_name, &change.member_name));
            }
        }
        for change in &request.changes {
            if parse_permission_mode(&change.mode).is_none() {
                return Err(AgentTeamError::InvalidMode {
                    mode: change.mode.clone(),
                });
            }
        }
        for _ in 0..ROSTER_ATTEMPTS {
            let manifest = self.ports.archive.load(&team_name).await?;
            let revision = manifest.revision;
            let mut next = manifest;
            let mut changed: Vec<MemberModeChange> = Vec::new();
            let mut applied: Vec<AppliedModeChange> = Vec::new();
            for change in &request.changes {
                let Some(member) = next
                    .members
                    .iter_mut()
                    .find(|member| member.name == change.member_name)
                else {
                    return Err(member_not_found(&team_name, &change.member_name));
                };
                if member.permission_mode.as_deref() == Some(change.mode.as_str()) {
                    continue;
                }
                // 变更前的档位只进事件：契约的 `MemberModeChange` 没有这个字段，也不该为了发事件
                // 去扩大公开结果形状。
                applied.push(AppliedModeChange {
                    member_name: member.name.clone(),
                    member_agent_id: member.member_agent_id.as_str().to_owned(),
                    previous_mode: member.permission_mode.clone(),
                    current_mode: change.mode.clone(),
                });
                member.permission_mode = Some(change.mode.clone());
                member.updated_at = Utc::now();
                changed.push(MemberModeChange {
                    member_name: change.member_name.clone(),
                    mode: change.mode.clone(),
                });
            }
            if changed.is_empty() {
                return Ok(ModeChangeResult {
                    success: true,
                    team_name: team_name.clone(),
                    updated_count: 0,
                    changes: Vec::new(),
                });
            }
            self.ports.archive.save(next, revision).await?;
            // 事件紧跟成功的 save（写入已被接受）而不是等确认读：确认读失败时 save 已经生效，
            // 事件若排在它之后，调用方重试会读到"已经是目标档位"并提前返回 `updated_count = 0`，
            // 事件就永久丢失了。确认读只决定是否重试；重试时已落地的成员不会再进 `applied`。
            // 已知代价：若 save 的内容被磁盘优先合并掉、确认又失败，重试会对同一成员再发一次
            // ——这里接受"重复"而不是"丢失"（消费方可按成员与 revision 去重）。
            for change in &applied {
                self.ports
                    .events
                    .mode_set_request(&team_name, &change.current_mode);
                self.ports.events.member_mode_changed(
                    &team_name,
                    &change.member_name,
                    Some(change.member_agent_id.as_str()),
                    leader_session.as_ref().map(SessionId::as_str),
                    change.previous_mode.as_deref(),
                    &change.current_mode,
                    caller.agent_id.as_str(),
                );
            }
            let stored = self.ports.archive.load(&team_name).await?;
            let confirmed = request.changes.iter().all(|change| {
                stored
                    .members
                    .iter()
                    .find(|member| member.name == change.member_name)
                    .is_some_and(|member| {
                        member.permission_mode.as_deref() == Some(change.mode.as_str())
                    })
            });
            if confirmed {
                if let Some(session) = stored.leader_session.clone() {
                    self.refresh_cache(&session).await;
                }
                return Ok(ModeChangeResult {
                    success: true,
                    team_name: team_name.clone(),
                    updated_count: u32::try_from(changed.len()).unwrap_or(u32::MAX),
                    changes: changed,
                });
            }
        }
        Err(roster_concurrent())
    }

    /// 查询单个成员的详情：档案快照 + 当前观测状态 + **当前在途**的运行轮次数。
    ///
    /// 团队名先按单段路径名校验，不合法返回 `Internal { detail: "invalid team name" }`。
    /// 观测状态以运行时的对外状态为准（空闲唯一对应 [`MemberStatus::Idle`]）；实例已经不在
    /// （[`AgentError::NotFound`] / [`AgentError::Disposed`]，进程重启后常见）时退回档案状态。其余
    /// 运行时读失败按 [`AgentTeamError::Runtime`] 上报。轮次数来自成员台账，是"还有几轮在
    /// 后台推进"，不是历史累计的已完成轮数（裁决 80）。
    pub(crate) async fn get_member_detail_as(
        &self,
        team_name: &str,
        member_name: &str,
    ) -> Result<MemberDetail, AgentTeamError> {
        validate_team_name(team_name)?;
        let manifest = self.ports.archive.load(team_name).await?;
        let Some(member) = manifest
            .members
            .into_iter()
            .find(|member| member.name == member_name)
        else {
            return Err(member_not_found(team_name, member_name));
        };
        let archived = member.status;
        let session = SessionId::from(member.member_agent_id.as_str());
        let status = match self.ports.runtime.api.status(&session) {
            Ok(snapshot) => observed_status(snapshot.agent_state.status, archived),
            Err(AgentError::NotFound | AgentError::Disposed) => archived,
            Err(error) => return Err(crate::error::agent_error(error)),
        };
        let running_rounds = self
            .ports
            .lifecycle
            .running_rounds(team_name, member_name)
            .await;
        Ok(MemberDetail {
            member,
            status,
            running_rounds,
        })
    }

    /// 按会话反查团队身份。
    ///
    /// 两条来路（裁决 96）：
    ///
    /// 1. **成员**读 session-meta 的归属指针（[`IdentityResolver::resolve`]）；
    /// 2. 没有指针时按**档案的 `leader_session`**反查 leader 身份。leader 是主会话本身，不写
    ///    归属指针；成员名取邮箱收件人名 [`LEADER_MAILBOX`]，因此 leader 的邮箱附件能按同一个
    ///    名字读到成员汇报。
    ///
    /// 会话既不是成员也不领队时返回 `Ok(None)`。指针读失败或指向不可确证的团队时照实上抛：
    /// 那是可诊断的上游故障，不该被降级成"没有身份"。
    ///
    /// # 缓存
    ///
    /// leader 回退要枚举每支团队的档案，而两个附件 Mapper 会对每个会话各调一次、每个请求两次
    /// （`TurnStart` 与 `ContextAssembly`）。因此结果（含"确认不领队"的否定结果）按会话记进
    /// [`TeamContextCache`]，命中时直接回答、不再碰档案。协调器是唯一的失效方：`refresh_cache`
    /// 与 `disband_team_as` 等**档案写入之后**都会丢弃相关条目（见各调用点）。
    pub(crate) async fn resolve_identity_as(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Identity>, AgentTeamError> {
        if let Some(identity) = self.ports.identity.resolve(session_id).await? {
            return Ok(Some(identity));
        }
        if let Some(cached) = self.cache.cached_leader_identity(session_id) {
            return Ok(cached);
        }
        let manifests = self.ports.archive.list().await?;
        let leader = manifests
            .into_iter()
            .find(|manifest| manifest.leader_session.as_ref() == Some(session_id))
            .map(|manifest| Identity {
                team_id: manifest.team_id,
                team_name: manifest.name,
                // 注意：这三个字段是合成的。leader 没有名册行（也从未分配识别色），
                // `member_id` 与 `member_agent_id` 都取档案的 leader 代理标识，`color` 为
                // `None`；目前只有邮箱 Mapper 的收件人（`member_name`）有消费者，其余字段是
                // 占位，改动时要重新约定语义。
                member_id: manifest.leader_id.as_str().to_owned(),
                // leader 的收件人名：成员汇报写进这个邮箱目录，leader 读信也从这里读。
                member_name: LEADER_MAILBOX.to_owned(),
                color: None,
                role: TeamRole::Leader,
                member_agent_id: manifest.leader_id,
            });
        self.cache
            .set_leader_identity(session_id.clone(), leader.clone());
        Ok(leader)
    }

    /// 恢复一个会话的团队上下文：按 leader 会话找到团队、登记 leader 的冻结选项、刷新静态段缓存
    /// 并返回团队视图。
    ///
    /// 只读操作，不重建成员会话、不写档案；会话没有团队时返回 `Ok(None)`（缓存条目同时被清掉）。
    /// leader 选项的登记与建队同一口径：找不到团队就没有可登记的选项，登记失败只记 WARN。
    pub(crate) async fn restore_team_context_as(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<TeamInfo>, AgentTeamError> {
        let manifests = self.ports.archive.list().await?;
        let found = manifests
            .into_iter()
            .find(|manifest| manifest.leader_session.as_ref() == Some(session_id));
        // 恢复之后同样要把 leader 的可唤醒前提补齐：进程重启后结算路径只剩这份登记。
        if let Some(manifest) = &found {
            self.supply_leader_options(manifest);
        }
        self.refresh_cache(session_id).await;
        Ok(found.map(|manifest| team_info(&manifest)))
    }

    /// 回收孤儿团队；直接转交 [`OrphanSweeper::sweep`]。
    ///
    /// 调用方**只能在确认没有别的活跃会话时**调用它（启动期清理）：回收的判据只有"可解析、不属于
    /// 当前会话、没有活跃成员、超过保留期"，另一个还开着的会话的 idle 团队同样满足这四条。会话退出
    /// 期的清理应当只处理该会话登记的团队（解散/收尾），不走这里。
    pub(crate) async fn cleanup_orphan_teams_as(
        &self,
        current_session: &SessionId,
    ) -> Result<Vec<String>, AgentTeamError> {
        let swept = self.ports.sweeper.sweep(current_session).await?;
        // 回收删掉的是别的会话的团队：leader 身份缓存可能仍把那些会话指到已删除的团队。
        // 只清身份缓存，保留仍然活着的 leader 的名册快照。
        self.cache.clear_leader_identities();
        Ok(swept)
    }

    /// 装配期全量回收孤儿团队：直接转交 [`OrphanSweeper::sweep_all`]。
    ///
    /// 与 [`TeamCoordinator::cleanup_orphan_teams_as`] 的差别只有一个：没有"当前会话"可以排除。
    /// 插件装配（activation）时本进程还没有会话，因此这正是"下次启动"那次清理；保留期（默认
    /// 7 天）与"无活跃成员"是它防误删的全部边界。同一进程里重新装配本插件时，这个前提不再成立，
    /// 宿主需要保证没有别的活跃会话（见 [`recovery`] 的模块文档）。
    pub(crate) async fn sweep_orphans_as(&self) -> Result<Vec<String>, AgentTeamError> {
        let started = Instant::now();
        let swept = self.ports.sweeper.sweep_all().await?;
        // 与显式调用同一口径：删掉的团队可能还留在 leader 身份缓存里。
        self.cache.clear_leader_identities();
        observe::recovery_finished(
            None,
            "succeeded",
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            swept.len(),
        );
        Ok(swept)
    }

    /// 收尾一个正在销毁的会话登记的全部团队：终止成员，再整目录删除。
    ///
    /// 这是"三时机"里的**会话销毁**：与解散（[`TeamCoordinator::disband_team_as`]）的区别是
    /// 不等成员收场、不看保留期——会话已经没用了，成员实例也不值得再等。步骤：
    ///
    /// 1. 列档案，筛出 `leader_session == session_id` 的团队；读不出档案的团队**不处理**（保留
    ///    原件，留给启动期扫描与运维），同一个会话名下的一支团队失败不影响其它团队。
    /// 2. 逐个 [`ShutdownCoordinator::terminate`]：取消在途轮次、`abort`、`dispose`、收敛名册/
    ///    身份指针/任务终态。`abort`/`dispose` 报 `NotFound`/`Disposed`（实例已被宿主释放）记
    ///    DEBUG，其余失败记 WARN；两种情况都补一次 [`ShutdownCoordinator::converge`]（`terminate`
    ///    在中断/释放失败时会提前返回），目录仍然要删。
    /// 3. 整目录删除（`TeamPaths::remove_team_dir`，`NotFound` 视为已达成）；失败只记 WARN，
    ///    该团队留给启动期扫描。
    /// 4. 无论删除成败，都丢掉该会话的名册快照、leader 身份缓存与该团队的识别色计数。
    ///
    /// **幂等**：两个会话事件（closed、deleted）可能先后到达，也可能并发；第二次列档案时已删的
    /// 团队不再出现，目录删除本身也把 `NotFound` 当成功。返回本次确认收尾的团队名（按扫描顺序）。
    pub(crate) async fn reclaim_session_teams_as(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<String>, AgentTeamError> {
        let manifests = self.ports.archive.list().await?;
        let mut reclaimed = Vec::new();
        for manifest in manifests {
            if manifest.leader_session.as_ref() != Some(session_id) {
                continue;
            }
            // 成员先收场：会话正在销毁，协商已经没有意义，只做强制终止；失败不阻止删目录。
            for member in &manifest.members {
                if let Err(error) = self
                    .ports
                    .shutdown
                    .terminate(&manifest.name, &member.name)
                    .await
                {
                    if expected_teardown_failure(&error) {
                        // 宿主（agent-runtime）自己也订阅了同一个事件，实例可能已经被它释放。
                        // 这不是故障：名册/指针/任务仍有下文那次收敛要收尾。
                        agent_telemetry::event!(
                            Debug,
                            "a member instance was already gone when its session was closing",
                        );
                        tracing::debug!(
                            team_name = %manifest.name,
                            member_name = %member.name,
                            code = error.code(),
                            "a member instance was already gone when its session was closing"
                        );
                    } else {
                        agent_telemetry::event!(
                            Warn,
                            "a team member could not be terminated while its session was closing",
                        );
                        tracing::warn!(
                            team_name = %manifest.name,
                            member_name = %member.name,
                            code = error.code(),
                            "a team member could not be terminated while its session was closing"
                        );
                    }
                    // `terminate` 在 `abort`/`dispose` 失败时提前返回，三处收敛没有执行；
                    // 这里补一次（各项失败由收敛层自己记日志），免得成员任务一直停在 Running。
                    let _ = self
                        .ports
                        .shutdown
                        .converge(&manifest.name, &member.name)
                        .await;
                }
            }
            match self.ports.paths.remove_team_dir(&manifest.name) {
                Ok(()) => reclaimed.push(manifest.name.clone()),
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "a team directory could not be removed while its session was closing",
                    );
                    tracing::warn!(
                        team_name = %manifest.name,
                        kind = ?error.kind(),
                        "a team directory could not be removed while its session was closing"
                    );
                }
            }
            self.cache.clear(session_id);
            // 团队已经不在：leader 身份反查的缓存也必须丢掉，否则下一次反查还会回答"它是 leader"。
            self.cache.forget_leader_identity(session_id);
            lock(&self.color_index).remove(&manifest.name);
        }
        Ok(reclaimed)
    }

    /// 对一支团队的每个成员做一次存活观测，返回每个成员的报告。
    ///
    /// 扫描所有团队的进程内成员，终止已经超过阶段阈值与缓冲的成员。
    ///
    /// 进度表由运行时事件维护；没有进度记录的成员（例如本进程恢复出的旧成员）跳过，避免把
    /// "没有观测"误判成"没有进展"。终止失败只记 WARN，下一拍重试。
    pub async fn reap_stale_members_as(&self) -> Result<(), AgentTeamError> {
        let manifests = self.ports.archive.list().await?;
        let now = Instant::now();
        let thresholds = HeartbeatThresholds::default();
        for manifest in manifests {
            for member in &manifest.members {
                if member.backend != TeamBackend::InProcess
                    || member.status != MemberStatus::Running
                {
                    continue;
                }
                let session = SessionId::from(member.member_agent_id.as_str());
                let Some(progress) = self.ports.progress.snapshot(&session) else {
                    continue;
                };
                let Ok(snapshot) = self.ports.runtime.api.status(&session) else {
                    continue;
                };
                let report = evaluate(
                    &LivenessInput {
                        snapshot: &snapshot,
                        stage: Some(progress.phase),
                        last_progress: Some(progress.last_progress),
                        now,
                        member_name: &member.name,
                    },
                    &thresholds,
                );
                if report.alive {
                    continue;
                }
                agent_telemetry::event!(Warn, "a stale team member was terminated");
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    team_name = %manifest.name,
                    member_name = %member.name,
                    phase = ?report.phase,
                    "a stale team member was terminated"
                );
                match self
                    .ports
                    .shutdown
                    .terminate_with_reason(&manifest.name, &member.name, "terminated")
                    .await
                {
                    Ok(result) if result.status == MemberOperationStatus::Terminated => {
                        self.ports.progress.forget(&session);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        agent_telemetry::event!(
                            Warn,
                            "a stale team member could not be terminated",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            team_name = %manifest.name,
                            member_name = %member.name,
                            code = error.code(),
                            "a stale team member could not be terminated"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// 团队名先按单段路径名校验，不合法返回 `Internal { detail: "invalid team name" }`。
    /// 只读：不写心跳文件、不因为判定失联就终止成员。`stage` 与 `last_progress` 都给 `None`：本期
    /// 没有进程内的阶段记录源，判定因此按"运行时状态 + 无进展"计算（空闲永不判死，见 [`liveness`]）。
    /// 运行时状态读不出来按 [`AgentTeamError::Runtime`] 上报。
    pub(crate) async fn check_heartbeat_as(
        &self,
        team_name: &str,
    ) -> Result<Vec<LivenessReport>, AgentTeamError> {
        validate_team_name(team_name)?;
        let manifest = self.ports.archive.load(team_name).await?;
        let thresholds = HeartbeatThresholds::default();
        let now = Instant::now();
        let mut reports = Vec::with_capacity(manifest.members.len());
        for member in &manifest.members {
            let session = SessionId::from(member.member_agent_id.as_str());
            let snapshot = self
                .ports
                .runtime
                .api
                .status(&session)
                .map_err(crate::error::agent_error)?;
            let input = LivenessInput {
                snapshot: &snapshot,
                stage: None,
                last_progress: None,
                now,
                member_name: &member.name,
            };
            reports.push(evaluate(&input, &thresholds));
        }
        Ok(reports)
    }

    /// 取下一个识别色：8 色轮转，按团队各自计数。
    ///
    /// 取色与推进在**同一把锁**里完成，因此两个并发的 `Agent(member)` 调用不会拿到同一个下标
    /// （先读后推进会让它们都读到同一个位置）。代价是失败的派生也会消耗一种颜色——颜色只用于
    /// 界面识别，重名/重试不值得为它引入第二把锁或回滚逻辑。
    fn take_color(&self, team_name: &str) -> String {
        let mut index = lock(&self.color_index);
        let entry = index.entry(team_name.to_owned()).or_insert(0);
        let current = *entry;
        *entry = entry.saturating_add(1);
        COLOR_PALETTE[current as usize % COLOR_PALETTE.len()].to_owned()
    }

    /// 按团队名登记 leader 的冻结运行选项（建队与恢复上下文之后各一次）。
    ///
    /// leader **不在名册里**（名册只登记成员），因此"找不到 leader 成员行"是正常形状而不是故障：
    /// 此时按"空成员标识 + 无颜色"登记，唤醒只需要一个与 leader 首轮一致的实例身份。这条降级**不**
    /// 记日志——每支团队都会走到它，为一件正常的事刷 WARN 只会淹没真正的诊断。
    ///
    /// 登记失败只记 WARN，**不让建队/恢复失败**：档案已经落盘，唤醒只是它的后续尽力而为；把一次
    /// 选项登记失败说成"建队失败"会让调用方重试一次已经成功的写入。
    fn supply_leader_options(&self, manifest: &TeamManifest) {
        let leader = manifest
            .members
            .iter()
            .find(|member| member.member_agent_id == manifest.leader_id);
        if let Err(error) = self
            .ports
            .lifecycle
            .set_leader_options(&manifest.name, leader_options(manifest, leader))
        {
            agent_telemetry::event!(
                Warn,
                "the leader options of the team could not be registered; the idle report waits for the leader's next turn",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name = %manifest.name,
                code = error.code(),
                "the leader options of the team could not be registered; the idle report waits for the leader's next turn"
            );
        }
    }

    /// 重新求值 leader 会话的静态段快照并写入缓存。
    ///
    /// 失败只记一条 WARN 而**不**让调用失败：档案已经落盘，缓存只是"下一次请求看到的名册"，下一轮
    /// 刷新会重新求值；把一次缓存求值失败说成"建队失败"会让调用方重试一次已经成功的写入。
    ///
    /// 这也是 leader 身份缓存的失效点之一：本函数在每个档案写入路径（建队、派生、改档位）之后被
    /// 调用，而 leader 反查缓存只回答"这个会话是否领队"——档案可能刚把答案改掉。
    async fn refresh_cache(&self, session_id: &SessionId) {
        self.cache.forget_leader_identity(session_id);
        if let Err(error) = self
            .cache
            .refresh(&*self.ports.team_context, session_id)
            .await
        {
            agent_telemetry::event!(
                Warn,
                "the team context cache could not be refreshed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id = %session_id,
                code = error.code(),
                "the team context cache could not be refreshed"
            );
        }
    }

    /// 名册里仍然活跃的成员名。
    fn active_member_names(&self, manifest: &TeamManifest) -> Vec<String> {
        manifest
            .members
            .iter()
            .filter(|member| self.member_is_active(member))
            .map(|member| member.name.clone())
            .collect()
    }

    /// 一个成员是否仍然活跃：名册状态不是 `Idle`，或运行时对外状态不是 `Idle`。
    ///
    /// 运行时明确回答"实例不在"（[`AgentError::NotFound`] / [`AgentError::Disposed`]）不算活跃：进程
    /// 重启后成员实例本就不在，解散不该被这个事实挡住。其余读失败按活跃处理（fail closed），并记一条
    /// 只带稳定错误码的 WARN：读不出来时不做破坏性动作。
    fn member_is_active(&self, member: &Member) -> bool {
        if member.status != MemberStatus::Idle {
            return true;
        }
        let session = SessionId::from(member.member_agent_id.as_str());
        match self.ports.runtime.api.status(&session) {
            Ok(snapshot) => snapshot.agent_state.status != VisibilityStatus::Idle,
            Err(AgentError::NotFound | AgentError::Disposed) => false,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "a member status could not be read while disbanding a team",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    member_name = %member.name,
                    code = error.code(),
                    "a member status could not be read while disbanding a team"
                );
                true
            }
        }
    }

    /// 把成员行追加进名册：读 → 改 → 带 revision 写 → 重读确认，最多 [`ROSTER_ATTEMPTS`] 次。
    ///
    /// 需要循环的原因见 [`TeamArchive::save`](archive::TeamArchive::save)：版本冲突时它按磁盘优先合并
    /// 并照样返回 `Ok`，调用方新增的成员会被静默丢弃。重名在每一轮都重新查一次——并发写者可能刚好
    /// 在两次读之间加入同名成员。
    async fn append_member(&self, team_name: &str, member: Member) -> Result<(), AgentTeamError> {
        for _ in 0..ROSTER_ATTEMPTS {
            let manifest = self.ports.archive.load(team_name).await?;
            let revision = manifest.revision;
            let mut next = manifest;
            if next
                .members
                .iter()
                .any(|existing| existing.name == member.name)
            {
                return Err(AgentTeamError::MemberExists {
                    member_name: member.name.clone(),
                });
            }
            next.members.push(member.clone());
            self.ports.archive.save(next, revision).await?;
            let stored = self.ports.archive.load(team_name).await?;
            if stored
                .members
                .iter()
                .any(|existing| existing.member_id == member.member_id)
            {
                return Ok(());
            }
        }
        Err(roster_concurrent())
    }
}

/// 一次团队调用绑定的调用方身份：会话与代理标识。
///
/// 绑定形态把它固定下来，供 `create_team` 与 `create_member` 使用；无绑定形态按请求里的身份字段临时
/// 造一份同样的值。它只在协调器内部流动，因此不是公共契约的一部分。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CallerIdentity {
    /// 调用方会话；建队时是 leader 会话，派生时是父会话。
    session_id: SessionId,
    /// 调用方代理标识；建队时写进 `leader_id`，派生时作为成员实例的父代理。
    agent_id: AgentId,
}

impl CallerIdentity {
    /// 由契约层铸造的调用方上下文构造内部身份。
    ///
    /// 端口只接收 [`CallerContext`]（工具上下文或 REST 层铸造的可信身份），协调器内部一律用
    /// 这个更窄的形态：团队层的归属判断只需要会话与代理标识，`agent_type` 参与定义解析而
    /// 不属于团队事实。
    fn from_context(caller: &CallerContext) -> Self {
        Self {
            session_id: caller.session_id.clone(),
            agent_id: caller.agent_id.clone(),
        }
    }
}

impl AgentTeam for TeamCoordinator {
    /// 见 `TeamCoordinator::create_team_as`：身份取自请求。
    fn create_team<'a>(
        &'a self,
        request: CreateTeamRequest,
    ) -> BoxFuture<'a, Result<TeamInfo, AgentTeamError>> {
        Box::pin(async move {
            let caller = CallerIdentity {
                session_id: request.session_id.clone(),
                agent_id: request.leader_agent_id.clone(),
            };
            self.create_team_as(
                &caller,
                &request.name,
                request.description.as_deref(),
                request.teammate_mode,
                request.allowed_paths,
            )
            .await
        })
    }

    /// 见 `TeamCoordinator::disband_team_as`。
    fn disband_team<'a>(
        &'a self,
        team_name: &'a str,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(self.disband_team_as(team_name, session_id))
    }

    /// 见 `TeamCoordinator::create_member_as`：调用方取自 [`CreateMemberRequest::caller`]。
    fn create_member<'a>(
        &'a self,
        request: CreateMemberRequest,
    ) -> BoxFuture<'a, Result<MemberInfo, AgentTeamError>> {
        Box::pin(async move {
            let caller = CallerIdentity::from_context(&request.caller);
            self.create_member_as(request, &caller).await
        })
    }

    /// 见 `TeamCoordinator::send_message_as`：调用方取自 [`SendMessageRequest::caller`]。
    fn send_message<'a>(
        &'a self,
        request: SendMessageRequest,
    ) -> BoxFuture<'a, Result<SendMessageResult, AgentTeamError>> {
        Box::pin(async move {
            let caller = CallerIdentity::from_context(&request.caller);
            self.send_message_as(request, &caller).await
        })
    }

    /// 见 `TeamCoordinator::shutdown_member_as`：调用方取自 [`CallerContext`]。
    fn shutdown_member<'a>(
        &'a self,
        caller: &'a CallerContext,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move {
            let caller = CallerIdentity::from_context(caller);
            self.shutdown_member_as(&caller, team_name, member_name)
                .await
        })
    }

    /// 见 `TeamCoordinator::terminate_member_as`：调用方取自 [`CallerContext`]。
    fn terminate_member<'a>(
        &'a self,
        caller: &'a CallerContext,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move {
            let caller = CallerIdentity::from_context(caller);
            self.terminate_member_as(&caller, team_name, member_name)
                .await
        })
    }

    /// 见 `TeamCoordinator::list_teams_as`。
    fn list_teams<'a>(
        &'a self,
        session: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<TeamSummary>, AgentTeamError>> {
        Box::pin(self.list_teams_as(session))
    }

    /// 见 `TeamCoordinator::set_member_modes_as`：调用方取自 [`CallerContext`]。
    fn set_member_modes<'a>(
        &'a self,
        caller: &'a CallerContext,
        request: SetMemberModesRequest,
    ) -> BoxFuture<'a, Result<ModeChangeResult, AgentTeamError>> {
        Box::pin(async move {
            let caller = CallerIdentity::from_context(caller);
            self.set_member_modes_as(request, &caller).await
        })
    }

    /// 见 `TeamCoordinator::get_member_detail_as`。
    fn get_member_detail<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberDetail, AgentTeamError>> {
        Box::pin(self.get_member_detail_as(team_name, member_name))
    }

    /// 见 `TeamCoordinator::resolve_identity_as`。
    fn resolve_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentTeamError>> {
        Box::pin(self.resolve_identity_as(session_id))
    }

    /// 见 `TeamCoordinator::restore_team_context_as`。
    fn restore_team_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamInfo>, AgentTeamError>> {
        Box::pin(self.restore_team_context_as(session_id))
    }

    /// 见 `TeamCoordinator::cleanup_orphan_teams_as`。
    fn cleanup_orphan_teams<'a>(
        &'a self,
        current_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<String>, AgentTeamError>> {
        Box::pin(self.cleanup_orphan_teams_as(current_session))
    }

    /// 见 `TeamCoordinator::check_heartbeat_as`。
    fn check_heartbeat<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentTeamError>> {
        Box::pin(self.check_heartbeat_as(team_name))
    }
}

/// 绑定了调用方的团队端口视图。
///
/// 由 `TeamCoordinator::with_caller` 产生：它借用协调器，不复制端口、缓存或色板计数，因此只是一次
/// 薄包装。宿主在每次工具调用前绑定一次调用方，再在本次调用的调用栈里使用这个视图。
///
/// 绑定之后，需要调用方身份的三种操作以绑定身份为准（见 [`TeamCoordinator`] 的"调用方绑定"）：
/// `create_team` 的 leader、`create_member` 的调用方与 `send_message` 的归属校验。其余操作本来就按
/// 参数里的会话或成员名定位，绑定不改变它们的行为。
pub struct AgentTeamForCaller<'a> {
    /// 协调器；视图只借用它，不持有所有权。
    coordinator: &'a TeamCoordinator,
    /// 这次调用绑定的调用方。
    caller: CallerIdentity,
}

impl AgentTeam for AgentTeamForCaller<'_> {
    /// 见 `TeamCoordinator::create_team_as`：leader 身份取绑定调用方，请求里的身份字段被忽略。
    fn create_team<'a>(
        &'a self,
        request: CreateTeamRequest,
    ) -> BoxFuture<'a, Result<TeamInfo, AgentTeamError>> {
        Box::pin(async move {
            self.coordinator
                .create_team_as(
                    &self.caller,
                    &request.name,
                    request.description.as_deref(),
                    request.teammate_mode,
                    request.allowed_paths,
                )
                .await
        })
    }

    /// 见 `TeamCoordinator::disband_team_as`。
    fn disband_team<'a>(
        &'a self,
        team_name: &'a str,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(self.coordinator.disband_team_as(team_name, session_id))
    }

    /// 见 `TeamCoordinator::create_member_as`：调用方取绑定身份，请求里的 `caller` 被忽略。
    fn create_member<'a>(
        &'a self,
        request: CreateMemberRequest,
    ) -> BoxFuture<'a, Result<MemberInfo, AgentTeamError>> {
        Box::pin(self.coordinator.create_member_as(request, &self.caller))
    }

    /// 见 `TeamCoordinator::send_message_as`：归属校验用绑定调用方，请求里的 `caller` 被忽略。
    fn send_message<'a>(
        &'a self,
        request: SendMessageRequest,
    ) -> BoxFuture<'a, Result<SendMessageResult, AgentTeamError>> {
        Box::pin(self.coordinator.send_message_as(request, &self.caller))
    }

    /// 见 `TeamCoordinator::shutdown_member_as`：归属校验用绑定调用方，参数里的 `caller` 被忽略。
    fn shutdown_member<'a>(
        &'a self,
        _caller: &'a CallerContext,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(
            self.coordinator
                .shutdown_member_as(&self.caller, team_name, member_name),
        )
    }

    /// 见 `TeamCoordinator::terminate_member_as`：归属校验用绑定调用方，参数里的 `caller` 被忽略。
    fn terminate_member<'a>(
        &'a self,
        _caller: &'a CallerContext,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(
            self.coordinator
                .terminate_member_as(&self.caller, team_name, member_name),
        )
    }

    /// 见 `TeamCoordinator::list_teams_as`。
    fn list_teams<'a>(
        &'a self,
        session: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<TeamSummary>, AgentTeamError>> {
        Box::pin(self.coordinator.list_teams_as(session))
    }

    /// 见 `TeamCoordinator::set_member_modes_as`：归属校验用绑定调用方，参数里的 `caller` 被忽略。
    fn set_member_modes<'a>(
        &'a self,
        _caller: &'a CallerContext,
        request: SetMemberModesRequest,
    ) -> BoxFuture<'a, Result<ModeChangeResult, AgentTeamError>> {
        Box::pin(self.coordinator.set_member_modes_as(request, &self.caller))
    }

    /// 见 `TeamCoordinator::get_member_detail_as`。
    fn get_member_detail<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberDetail, AgentTeamError>> {
        Box::pin(
            self.coordinator
                .get_member_detail_as(team_name, member_name),
        )
    }

    /// 见 `TeamCoordinator::resolve_identity_as`。
    fn resolve_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentTeamError>> {
        Box::pin(self.coordinator.resolve_identity_as(session_id))
    }

    /// 见 `TeamCoordinator::restore_team_context_as`。
    fn restore_team_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamInfo>, AgentTeamError>> {
        Box::pin(self.coordinator.restore_team_context_as(session_id))
    }

    /// 见 `TeamCoordinator::cleanup_orphan_teams_as`。
    fn cleanup_orphan_teams<'a>(
        &'a self,
        current_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<String>, AgentTeamError>> {
        Box::pin(self.coordinator.cleanup_orphan_teams_as(current_session))
    }

    /// 见 `TeamCoordinator::check_heartbeat_as`。
    fn check_heartbeat<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentTeamError>> {
        Box::pin(self.coordinator.check_heartbeat_as(team_name))
    }
}

/// 把一份档案投影成对外团队视图；`member_count` 不含 leader（leader 不在名册里）。
fn team_info(manifest: &TeamManifest) -> TeamInfo {
    TeamInfo {
        team_id: manifest.team_id.clone(),
        name: manifest.name.clone(),
        description: manifest.description.clone(),
        leader_agent_id: manifest.leader_id.clone(),
        // 旧档案可能没有 leader 会话：空标识表示"档案没有记录"，调用方按空值处理。
        leader_session_id: manifest.leader_session.clone().unwrap_or_default(),
        member_count: u32::try_from(manifest.members.len()).unwrap_or(u32::MAX),
        revision: manifest.revision,
        created_at: manifest.created_at,
    }
}

/// 把一份档案投影成列表摘要：只统计成员，leader 不在名册里。
fn summarize(manifest: &TeamManifest) -> TeamSummary {
    let running = manifest
        .members
        .iter()
        .filter(|member| member.status == MemberStatus::Running)
        .count();
    let idle = manifest
        .members
        .iter()
        .filter(|member| member.status == MemberStatus::Idle)
        .count();
    TeamSummary {
        name: manifest.name.clone(),
        member_count: u32::try_from(manifest.members.len()).unwrap_or(u32::MAX),
        running_count: u32::try_from(running).unwrap_or(u32::MAX),
        idle_count: u32::try_from(idle).unwrap_or(u32::MAX),
    }
}

/// 运行时对外状态与档案状态的合并：空闲以运行时为准，其余按档案区分"运行中"与"已请求关闭"。
fn observed_status(runtime: VisibilityStatus, archived: MemberStatus) -> MemberStatus {
    match runtime {
        VisibilityStatus::Idle => MemberStatus::Idle,
        VisibilityStatus::Busy | VisibilityStatus::RequiresAction => match archived {
            MemberStatus::ShutdownRequested => MemberStatus::ShutdownRequested,
            MemberStatus::Running | MemberStatus::Idle => MemberStatus::Running,
        },
    }
}

/// 校验一个团队名能否作为单段路径名；不合法时返回固定错误。
///
/// 团队名会拼进团队目录、档案路径与邮箱目录，而路径层在发布构建里不拒绝 `..` 与分隔符（只有
/// [`TeamPaths::remove_team_dir`](types::TeamPaths::remove_team_dir) 例外），因此**每一个**接收
/// 团队名的入口都要先过这一道。契约没有入参错误变体，所以这里用
/// `Internal { detail: "invalid team name" }`；固定说明与建队路径完全一致，调用方与用例可以按码
/// 断言。
///
/// 校验发生在**任何磁盘动作之前**：不合法的名字既不会建出目录，也不会写出邮箱分片。
pub(crate) fn validate_team_name(name: &str) -> Result<(), AgentTeamError> {
    if is_single_segment(name) {
        return Ok(());
    }
    Err(AgentTeamError::Internal {
        detail: INVALID_TEAM_NAME.to_owned(),
    })
}

/// 非 leader 解散团队的固定错误。
fn not_leader() -> AgentTeamError {
    AgentTeamError::Internal {
        detail: NOT_LEADER.to_owned(),
    }
}

/// 团队收尾时"实例已经不在"的两类运行时错误。
///
/// 会话销毁可能先于团队收尾释放实例：本插件与 `agent-runtime` 都订阅 `SessionClosedEvent`，
/// 监听器顺序没有约定。`abort`/`dispose` 报 `NotFound`/`Disposed` 因此是正常形状，不是故障；
/// 只对其它失败记 WARN（见 [`TeamCoordinator::reclaim_session_teams_as`]）。
fn expected_teardown_failure(error: &AgentTeamError) -> bool {
    matches!(
        error,
        AgentTeamError::Runtime { detail }
            if detail.as_str() == AgentError::NotFound.code()
                || detail.as_str() == AgentError::Disposed.code()
    )
}

/// 名册三次都没被确认时的固定错误。
fn roster_concurrent() -> AgentTeamError {
    AgentTeamError::Internal {
        detail: ROSTER_CONCURRENT.to_owned(),
    }
}

/// 成员不在册的固定错误：两个字段直接来自调用参数。
fn member_not_found(team_name: &str, member_name: &str) -> AgentTeamError {
    AgentTeamError::MemberNotFound {
        team_name: team_name.to_owned(),
        member_name: member_name.to_owned(),
    }
}

/// 调用方不属于这支团队时的固定错误（投递的归属校验）。
fn not_a_member() -> AgentTeamError {
    AgentTeamError::Internal {
        detail: NOT_A_MEMBER.to_owned(),
    }
}

/// 调用方不是本团队 leader 时的固定错误（关闭、终止与改档位的归属校验）。
fn not_team_leader() -> AgentTeamError {
    AgentTeamError::Internal {
        detail: NOT_TEAM_LEADER.to_owned(),
    }
}

/// 成员级变更的归属校验：调用方必须是档案记录的 leader 会话。
///
/// 判据只有 `leader_session` 一条：成员身份（归属指针）不足以做生命周期与授权变更，成员之间
/// 互相关闭或互相提权会绕过 leader，因此这里不放行成员。旧档案缺 `leader_session` 时任何
/// 调用方都不算 leader（fail closed）。
fn ensure_leader(manifest: &TeamManifest, caller: &CallerIdentity) -> Result<(), AgentTeamError> {
    if manifest.leader_session.as_ref() == Some(&caller.session_id) {
        Ok(())
    } else {
        Err(not_team_leader())
    }
}

/// 把整目录删除失败压成路径无关的档案错误。
///
/// `std::io::Error` 的 `Display` 在部分平台会带上路径，因此只保留 `io::ErrorKind` 的调试名。
fn directory_error(error: std::io::Error) -> AgentTeamError {
    AgentTeamError::Archive {
        detail: format!(
            "the team directory could not be removed: {:?}",
            error.kind()
        ),
    }
}
