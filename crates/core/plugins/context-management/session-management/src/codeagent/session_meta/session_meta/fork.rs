//! 分叉会话的元数据继承：`session/created` 带分叉标记时，把来源会话的元数据补进新会话。
//!
//! 只补新会话**缺失**的键——它已有的键（转录复制带来的事实、分叉请求的自定义标题、更早的初值
//! hook 写入）一律保留。每个键走普通写入管线（pre hook → `MetadataChanged` 事实 → post →
//! `session/updated`），因此继承值与手写值同构：重启后由新会话自己的转录重建，不依赖来源会话
//! 继续存在。
//!
//! 不落盘的分叉（`created` 带 `disablePersistence`）没有转录，也就没有元数据事实，直接跳过。
//! 来源快照不可读、目标写入失败都不阻塞创建：记日志后由调用方照常发布 `session-meta/create`。

use std::collections::BTreeMap;

use serde_json::Value;

use super::*;
use crate::codeagent::session::fork_origin::{self, ForkOrigin};

impl SessionMeta {
    /// 分叉会话继承来源会话的元数据；规则见模块文档。
    pub(super) async fn inherit_fork(
        &self,
        target: &SessionId,
        origin: &ForkOrigin,
        params: &BTreeMap<String, Value>,
    ) {
        let source_session_id = origin.source_session_id.as_str();
        if fork_origin::is_persistence_disabled(params) {
            agent_telemetry::event!(
                Debug,
                "session_meta_fork_inherit_skipped_without_transcript",
                session_id = target.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = target.as_str(),
                source_session_id,
                "session_meta_fork_inherit_skipped_without_transcript"
            );
            return;
        }
        let Ok(source) = self.snapshot(&origin.source_session_id).await else {
            agent_telemetry::event!(
                Warn,
                "session_meta_fork_source_unreadable",
                session_id = target.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = target.as_str(),
                source_session_id,
                "session_meta_fork_source_unreadable"
            );
            return;
        };
        let Ok(present) = self.snapshot(target).await else {
            agent_telemetry::event!(
                Warn,
                "session_meta_fork_target_unreadable",
                session_id = target.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = target.as_str(),
                source_session_id,
                "session_meta_fork_target_unreadable"
            );
            return;
        };
        let mut inherited = 0_usize;
        for (key, value) in source {
            if self.has_key(target, &key, &present) {
                continue;
            }
            match self.set(inherit_params(target, key, value)).await {
                Ok(_) => inherited += 1_usize,
                // pre hook 按策略放行了这个键之外的其余键：被拒的键不进入新会话。
                Err(MetaError::Rejected { name, .. }) => {
                    agent_telemetry::event!(
                        Debug,
                        "session_meta_fork_key_rejected",
                        session_id = target.as_str(),
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = target.as_str(),
                        key = %name,
                        "session_meta_fork_key_rejected"
                    );
                }
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "session_meta_fork_inherit_stopped",
                        session_id = target.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = target.as_str(),
                        source_session_id,
                        inherited,
                        error.type = error_kind(&error),
                        "session_meta_fork_inherit_stopped"
                    );
                    return;
                }
            }
        }
        if inherited > 0 {
            agent_telemetry::event!(
                Debug,
                "session_meta_fork_metadata_inherited",
                session_id = target.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = target.as_str(),
                source_session_id,
                count = inherited,
                "session_meta_fork_metadata_inherited"
            );
        }
    }

    /// 新会话当前是否已有这个键：优先看内存投影，投影未就绪时退回到刚读到的快照。
    ///
    /// 读快照与逐键写入之间，别的写入方（例如分叉请求的自定义标题）可能已经补上同一个键；
    /// 写入前再查一次内存投影，继承就不会把它覆盖回来源会话的值。
    fn has_key(&self, target: &SessionId, key: &MetaKey, present: &MetaSnapshot) -> bool {
        self.cached_entry(target)
            .filter(|entry| entry.ready)
            .is_some_and(|entry| entry.values.contains_key(key))
            || present.contains_key(key)
    }
}

fn inherit_params(target: &SessionId, key: MetaKey, value: MetaValue) -> SetSessionMetaParams {
    SetSessionMetaParams {
        session_id: target.clone(),
        plugin_name: key.0,
        name: key.1,
        value,
        operation_id: None,
        expected_revision: None,
        expected_metadata_projection_revision: None,
    }
}

/// 日志用的错误分类；正文不带入原因字符串。
fn error_kind(error: &MetaError) -> &'static str {
    match error {
        MetaError::Rejected { .. } => "rejected",
        MetaError::Persist { .. } => "persist",
        MetaError::Stale { .. } => "stale",
        MetaError::NotActive { .. } => "not_active",
    }
}
