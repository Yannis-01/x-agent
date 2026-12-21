//! Workflow 能力在 Core 内的共享词汇：脚本来源档位、发现根与发现结果。
//!
//! 这些类型会被 Workflow 运行器、装配方与后续的模板列表共用，因此放在独立
//! 契约 crate 里，而不是插件内部模块。它们只描述"脚本从哪来"，不涉及执行。
//!
//! 覆盖优先级由 [`WorkflowSource`] 的声明顺序决定：数值越大越优先，后发现的
//! 同名脚本覆盖先发现的。

use std::path::PathBuf;

/// 脚本来源档位，按覆盖优先级从低到高声明。
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowSource {
    /// 运行时物化的内置模板；优先级最低，可被同名脚本覆盖。
    Bundled,
    /// 内置插件提供的 `workflows/` 组件。
    BuiltinPlugin,
    /// 本机插件提供的 `workflows/` 组件。
    LocalPlugin,
    /// 用户级安装插件提供的 `workflows/` 组件。
    UserPlugin,
    /// 项目级安装插件提供的 `workflows/` 组件。
    ProjectPlugin,
    /// 用户级工作流目录。
    User,
    /// 项目级工作流目录；优先级最高。
    Project,
}

impl WorkflowSource {
    /// 全部来源，从低到高排列；扫描方按这个顺序依次处理。
    pub const ALL: [Self; 7] = [
        Self::Bundled,
        Self::BuiltinPlugin,
        Self::LocalPlugin,
        Self::UserPlugin,
        Self::ProjectPlugin,
        Self::User,
        Self::Project,
    ];

    /// 对外事件与模板列表里使用的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::BuiltinPlugin => "builtin_plugin",
            Self::LocalPlugin => "local_plugin",
            Self::UserPlugin => "user_plugin",
            Self::ProjectPlugin => "project_plugin",
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

/// 一个发现根：某个来源档位对应的目录。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryRoot {
    /// 该目录的覆盖档位。
    pub source: WorkflowSource,
    /// 目录的绝对路径；不存在时视为"无该来源"。
    pub directory: PathBuf,
}

impl DiscoveryRoot {
    /// 用来源档位与目录构造一个发现根。
    pub fn new(source: WorkflowSource, directory: impl Into<PathBuf>) -> Self {
        Self {
            source,
            directory: directory.into(),
        }
    }
}

/// 脚本 `meta` 的共享快照。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScriptMeta {
    /// 工作流名称。
    pub name: String,
    /// 工作流描述。
    pub description: String,
    /// 阶段标题，按声明顺序。
    pub phases: Vec<String>,
}

/// 一份被发现并通过静态合同校验的脚本。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkflowScript {
    /// 脚本名称，取文件名去掉 `.js`，也是同名覆盖的键。
    pub name: String,
    /// 脚本的来源档位。
    pub source: WorkflowSource,
    /// 脚本文件的绝对或相对路径。
    pub path: PathBuf,
    /// 脚本 `meta` 的解析结果。
    pub meta: ScriptMeta,
}
