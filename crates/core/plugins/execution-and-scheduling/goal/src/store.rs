//! goal 的持久化：目标与待替换记录保存在会话元数据里。
//!
//! 目标保存在键 `("goal", "thread_goal")` 上，待替换记录保存在键
//! `("goal", "pending_goal_replacement")` 上（设计 5.5 节）。键的第一个组成部分是写入方
//! 插件名。
//!
//! 元数据接口没有“仅当值未变时写入”的能力，所以 [`GoalStore::save`] 在写入之后重读一次，
//! 确认读到的就是刚写入的版本；不是的话说明期间有别的写入方覆盖了这一项，本次变更没有生效
//! （设计 5.4.2 节）。

use std::sync::Arc;

use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, MetaError, SetSessionMetaParams,
};
use context_management_contracts::transcript::transcript::GoalCheckpointPolicy;

use crate::goal::state::Goal;

/// 写入方插件名，也是元数据键的第一个组成部分。
pub const META_PLUGIN: &str = "goal";

/// 目标所在字段的字段名。
pub const GOAL_META_NAME: &str = "thread_goal";

/// 待替换记录所在字段的字段名。
pub const PENDING_META_NAME: &str = "pending_goal_replacement";

/// 待确认的目标替换：用户提交了一个文本不同的新目标，尚未确认替换。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingReplacement {
    /// 这个记录要替换的那个目标的标识。当前目标不是它时，记录不再适用。
    pub existing_goal_id: String,
    /// 新的目标文本。
    pub objective: String,
    /// token 预算。
    pub token_budget: Option<u64>,
    /// 是否在阶段边界暂停。
    pub checkpoint_policy: Option<GoalCheckpointPolicy>,
}

// 契约里的 `GoalCheckpointPolicy` 没有相等比较（原因见 `state.rs` 上的说明），这里按字段比较。

impl PartialEq for PendingReplacement {
    fn eq(&self, other: &Self) -> bool {
        self.existing_goal_id == other.existing_goal_id
            && self.objective == other.objective
            && self.token_budget == other.token_budget
            && same_policy(
                self.checkpoint_policy.as_ref(),
                other.checkpoint_policy.as_ref(),
            )
    }
}

impl Eq for PendingReplacement {}

/// 两个检查点策略是否相同：都为空，或两个字段都相等。
pub(crate) fn same_policy(
    left: Option<&GoalCheckpointPolicy>,
    right: Option<&GoalCheckpointPolicy>,
) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.stage_boundary_pause == right.stage_boundary_pause && left.source == right.source
        }
        _ => false,
    }
}

/// 读写会话元数据时的错误。
///
/// 不带元数据接口的原始错误信息：它可能含本机路径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// 变更前置 hook 拦截了这次写入。
    Rejected,
    /// 事实事件写入失败，或者读取时投影不可读且无法重建。
    Persist,
    /// 会话已关闭或正在关闭，不再接受写入。
    NotActive,
    /// 写入之后重读，读到的不是刚写入的版本：期间被别的写入方覆盖，本次变更没有生效。
    Overwritten,
    /// 存储的值无法解析成目标或待替换记录。
    Unreadable,
}

/// goal 的持久化层：在会话元数据上读写目标与待替换记录。
pub struct GoalStore {
    meta: Arc<SessionMetaService>,
}

impl GoalStore {
    /// 用会话元数据服务构造。
    pub fn new(meta: Arc<SessionMetaService>) -> Self {
        Self { meta }
    }

    /// 读出会话的当前目标；没有目标时返回 `None`。
    pub async fn load(&self, session: &SessionId) -> Result<Option<Goal>, StoreError> {
        self.read(session, GOAL_META_NAME).await
    }

    /// 读出会话的待替换记录；没有记录时返回 `None`。
    pub async fn load_pending(
        &self,
        session: &SessionId,
    ) -> Result<Option<PendingReplacement>, StoreError> {
        self.read(session, PENDING_META_NAME).await
    }

