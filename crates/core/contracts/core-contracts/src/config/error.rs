//! 配置解码、语义校验和更新失败的类型化错误。

use super::UpdatePolicy;
use std::fmt::Display;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{origin} 的 YAML 字段 {field} 无效：{detail}")]
    Yaml {
        origin: String,
        field: String,
        detail: String,
    },
    #[error("{origin} 的字段 {field} 无效：{reason}")]
    InvalidField {
        origin: String,
        field: &'static str,
        reason: &'static str,
    },
    #[error("{origin} 的字段 {field} 放宽了安全限制")]
    WeakerSecurity { origin: String, field: &'static str },
    #[error("{origin} 的插件字段 {field} 无效：{reason}")]
    InvalidPlugin {
        origin: String,
        field: String,
        reason: &'static str,
    },
    #[error("配置字段 {path} 要求 {required:?}，当前只允许 {allowed:?}")]
    UpdateRequires {
        path: String,
        required: UpdatePolicy,
        allowed: UpdatePolicy,
    },
    #[error("没有可回滚的配置快照")]
    NoPreviousSnapshot,
    #[error("配置快照版本耗尽")]
    RevisionExhausted,
    #[error("配置快照已变化，需要基于最新版本重新准备更新")]
    SnapshotChanged,
    #[error("配置编码失败：{0}")]
    Encoding(String),
}

impl ConfigError {
    #[doc(hidden)]
    pub fn yaml(origin: &str, field: impl Into<String>, error: serde_yaml::Error) -> Self {
        let field = field.into();
        // 解码错误可能包含输入的原始值。插件字段只返回位置，不把误填的密钥带进日志。
        let detail = if field == "plugins" || field.starts_with("plugins.") {
            error
                .location()
                .map_or("插件配置格式无效".into(), |location| {
                    format!(
                        "插件配置格式无效，行 {} 列 {}",
                        location.line(),
                        location.column()
                    )
                })
        } else {
            error.to_string()
        };
        Self::Yaml {
            origin: origin.into(),
            field,
            detail,
        }
    }

    #[doc(hidden)]
    pub fn invalid(origin: &str, field: &'static str, reason: &'static str) -> Self {
        Self::InvalidField {
            origin: origin.into(),
            field,
            reason,
        }
    }

    #[doc(hidden)]
    pub fn weaker(origin: &str, field: &'static str) -> Self {
        Self::WeakerSecurity {
            origin: origin.into(),
            field,
        }
    }

    #[doc(hidden)]
    pub fn plugin(origin: &str, field: String, reason: &'static str) -> Self {
        Self::InvalidPlugin {
            origin: origin.into(),
            field,
            reason,
        }
    }

    #[doc(hidden)]
    pub fn encode(error: impl Display) -> Self {
        Self::Encoding(error.to_string())
    }
}
