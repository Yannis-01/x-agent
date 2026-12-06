//! `session.update.pre` 的载荷与订阅方决策。

use crate::SessionId;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// 请求更新的一个字段；`name` 是对外 API 上的字段名。
#[derive(Clone, Debug)]
pub struct SessionUpdateField {
    pub name: String,
    pub value: Value,
}

/// 订阅方登记的实际生效值；各订阅方只登记自己处理的字段。
#[derive(Clone, Debug, Default)]
pub struct SessionUpdateApplied(Arc<Mutex<BTreeMap<String, Value>>>);

impl SessionUpdateApplied {
    /// 登记一个字段的实际生效值；同一字段被重复登记时以后写入的为准。
    pub fn record(&self, name: impl Into<String>, value: Value) {
        if let Ok(mut slot) = self.0.lock() {
            slot.insert(name.into(), value);
        }
    }

    /// 取出已登记的字段值。
    pub fn get(&self, name: &str) -> Option<Value> {
        self.0.lock().ok().and_then(|slot| slot.get(name).cloned())
    }

    /// 按字段名排序的全部已登记值。
    pub fn iter(&self) -> Vec<(String, Value)> {
        self.0
            .lock()
            .map(|slot| {
                slot.iter()
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// `session.update.pre` 通过 `waterfall` 发布时携带的请求。
#[derive(Clone, Debug)]
pub struct SessionUpdatePayload {
    /// 被更新的会话。
    pub session_id: SessionId,
    /// 请求所属的主体；与工具执行使用相同的作用域字段。
    pub subject: String,
    /// 请求所属的工作区。
    pub workspace: Option<String>,
    /// 会话模块不拥有、需要订阅方处理的字段。
    pub fields: Vec<SessionUpdateField>,
    /// 订阅方登记实际生效值的位置。
    pub applied: SessionUpdateApplied,
}

impl SessionUpdatePayload {
    /// 取出请求中某个字段的值。
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| &field.value)
    }
}

/// `session.update.pre` 的订阅方返回值。Allow 交给下一个订阅方，Reject 终止本次更新。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionUpdateDecision {
    Allow,
    Reject { reason: String },
}