    /// 写入目标，然后重读确认。
    ///
    /// 重读到的 `revision` 与刚写入的不相等时返回 [`StoreError::Overwritten`]，调用方应当按
    /// “本次变更没有生效”处理。
    pub async fn save(&self, session: &SessionId, goal: &Goal) -> Result<(), StoreError> {
        let written = goal.revision;
        self.write(session, GOAL_META_NAME, goal).await?;
        match self.load(session).await {
            // 别的写入方覆盖成了一个无法解析的值：同样不是刚写入的版本。
            Err(StoreError::Unreadable) => Err(StoreError::Overwritten),
            Ok(Some(stored)) if stored.revision == written => Ok(()),
            Ok(_) => Err(StoreError::Overwritten),
            Err(error) => Err(error),
        }
    }

    /// 写入待替换记录。记录会覆盖之前的记录。
    pub async fn save_pending(
        &self,
        session: &SessionId,
        pending: &PendingReplacement,
    ) -> Result<(), StoreError> {
        self.write(session, PENDING_META_NAME, pending).await
    }

    /// 只删除待替换记录；目标保持不变。记录不存在时同样成功。
    pub async fn clear_pending(&self, session: &SessionId) -> Result<(), StoreError> {
        self.delete(session, PENDING_META_NAME).await
    }

    /// 删除目标与待替换记录两个键。
    ///
    /// 键不存在时同样成功。会话关闭后不再接受删除，返回 [`StoreError::NotActive`]。
    pub async fn clear(&self, session: &SessionId) -> Result<(), StoreError> {
        for name in [GOAL_META_NAME, PENDING_META_NAME] {
            self.delete(session, name).await?;
        }
        Ok(())
    }

    /// 删除一个键。
    async fn delete(&self, session: &SessionId, name: &str) -> Result<(), StoreError> {
        self.meta
            .api
            .delete_session_meta_key(delete_params(session, name))
            .await
            .map_err(store_error)?;
        Ok(())
    }

    /// 读一个键上的值并解析；键不存在或值为空时返回 `None`，无法解析时返回 `Unreadable`。
    async fn read<T: serde::de::DeserializeOwned>(
        &self,
        session: &SessionId,
        name: &str,
    ) -> Result<Option<T>, StoreError> {
        let value = self
            .meta
            .api
            .get_session_meta(session, META_PLUGIN, name)
            .await
            .map_err(store_error)?;
        match value {
            // 键不存在，或者值是 JSON 的 `null`：都当作没有记录。
            None | Some(serde_json::Value::Null) => Ok(None),
            // 值能读到但解析不成目标或待替换记录。
            Some(value) => serde_json::from_value(value)
                .map(Some)
                .map_err(|_| StoreError::Unreadable),
        }
    }

    /// 把一个值写到键上。
    async fn write<T: serde::Serialize>(
        &self,
        session: &SessionId,
        name: &str,
        value: &T,
    ) -> Result<(), StoreError> {
        let value = serde_json::to_value(value).map_err(|_| StoreError::Persist)?;
        self.meta
            .api
            .set_session_meta(SetSessionMetaParams {
                session_id: session.clone(),
                plugin_name: META_PLUGIN.to_owned(),
                name: name.to_owned(),
                value,
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .map_err(store_error)?;
        Ok(())
    }
}

fn delete_params(session: &SessionId, name: &str) -> DeleteSessionMetaParams {
    DeleteSessionMetaParams {
        session_id: session.clone(),
        plugin_name: META_PLUGIN.to_owned(),
        name: name.to_owned(),
        operation_id: None,
        expected_revision: None,
        expected_metadata_projection_revision: None,
    }
}

/// 把元数据接口的错误映射为存储错误。
///
/// `Stale` 只在调用方给了预期修订时才会出现，本模块不给，因此与 `Persist` 同样处理。
fn store_error(error: MetaError) -> StoreError {
    match error {
        MetaError::Rejected { .. } => StoreError::Rejected,
        MetaError::Persist { .. } => StoreError::Persist,
        MetaError::Stale { .. } => StoreError::Persist,
        MetaError::NotActive { .. } => StoreError::NotActive,
    }
}
