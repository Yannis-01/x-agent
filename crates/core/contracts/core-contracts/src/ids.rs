//! 标识类型和跨模块取消标记。

use tokio::sync::watch;

macro_rules! id_type {
    ($name:ident) => {
        // ID 保持不透明，避免调用方误把不同资源类型混用。
        #[derive(
            Clone,
            Debug,
            Default,
            Eq,
            Hash,
            Ord,
            PartialEq,
            PartialOrd,
            serde::Serialize,
            serde::Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self::new(value)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self::new(value)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

pub(crate) use id_type;

id_type!(RequestId);
id_type!(IdempotencyKey);
id_type!(TraceId);
id_type!(SubjectId);
id_type!(WorkspaceId);
id_type!(SessionId);
id_type!(TurnId);
id_type!(PluginId);
id_type!(PluginVersion);
id_type!(EventId);
id_type!(Cursor);
id_type!(ApprovalId);
id_type!(SnapshotId);
id_type!(CheckpointId);
id_type!(AgentId);
id_type!(ToolCallId);

/// 可在任务间克隆的取消信号；订阅方稍后开始等待也能观察到已发出的取消。
#[derive(Clone, Debug)]
pub struct CancellationToken(watch::Sender<bool>);

impl Default for CancellationToken {
    fn default() -> Self {
        Self(watch::channel(false).0)
    }
}

impl CancellationToken {
    /// 创建可克隆到子操作中的取消标记。
    pub fn new() -> Self {
        Self::default()
    }
    /// 通知所有订阅者退出，重复取消保持同一状态。
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }
    /// 读取当前取消状态，供进入外部操作前快速检查。
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }
    /// 等待信号变为已取消；如果此前已取消，立即返回。
    pub async fn cancelled(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}
