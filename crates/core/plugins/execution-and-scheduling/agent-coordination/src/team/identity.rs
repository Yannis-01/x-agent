//! 身份层：由会话反查团队成员身份，并写入/删除归属指针。
//!
//! 身份不是"优先级链"，而是**两处事实的组合**（设计 §3.1.6.1-5、§3.1.6.3-5.2）：
//!
//! 1. **session-meta 指针**（`plugin_name = "codeagent.team"`、`name = "membership"`）：成员会话
//!    属于哪支团队、是哪个成员、什么角色。它随会话转录恢复、跨进程可读，因此是本层唯一的事实源
//!    ——[`IdentityResolver::resolve`] 只从它出发，不猜、不扫档案目录。
//! 2. **团队档案**（[`TeamArchive`]）：成员是否仍在册，以及成员的**代理标识**
//!    （[`Identity::member_agent_id`]），指针里没有这个字段。
//!
//! `AgentOptions.extras` 的四个键（`codeagent.team.name`/`.member`/`.color`/`.role`）是**冻结
//! 快照**，参与同一实例的选项比较，因此不是事实源，而是[交叉校验][`cross_check`]的对照物。
//!
//! # 反查失败一律"不伪造身份"
//!
//! 指针指向的团队不在磁盘上、档案损坏、成员不在册、团队标识已被新团队替代、leader 指针不是来自
//! 档案记录的 leader 会话、指针里的团队名不是单段路径名——这些情况都不返回一个"看起来像身份"
//! 的值，而是同一句固定说明（`membership points at an unknown team member`）的
//! [`AgentCoordinationError::Internal`]。理由：身份会决定私信类附件的注入与归属校验，凭指针猜
//! 一个身份比说"我不知道"更危险。
//!
//! 唯一的例外是档案层**读失败**（不是"不存在"）：那是可诊断的上游故障，如实按档案层给出的
//! 错误码上报，而不是压成"成员不存在"。
//!
//! # 团队名先校验，再碰档案
//!
//! 指针是外部可写的值（跨进程、跨恢复），而 `pointer.team_name` 会进入档案层的路径拼接。
//! [`TeamPaths`](super::types::TeamPaths) 只在路径构造函数里 `debug_assert!`，发布构建不会拒绝
//! 一个带 `..` 或分隔符的名字——那会让读档案逃出团队根目录。因此 [`IdentityResolver::resolve`]
//! 在调用档案层之前先用 `is_single_segment` 校验团队名（发布构建同样生效），不合法即按
//! "成员不可确证"拒绝。指针里只有团队名会进入路径，其余字段只用于与档案比较或原样回填。
//!
//! # 写入顺序（协调器必须遵守）
//!
//! 指针是"会话属于哪个成员"的**位置**，不是成员是否在册的**事实**。因此写入顺序必须是：
//!
//! 1. 先把成员行写进团队档案（leader 身份还要先有 `leader_session`）；
//! 2. 再 [`IdentityResolver::bind`] 写指针。
//!
//! 反过来（先写指针、后写档案）会让反查落在"指针在、成员不在册"的窗口里，按上面的规则得到固定
//! `Internal`——这是**有意的 fail closed**，不是 bug。同理，旧档案缺 `leader_session`
//! （`None`，见 [`TeamManifest::leader_session`] 的文档）时 leader 身份无法确证，也返回固定
//! `Internal`，而不是"没有身份"（`Ok(None)`）。
//!
//! # 交叉校验的策略归调用方
//!
//! [`cross_check`] 只回答"extras 与指针是否逐项相等"，**不做处置**：不一致时是拒绝注入、按
//! leader 处理还是报错，由调用方（附件处理器、归属校验）决定。本层文档只规定：不一致即
//! "身份不明"，调用方不得据此授予任何团队能力。
//!
//! # 错误文案
//!
//! session-meta 的失败按裁决 55 压成**固定句子**，不转发 `MetaError` 的原文：它带着上游插件名、
//! 字段名与自由文本，可能含本机路径，而错误对象会进入工具载荷与日志。日志同理——本层不额外记
//! 日志，失败已经由返回的错误对象表达（类别见错误码）。

use std::collections::BTreeMap;
use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::BoxFuture;
use agent_coordination_contracts::team::{Identity, MembershipPointer, TeamManifest, TeamRole};
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, SetSessionMetaParams,
};
use core_contracts::{AgentId, SessionId};
use serde_json::Value;

use super::archive::TeamArchive;
use super::types::is_single_segment;

