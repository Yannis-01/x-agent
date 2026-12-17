//! 工具完成的归一化输入与「编辑前内容」还原策略。
//!
//! 两条事件来源（hook-management 的 `PostToolUse` 与工具运行时的 `tool.execute.result`）都映射
//! 到 [`ToolCompletion`]；[`ToolEdit::parse`] 再把它拆成「这次调用改了哪些文件」。旧内容还原按
//! [`EDIT_TOOLS`] 表驱动：`Edit` 单替换、`MultiEdit` 多替换（逆序撤销）、`Write` /
//! `NotebookEdit` 等整文件写入取该文件最近一次备份；新增会改文件的工具只需在表里加一行。
//!
//! 工具结构化结果里的镜像（`structured.diff.before` / `created`）是唯一可信的编辑前状态，
//! 镜像缺席时才用参数反推或历史备份（见 `FileBackup::pre_image`）。

use std::path::PathBuf;

use hook_management_contracts::ExecuteCodeAgentHookRequest;
use tool_execution_contracts::{ToolExecutionState, ToolInvocationResult, ToolOutcome};

/// 一次「工具已完成」的归一化输入。
///
/// 两条事件来源都映射到这里：hook-management 的 `PostToolUse`（`ExecuteCodeAgentHookRequest.input`）
/// 与工具运行时的 `tool.execute.result`（`ToolResultNotice.result`）。字段与 `PostToolUse` 的
/// `tool_name` / `tool_use_id` / `tool_input` 一一对应。
#[derive(Clone, Debug)]
pub struct ToolCompletion {
    /// 工具执行所属会话。
    pub session_id: String,
    /// 工具名（`Edit` / `Write`）。
    pub tool_name: String,
    /// 工具调用 ID，用于两条事件来源去重。
    pub tool_use_id: String,
    /// 工具参数（`file_path`、`old_string`、`new_string` 或 `content`）。
    pub tool_input: serde_json::Value,
    /// 工具的结构化结果（`tool.execute.result` 来源才有）。
    ///
    /// `Write` / `Edit` 的定义在 `structured` 里回传 `{created, truncated, diff:{before, after,
    /// create}}`：`created` 精确表示「本次编辑创建了文件」，`diff.before` 是编辑前内容镜像（受
    /// 预览上限截断）。这是唯一能拿到编辑前内容的来源，`PostToolUse` 来源没有它。
    pub structured: Option<serde_json::Value>,
    /// 工具运行时确认的文件变更，每项对应这次调用提交的一个文件。
    ///
    /// `Some` 表示该来源给出了确认结果：空列表即这次调用没有改文件。`None` 表示来源没有
    /// 确认信息，只能按 `Edit` / `Write` 的参数推断。运行时只给成功的调用附加上报内容。
    pub file_edits: Option<Vec<tool_execution_contracts::ToolFileEdit>>,
}

