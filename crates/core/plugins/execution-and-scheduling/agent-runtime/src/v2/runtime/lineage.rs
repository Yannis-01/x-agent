//! 解析实例的继承位置：父会话、根会话与根代理标识。
//!
//! 两条来源，按代价从低到高：
//!
//! 1. **在册父实例**：同一进程里通常先有父实例再有子实例，父实例的身份已经装配好，直接复用即可，
//!    不需要任何查询。
//! 2. **会话树**：父实例不在本代次注册表里（重启恢复、跨进程派发）时，按会话的 `parent_id`
//!    上溯到根。子代理会话在创建时就记录了父会话（`CreateSessionParams.parent_session_id`），
//!    会话树因此是这条事实的持久化来源。
//!
//! 根实例（没有父代理）根本不需要解析：它自己就是根，本模块不会为它发起任何查询。
//!
//! 上溯在两种情况下停止：会话没有父（根会话），或父关系类型不是 [`ParentType::Parent`]
//! （`fork_session` 派生出来的 `ForkRoot` 是用户可见的主会话，它自己是根）。

use super::*;
use context_management_contracts::session::{ParentType, service::SessionService};

/// 上溯的最大层数：父子链是有限深度的，这个上限只用来兜住异常数据造成的环。
const MAX_LINEAGE_DEPTH: usize = 32;

/// 由在册父实例的身份推导继承位置。
///
/// 父实例已知时这是最省的一条路径：父会话就是它自己的会话，根也从它的身份里继承。`None` 表示
/// 父实例不在本代次注册表里，调用方应当改用 [`tree_lineage`]。
pub(super) fn parent_lineage(parent: &AgentIdentity) -> InstanceLineage {
    InstanceLineage {
        parent_session_id: Some(parent.session_id.clone()),
        main_session_id: Some(parent.main_session_id.clone()),
        main_agent_id: Some(parent.main_agent_id.clone()),
    }
}

/// 按会话树回溯继承位置；只对子实例调用。
///
/// 会话服务缺席、查不到会话或读取失败时返回缺省值（该实例自己就是根）：继承位置只影响跨插件
/// 归属，不该让实例创建失败。根代理标识取根会话标识——所有受理入口都让根代理的 `agent_id`
/// 等于它的会话标识。
pub(super) async fn tree_lineage(
    ctx: &PluginRunContext,
    session_id: &SessionId,
) -> InstanceLineage {
    let Ok(service) = ctx.get::<SessionService>() else {
        return InstanceLineage::default();
    };
    let mut root = session_id.clone();
    let mut parent_session_id: Option<SessionId> = None;
    for _ in 0..MAX_LINEAGE_DEPTH {
        let current = root.clone();
        let parent = service
            .call_async(|service, _| async move {
                let response = service.api.get_session(&current).await.ok()?;
                (response.info.parent_type == Some(ParentType::Parent))
                    .then_some(response.info.parent_id)
                    .flatten()
            })
            .await
            .unwrap_or_default();
        let Some(parent) = parent else {
            break;
        };
        if parent_session_id.is_none() {
            parent_session_id = Some(parent.clone());
        }
        root = parent;
    }
    let main_session_id = (root != *session_id).then_some(root.clone());
    InstanceLineage {
        parent_session_id,
        // 根代理的标识等于根会话的标识；子代理没有别的来源可以问。
        main_agent_id: main_session_id
            .as_ref()
            .map(|root| core_contracts::AgentId::new(root.as_str().to_owned())),
        main_session_id,
    }
}