/// 归属指针在 session-meta 里的写入方插件名。
pub(crate) const POINTER_PLUGIN: &str = "codeagent.team";
/// 归属指针在 session-meta 里的字段名。
pub(crate) const POINTER_NAME: &str = "membership";

/// `AgentOptions.extras` 里成员名的键。
const EXTRA_NAME: &str = "codeagent.team.name";
/// `AgentOptions.extras` 里成员标识的键。
const EXTRA_MEMBER: &str = "codeagent.team.member";
/// `AgentOptions.extras` 里识别色的键。
const EXTRA_COLOR: &str = "codeagent.team.color";
/// `AgentOptions.extras` 里角色的键。
const EXTRA_ROLE: &str = "codeagent.team.role";

/// 指针值解不开时的固定说明。
const POINTER_UNDECODABLE: &str = "the membership pointer could not be decoded";
/// 指针指向的团队或成员不可确证时的固定说明。
const POINTER_UNKNOWN_MEMBER: &str = "membership points at an unknown team member";
/// 指针读不出来时的固定说明（上游原文可能含本机路径）。
const POINTER_UNREADABLE: &str = "the membership pointer could not be read";
/// 指针写不进去时的固定说明（裁决 55）。
const POINTER_UNWRITABLE: &str = "the team membership pointer could not be written";
/// 指针删不掉时的固定说明。
const POINTER_UNREMOVABLE: &str = "the team membership pointer could not be removed";
/// 指针序不列化时的固定说明；正常不可能发生，兜底不留 `unwrap`。
const POINTER_UNSERIALISABLE: &str = "the team membership pointer could not be serialised";
/// 交叉校验时角色/颜色编码失败时的固定说明。
const EXTRAS_UNSERIALISABLE: &str = "the team identity could not be compared";

/// 身份解析端口：反查、写入与删除成员的归属指针。
///
/// 三个方法都返回 [`BoxFuture`]，因此实现可以放进 `Arc<dyn IdentityResolver>`。端口不缓存任何
/// 身份：指针与档案都可能被别的写者改掉，每次反查都读当前值。
pub trait IdentityResolver: Send + Sync {
    /// 由会话反查成员身份；没有 membership 指针时返回 `Ok(None)`。
    ///
    /// 指针是唯一入口：没有指针的会话（普通会话、继承型 fork）不是团队成员，即使档案里存在同名
    /// 成员也不算。指针指向的团队或成员不可确证时返回 [`AgentCoordinationError::Internal`] 与
    /// 固定说明，绝不返回一个凑出来的身份。
    ///
    /// 团队名在调用档案层**之前**按单段路径名校验（见模块文档）：它会被拼进档案路径，而路径层
    /// 在发布构建不拒绝 `..` 与分隔符。leader 指针的 `member_agent_id` 取档案的
    /// [`TeamManifest::leader_id`]（leader 代理标识），不是 leader 会话标识；两者不相等，
    /// 用例里的夹具也保持它们不同。
    ///
    /// # 错误
    ///
    /// - 指针读不出来：`Meta`（固定说明）。
    /// - 指针解不开：`Internal`（固定说明）。
    /// - 团队名不是单段路径名、团队不在、档案损坏、成员不在册、团队标识不符、leader 会话不符：
    ///   `Internal`（`membership points at an unknown team member`）。
    /// - 档案层读失败：原样上报档案层给出的 `Archive` 类错误。
    fn resolve<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>>;

    /// 写入 membership 指针（六键，见契约 [`MembershipPointer`]）。
    ///
    /// 写入要求会话仍活跃：已关闭的会话拿到 `MetaError::NotActive`，本层按固定说明报
    /// `Meta`——成员已经收场，再写指针没有意义，也不应重试。
    ///
    /// # 错误
    ///
    /// 上游拒绝、持久化失败、修订不符与会话不再活跃都落在 `Meta`（固定说明）；指针序列化失败
    /// （正常不可能发生）落在 `Internal`。
    fn bind<'a>(
        &'a self,
        session_id: &'a SessionId,
        pointer: MembershipPointer,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>>;

    /// 删除 membership 指针。
    ///
    /// 幂等：键本来就不存在时上游同样返回成败回执，本层一律 `Ok(())`——成员退出与解散团队都会
    /// 重复走到这里。
    ///
    /// # 错误
    ///
    /// 删除失败与会话不再活跃都落在 `Meta`（固定说明）。
    fn unbind<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>>;
}