impl ToolCompletion {
    /// 从 `PostToolUse` 的 hook 请求读取：`input` 由 hook-management 的 `hook_request` 构造。
    pub fn from_hook_request(request: &ExecuteCodeAgentHookRequest) -> Self {
        let input = &request.input;
        Self {
            session_id: request.session_id.clone(),
            tool_name: input
                .get("tool_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool_use_id: input
                .get("tool_use_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tool_input: input
                .get("tool_input")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            structured: None,
            file_edits: None,
        }
    }

    /// 从 `tool.execute.result` 的工具调用结果读取。
    ///
    /// 只取「真正执行过且成功完成」的调用：未执行（`NotStarted`）、执行异常、业务错误
    /// （`ToolResult::is_error`）与拒绝都不建立文件变更——与 hook-management 把成功完成映射为
    /// `PostToolUse`、其余映射为失败/拒绝事件的口径一致。参数取改写后的生效参数，缺失时回退原始
    /// 调用参数。
    pub fn from_tool_result(result: &ToolInvocationResult) -> Option<Self> {
        if result.execution() == ToolExecutionState::NotStarted {
            return None;
        }
        match result.outcome() {
            Ok(ToolOutcome::Completed(output)) if !output.is_error => {}
            _ => return None,
        }
        let call = result.call();
        if call.name.as_str().is_empty() {
            return None;
        }
        Some(Self {
            session_id: result.caller().session_id().as_str().to_string(),
            tool_name: call.name.as_str().to_string(),
            tool_use_id: call.call_id.as_str().to_string(),
            tool_input: result
                .effective_arguments()
                .cloned()
                .unwrap_or_else(|| call.arguments.clone()),
            structured: match result.outcome() {
                Ok(ToolOutcome::Completed(output)) => output.structured.clone(),
                _ => None,
            },
            file_edits: Some(result.file_edits().to_vec()),
        })
    }
}

/// 工具结果里能直接用的「编辑前镜像」。
#[derive(Clone, Debug)]
pub(crate) struct PreImage {
    /// 编辑前文件内容；`created` 为真时是空串。
    pub(crate) content: String,
    /// 本次编辑是否创建了文件（编辑前文件不存在）。
    pub(crate) created: bool,
}

/// 从结构化结果解析编辑前镜像。
///
/// 只信任完全精确的值：结果带 `error`、或 `truncated` 为真（`before` 被预览上限截断）时返回
/// `None`，让调用方回落到参数反推 / 历史备份。`created` 不受截断影响（它是布尔事实）。
pub(crate) fn observed_pre_image(structured: Option<&serde_json::Value>) -> Option<PreImage> {
    let value = structured?;
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return None;
    }
    let diff = value.get("diff")?;
    let truncated = value
        .get("truncated")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let created = value
        .get("created")
        .and_then(serde_json::Value::as_bool)
        .or_else(|| diff.get("create").and_then(serde_json::Value::as_bool))
        .unwrap_or(false);
    if created {
        return Some(PreImage {
            content: String::new(),
            created: true,
        });
    }
    if truncated {
        return None;
    }
    let before = diff.get("before").and_then(serde_json::Value::as_str)?;
    Some(PreImage {
        content: before.to_string(),
        created: false,
    })
}

/// 一次工具编辑解析出来的参数：一次调用改了几个文件，就有几个 `ToolEdit`。
#[derive(Clone, Debug)]
pub(crate) struct ToolEdit {
    /// 工具名。
    pub(crate) tool_name: String,
    /// 这次工具调用的 ID：去重键，也用来在会话视图里定位所在消息。
    pub(crate) tool_use_id: String,
    /// 被编辑文件的目标路径。
    pub(crate) file_path: PathBuf,
    /// 工具参数里能还原编辑前内容的部分。
    pub(crate) kind: EditKind,
}

/// 工具参数里用于还原「编辑前内容」的信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditKind {
    /// 逐条反向替换（`Edit` 单条、`MultiEdit` 多条）：按工具执行顺序**逆序**撤销。
    Replace(Vec<ReplaceOp>),
    /// 整文件写入（`Write` / `NotebookEdit` 等）：参数里没有可用于还原的内容，旧内容取该文件
    /// 最近一次备份。
    WholeFile,
}

/// 一次字符串替换：把 `new_string` 反向替换回 `old_string`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplaceOp {
    /// 编辑前文本。
    old_string: String,
    /// 编辑后文本（反向替换时作为查找串）。
    new_string: String,
    /// 是否替换全部出现位置。
    replace_all: bool,
}

