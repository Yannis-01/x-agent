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
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }
    /// Waits for cancellation, including cancellation before this call.
    pub async fn cancelled(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}
