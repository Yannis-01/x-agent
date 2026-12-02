//! Shared tool names and diagnostic types required by access policies.
//!
//! Registration and execution contracts are delivered with the Runtime.

use crate::ToolAccessError;
use std::fmt;

/// Stable, normalized name used by registration, model schemas and calls.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ToolName(String);

impl ToolName {
    pub const MAX_LEN: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, ToolRuntimeError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > Self::MAX_LEN
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "tool name must be 1..=128 ASCII letters, digits, '_', '-' or '.'".into(),
            });
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ToolRuntimeError {
    #[error(transparent)]
    Access(#[from] ToolAccessError),
    #[error("invalid tool definition: {detail}")]
    InvalidDefinition { detail: String },
    #[error("tool {name} is already registered")]
    Duplicate { name: ToolName },
    #[error("tool {name} is not registered")]
    NotFound { name: ToolName },
    #[error("tool {name} is not visible to this caller")]
    NotVisible { name: ToolName },
    #[error("invalid arguments for tool {name}: {detail}")]
    InvalidInput { name: ToolName, detail: String },
    #[error("tool call was cancelled")]
    Cancelled,
    #[error("tool call exceeded its deadline")]
    Timeout,
    #[error("tool execution failed: {detail}")]
    Execution { detail: String },
    #[error("tool runtime is unavailable")]
    Unavailable,
    #[error("prepared tool call does not belong to this runtime")]
    InvalidPreparation,
    #[error("tool {name} registration changed before dispatch")]
    StaleRegistration { name: ToolName },
    #[error("waiting for this tool call would wait on itself")]
    RecursiveWait,
}