/// 基于会话元数据与团队档案的身份层。
///
/// 两个上游各管一半事实（见模块文档）：指针给出"这个会话是谁"，档案给出"它还在不在册、代理标识
/// 是什么"。本层不写档案、不改 extras，也不缓存身份。
pub struct IdentityLayer {
    /// 会话元数据服务：归属指针的读写与删除都经它。
    meta: Arc<SessionMetaService>,
    /// 团队档案层：按指针里的团队名读档案，用来确证成员并取代理标识。
    archive: Arc<dyn TeamArchive>,
}

impl IdentityLayer {
    /// 用会话元数据服务与团队档案层构造身份层。
    pub fn new(meta: Arc<SessionMetaService>, archive: Arc<dyn TeamArchive>) -> Self {
        Self { meta, archive }
    }

    /// 读出归属指针；没有写过返回 `None`。
    ///
    /// 上游失败只回固定句子：`MetaError` 的原文可能含本机路径（见模块文档）。
    async fn read_pointer(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<MembershipPointer>, AgentCoordinationError> {
        let value = match self
            .meta
            .api
            .get_session_meta(session_id, POINTER_PLUGIN, POINTER_NAME)
            .await
        {
            Ok(value) => value,
            Err(_) => {
                return Err(AgentCoordinationError::Meta {
                    detail: POINTER_UNREADABLE.to_owned(),
                });
            }
        };
        let Some(value) = value else {
            return Ok(None);
        };
        serde_json::from_value::<MembershipPointer>(value)
            .map(Some)
            .map_err(|_| AgentCoordinationError::Internal {
                detail: POINTER_UNDECODABLE.to_owned(),
            })
    }

    /// 读出一支团队的档案；不可确证（不存在、损坏）时压成"成员不可确证"的固定说明。
    ///
    /// 其余读失败（权限、I/O、取消）如实上报：它们是可诊断的上游故障，不该被说成"成员不存在"。
    async fn load_manifest(&self, team_name: &str) -> Result<TeamManifest, AgentCoordinationError> {
        match self.archive.load(team_name).await {
            Ok(manifest) => Ok(manifest),
            Err(AgentCoordinationError::TeamNotFound { .. })
            | Err(AgentCoordinationError::ArchiveCorrupt { .. }) => Err(unknown_member()),
            Err(error) => Err(error),
        }
    }
}

impl IdentityResolver for IdentityLayer {
    /// 见 [`IdentityResolver::resolve`]：指针定位团队与成员，档案确证在册并给出代理标识。
    fn resolve<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>> {
        Box::pin(async move {
            let Some(pointer) = self.read_pointer(session_id).await? else {
                return Ok(None);
            };
            // 指针是外部可写的值，而团队名会拼进档案路径：先按单段名校验，再碰档案层。
            // 不合法与"团队不在"同一条固定说明，不额外泄漏指针内容。
            if !is_single_segment(&pointer.team_name) {
                return Err(unknown_member());
            }
            let manifest = self.load_manifest(&pointer.team_name).await?;
            // 同名团队可能已被解散后重建：团队标识不符说明指针描述的那支团队不在了。
            if manifest.team_id != pointer.team_id {
                return Err(unknown_member());
            }
            let member_agent_id = match pointer.role {
                TeamRole::Member => manifest
                    .members
                    .iter()
                    .find(|member| member.member_id == pointer.member_id)
                    .map(|member| member.member_agent_id.clone()),
                TeamRole::Leader => leader_agent_id(&manifest, session_id),
            };
            let Some(member_agent_id) = member_agent_id else {
                return Err(unknown_member());
            };
            // 身份字段取指针的冻结快照（extras 与它逐项可比），只有代理标识来自档案：
            // leader 取 `manifest.leader_id`（代理标识），成员取成员行的 `member_agent_id`。
            Ok(Some(Identity {
                team_id: pointer.team_id,
                team_name: pointer.team_name,
                member_id: pointer.member_id,
                member_name: pointer.member_name,
                color: pointer.color,
                role: pointer.role,
                member_agent_id,
            }))
        })
    }

