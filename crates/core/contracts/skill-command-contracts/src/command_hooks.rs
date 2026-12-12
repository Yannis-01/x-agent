//! 命令定义的钩子接入点。
//!
//! 命令目录在应用钩子之前，先把现有的全部命令交给 [`CommandDefinitionsHook`]，
//! 钩子返回修改后的清单。与重构前的 `command.definitions` 钩子相比，可以做的事情是：
//!
//! - **修改已有命令的描述**：返回的条目与现有命令同名，描述不同。
//! - **删除已有命令**：现有命令的名称没有出现在返回的清单里。磁盘上的命令文件
//!   提供的命令和插件携带的命令都可以删除，只在本次运行中生效，不删除文件。
//! - **新增命令**：返回的条目不与任何现有命令同名，并且带有正文。它与现有命令
//!   同名时不生效：现有的命令优先。
//!
//! 没有监听方时，清单与不接钩子时完全相同。钩子失败时保留原来的清单。
//!
//! 修改已有命令的名称没有单独的做法：从清单里去掉原来的条目，再新增一个正文
//! 相同的条目。重构前的实现同样不会用钩子给出的名称替换已有命令的名称。
//!
//! 解析钩子的配置、匹配条件和执行脚本属于 hook 模块。这里只定义挂点、挂点两侧
//! 传递的类型，以及把返回的清单解释成修改的规则（[`plan_command_edits`]）。

use cordis_rs::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// 交给钩子的一条命令，也是钩子返回的一条命令。
///
/// 字段的名称与重构前的钩子相同。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HookCommand {
    /// 命令的名称。开头可以带一个斜杠，按斜杠命令的写法给出时就是这样。
    pub name: String,
    /// 命令的描述。
    pub description: String,
    /// 命令的正文。交给钩子时是已有命令的正文；钩子新增的命令必须给出正文。
    #[serde(default)]
    pub prompt: String,
}

/// 发起钩子时交给它的信息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandDefinitionsArgs {
    /// 触发这次收集的会话。启动、重载和配置变化时没有对应的会话，为空。
    pub session_id: Option<String>,
    /// 命令所在的工作目录。
    pub cwd: PathBuf,
    /// 现有的全部命令，名称按字典顺序排列。其中不含钩子之前的修改。
    pub commands: Vec<HookCommand>,
}

/// 收集命令定义时的挂点，事件名是 `command/definitions`。
///
/// waterfall 的结果是钩子修改后的完整清单，由 [`plan_command_edits`] 解释成
/// 对现有命令的修改。没有监听方时，结果是交给钩子的那份清单。
pub struct CommandDefinitionsHook;

impl Event for CommandDefinitionsHook {
    const NAME: &'static str = "command/definitions";
    type Args = CommandDefinitionsArgs;
    type Output = Vec<HookCommand>;
}

/// 钩子返回的清单被解释成的修改，由命令目录在列出和查找命令时应用。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandEdits {
    /// 改了描述的命令：原名称到新的描述。
    pub descriptions: BTreeMap<String, String>,
    /// 被删除的命令的名称。
    pub removed: BTreeSet<String>,
    /// 新增的命令。
    pub added: Vec<HookCommand>,
}

impl CommandEdits {
    /// 是否没有任何修改。
    pub fn is_empty(&self) -> bool {
        self.descriptions.is_empty() && self.removed.is_empty() && self.added.is_empty()
    }
}

/// 把钩子给出的名称整理成命令的名称：去掉首尾的空白和一个开头的斜杠。
/// 整理后不是合法的命令名称时返回 `None`。
pub fn hook_command_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let trimmed = trimmed
        .strip_prefix('/')
        .filter(|rest| !rest.starts_with('/'))
        .unwrap_or(trimmed)
        .trim();
    if trimmed.is_empty() || codeagent_extension_assets::validate_command_name(trimmed).is_err() {
        return None;
    }
    Some(trimmed.to_owned())
}

/// 把钩子返回的清单解释成对现有命令的修改。
///
/// `current` 是交给钩子的清单，`returned` 是钩子返回的清单：
///
/// - 返回的条目与现有命令同名：修改这个命令的描述。同一个名称出现多次时以第一次
///   为准。
/// - 现有命令的名称没有出现在返回的清单里：删除这个命令。
/// - 返回的条目不与现有命令同名：新增一个命令，必须有正文。
///
/// 名称不合法的条目被忽略。`current` 里的名称是命令目录给出的，应当是合法的；
/// 其中不合法的名称原样保留在清单里，不参与匹配。
pub fn plan_command_edits(current: &[HookCommand], returned: &[HookCommand]) -> CommandEdits {
    let mut edits = CommandEdits::default();
    let mut seen = BTreeSet::new();
    for item in returned {
        let Some(name) = hook_command_name(&item.name) else {
            continue;
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        match current.iter().find(|command| command.name == name) {
            Some(existing) => {
                if item.description != existing.description {
                    edits
                        .descriptions
                        .insert(name, item.description.trim().to_owned());
                }
            }
            None => {
                if !item.prompt.trim().is_empty() {
                    edits.added.push(HookCommand {
                        name,
                        description: item.description.trim().to_owned(),
                        prompt: item.prompt.clone(),
                    });
                }
            }
        }
    }
    edits.removed.extend(
        current
            .iter()
            .filter(|command| {
                hook_command_name(&command.name).is_some() && !seen.contains(&command.name)
            })
            .map(|command| command.name.clone()),
    );
    edits
}