impl ReplaceOp {
    /// 从工具参数的一层对象里读一条替换；缺失字段按空串处理。
    fn from_value(value: &serde_json::Value) -> Self {
        Self {
            old_string: text_field(value, "old_string"),
            new_string: text_field(value, "new_string"),
            replace_all: value
                .get("replace_all")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// 工具的旧内容还原策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevertStrategy {
    /// 参数里只有一对 `old_string` / `new_string`。
    SingleReplace,
    /// 参数里是 `edits: [{ old_string, new_string, replace_all? }]` 列表。
    MultiReplace,
    /// 参数里没有可用于还原的内容。
    WholeFile,
}

/// 会改动文件的工具与它的还原策略：新增工具只需在表里加一行。
///
/// 表按顺序匹配，工具名大小写严格（与工具注册名一致）。
const EDIT_TOOLS: [(&str, RevertStrategy); 4] = [
    ("Edit", RevertStrategy::SingleReplace),
    ("MultiEdit", RevertStrategy::MultiReplace),
    ("NotebookEdit", RevertStrategy::WholeFile),
    ("Write", RevertStrategy::WholeFile),
];

/// `MultiEdit` 的多条替换所在的参数键。
const MULTI_REPLACE_KEY: &str = "edits";

/// 工具名 → 还原策略；不在表里返回 `None`（不记录这次编辑）。
fn revert_strategy(tool_name: &str) -> Option<RevertStrategy> {
    EDIT_TOOLS
        .iter()
        .find(|(name, _)| *name == tool_name)
        .map(|(_, strategy)| *strategy)
}

impl EditKind {
    /// 按策略从工具参数构造还原信息；`MultiEdit` 的替换列表为空时退化为整文件。
    fn from_input(strategy: RevertStrategy, input: &serde_json::Value) -> Self {
        match strategy {
            RevertStrategy::SingleReplace => Self::Replace(vec![ReplaceOp::from_value(input)]),
            RevertStrategy::MultiReplace => match input
                .get(MULTI_REPLACE_KEY)
                .and_then(serde_json::Value::as_array)
            {
                Some(edits) if !edits.is_empty() => {
                    Self::Replace(edits.iter().map(ReplaceOp::from_value).collect())
                }
                _ => Self::WholeFile,
            },
            RevertStrategy::WholeFile => Self::WholeFile,
        }
    }
}

impl ToolEdit {
    /// 解析这次调用改了哪些文件。没有任何文件变更时返回空列表。
    ///
    /// 来源给出了确认结果时以它为准，不依赖工具名和参数字段名，所以任何上报变更的工具
    /// 都会被记录，未上报的调用不记。来源没有确认信息（`PostToolUse`）时，按 [`EDIT_TOOLS`]
    /// 表里的策略和参数推断；表里没有的工具不记。
    pub(crate) fn parse(completion: &ToolCompletion) -> Vec<Self> {
        if let Some(edits) = &completion.file_edits {
            return edits
                .iter()
                .filter_map(|edit| {
                    let path = edit.path();
                    (!path.is_empty()).then(|| Self {
                        tool_name: completion.tool_name.clone(),
                        tool_use_id: completion.tool_use_id.clone(),
                        file_path: PathBuf::from(path),
                        kind: Self::kind(completion),
                    })
                })
                .collect();
        }
        let Some(strategy) = revert_strategy(&completion.tool_name) else {
            return Vec::new();
        };
        let kind = EditKind::from_input(strategy, &completion.tool_input);
        let file_path = completion
            .tool_input
            .get("file_path")
            .or_else(|| completion.tool_input.get("path"))
            .and_then(serde_json::Value::as_str);
        let Some(file_path) = file_path.filter(|path| !path.is_empty()) else {
            return Vec::new();
        };
        vec![Self {
            tool_name: completion.tool_name.clone(),
            tool_use_id: completion.tool_use_id.clone(),
            file_path: PathBuf::from(file_path),
            kind,
        }]
    }

    /// 结构化结果可用时不需要还原；否则按策略从参数还原（替换类）或取历史备份（整文件）。
    fn kind(completion: &ToolCompletion) -> EditKind {
        match revert_strategy(&completion.tool_name) {
            Some(strategy) => EditKind::from_input(strategy, &completion.tool_input),
            // 表里没有的工具（由结构化结果确认改过文件）：只能按整文件处理。
            None => EditKind::WholeFile,
        }
    }
}

/// 取工具参数里的字符串字段，缺失或非字符串按空串处理。
fn text_field(input: &serde_json::Value, name: &str) -> String {
    input
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// 反向应用替换：工具按顺序执行多条替换，回退按**逆序**撤销。
///
/// 返回还原后的内容与未命中的替换条数。未命中不报错：文件可能在工具写入后又被改动过，
/// 此时只能给出最接近的旧内容，调用方据 diff 统计判断差异。
pub(crate) fn apply_reverse(current: &str, ops: &[ReplaceOp]) -> (String, usize) {
    let mut text = current.to_string();
    let mut missed = 0_usize;
    for op in ops.iter().rev() {
        if op.new_string == op.old_string {
            continue;
        }
        let next = if op.replace_all {
            text.replace(op.new_string.as_str(), op.old_string.as_str())
        } else {
            text.replacen(op.new_string.as_str(), op.old_string.as_str(), 1)
        };
        if next == text {
            missed += 1;
        }
        text = next;
    }
    (text, missed)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/file_backup/tool_edits.rs"]
mod tests;