    /// 见 [`IdentityResolver::bind`]：序列化六键指针，写到固定的 `(plugin, name)` 上。
    fn bind<'a>(
        &'a self,
        session_id: &'a SessionId,
        pointer: MembershipPointer,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            let value =
                serde_json::to_value(&pointer).map_err(|_| AgentCoordinationError::Internal {
                    detail: POINTER_UNSERIALISABLE.to_owned(),
                })?;
            self.meta
                .api
                .set_session_meta(SetSessionMetaParams {
                    session_id: session_id.clone(),
                    plugin_name: POINTER_PLUGIN.to_owned(),
                    name: POINTER_NAME.to_owned(),
                    value,
                    operation_id: None,
                    expected_revision: None,
                    expected_metadata_projection_revision: None,
                })
                .await
                .map(|_| ())
                .map_err(|_| AgentCoordinationError::Meta {
                    detail: POINTER_UNWRITABLE.to_owned(),
                })
        })
    }

    /// 见 [`IdentityResolver::unbind`]：删掉固定的 `(plugin, name)` 键。
    fn unbind<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            self.meta
                .api
                .delete_session_meta_key(DeleteSessionMetaParams {
                    session_id: session_id.clone(),
                    plugin_name: POINTER_PLUGIN.to_owned(),
                    name: POINTER_NAME.to_owned(),
                    operation_id: None,
                    expected_revision: None,
                    expected_metadata_projection_revision: None,
                })
                .await
                .map(|_| ())
                .map_err(|_| AgentCoordinationError::Meta {
                    detail: POINTER_UNREMOVABLE.to_owned(),
                })
        })
    }
}

/// 交叉校验 extras 与指针：四个键逐项相等才算同一个身份。
///
/// 只比较四个 extras 键（`codeagent.team.name`/`.member`/`.color`/`.role`），逐项与指针的
/// `member_name`/`member_id`/`color`/`role` 的 JSON 形式相等才算通过：
///
/// - **缺键即不一致**：没有颜色要在 extras 里显式写 `null`，"没写"不等于"没有颜色"。
/// - **不一致即身份不明**：这里只回答事实，**处置由调用方决定**（拒绝注入私信类附件、按 leader
///   处理还是报错，都不是本层的事）。
/// - **编码失败按内部错误报出**：角色与颜色都是契约里的 JSON 安全值，序列化失败只可能是编码
///   错误，因此返回固定的 `Internal` 而不是把一次"我不知道"伪装成"身份不一致"（`false`）。
///
/// 无副作用、无 IO：它拿两份内存值比对，调用方可以随意重试。
///
/// # 错误
///
/// 指针里的角色或颜色无法转成 JSON 时返回 [`AgentCoordinationError::Internal`]（固定说明
/// `the team identity could not be compared`）。
pub fn cross_check(
    pointer: &MembershipPointer,
    extras: &BTreeMap<String, Value>,
) -> Result<bool, AgentCoordinationError> {
    let expected = [
        (EXTRA_NAME, Value::String(pointer.member_name.clone())),
        (EXTRA_MEMBER, Value::String(pointer.member_id.clone())),
        (EXTRA_COLOR, to_value(&pointer.color)?),
        (EXTRA_ROLE, to_value(&pointer.role)?),
    ];
    Ok(expected
        .into_iter()
        .all(|(key, value)| extras.get(key) == Some(&value)))
}

/// leader 指针的代理标识：只有档案记录的 leader 会话本身才算 leader。
///
/// leader 不是档案的成员行，因此没有 `member_id` 可查；可核对的只有"这个会话是不是档案里记的
/// leader 会话"。返回的是 [`TeamManifest::leader_id`]（leader 的**代理标识**，即
/// [`Identity::member_agent_id`]），不是 leader 会话标识——两者是不同的值，用例夹具刻意让它们不
/// 相等。
///
/// 旧档案缺这条记录（`leader_session = None`）时按不可确证处理（fail closed）：不凭角色字段放行，
/// 也不退化成 `Ok(None)`。
fn leader_agent_id(manifest: &TeamManifest, session_id: &SessionId) -> Option<AgentId> {
    (manifest.leader_session.as_ref() == Some(session_id)).then(|| manifest.leader_id.clone())
}

/// 不可确证的固定错误：团队不在、成员不在册、团队标识不符、leader 会话不符、团队名不合法共用一句。
fn unknown_member() -> AgentCoordinationError {
    AgentCoordinationError::Internal {
        detail: POINTER_UNKNOWN_MEMBER.to_owned(),
    }
}

/// 把一个可序列化的值转成 JSON。
///
/// 只有契约里的角色与颜色会经过这里：单元枚举与 `Option<String>` 都是 JSON 安全的值，序列化失败
/// 属于编码错误而不是运行期输入问题，因此按固定的内部错误报出——绝不伪造一个 `null`，那会制造
/// 一次假的"身份不一致"。
fn to_value<T: serde::Serialize>(value: &T) -> Result<Value, AgentCoordinationError> {
    serde_json::to_value(value).map_err(|_| AgentCoordinationError::Internal {
        detail: EXTRAS_UNSERIALISABLE.to_owned(),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/team/identity/tests.rs"]
mod tests;
