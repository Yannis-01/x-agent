//! 投影裁剪：把旧的只读工具结果裁成"头部 + 省略标记 + 尾部"的非持久化副本。
//!
//! 裁剪只作用于内存消息视图：副本 `is_persist=false`、`is_mute=true`，不写转录，重放（重启/
//! 恢复）时按转录重建得到原文。只裁**只读工具**（Read / Grep / Glob / 只读 bash 命令）的结果
//! ——这些命令的原文能在转录里恢复；写类工具的结果保持原样。落盘引用（`<persisted-output>`
//! 前缀）跳过截断，`mcp__` 工具的图片块换成占位符。

use std::collections::HashMap;

use context_management_contracts::ToolCallId;
use context_management_contracts::context::context_history_prune::HistoryPruneStage;
use context_management_contracts::session::{Message, MessageBlock, MessageExt, MessageId};
use serde_json::Value;

/// 软档单结果触发门槛：只有超过该字符数的结果才会被裁剪。
pub const SOFT_TRIGGER_CHARS_PER_RESULT: usize = 4_000;
/// 软档保留的头部字符数。
pub const SOFT_KEEP_HEAD_CHARS: usize = 1_500;
/// 软档保留的尾部字符数。
pub const SOFT_KEEP_TAIL_CHARS: usize = 1_500;
/// 软档保护最近多少用户轮。
pub const SOFT_PROTECTED_USER_TURNS: usize = 12;
/// 硬档保留的头部字符数（超过即裁）。
pub const HARD_KEEP_HEAD_CHARS: usize = 1_000;
/// 硬档保护最近多少用户轮。
pub const HARD_PROTECTED_USER_TURNS: usize = 8;
/// 落盘引用前缀：命中时跳过截断，改由文件读取恢复。
pub const PERSISTED_OUTPUT_PREFIX: &str = "<persisted-output>";
/// MCP 工具名前缀：图片块按独立窗口换成占位符。
pub const MCP_TOOL_PREFIX: &str = "mcp__";
/// 旧图片内容被清除后的占位文案。
pub const IMAGE_PLACEHOLDER: &str = "[Old screenshot/image content cleared...]";
/// 截断标记：夹在头尾之间。
pub const TRIM_MARKER: &str = "\n…[history pruned]…\n";
/// 文本 token 的字符折算：与本地粗估口径一致，4 字符 ≈ 1 token。
pub const TEXT_CHARS_PER_TOKEN: u64 = 4;
/// image base64 字节到 token 的折算，设计口径为 ÷8。
pub const IMAGE_BASE64_BYTES_PER_TOKEN: u64 = 8;

/// 只读命令白名单：命中时才允许裁掉它的结果。
const READ_ONLY_COMMANDS: &[&str] = &[
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "ack",
    "ls",
    "dir",
    "find",
    "fd",
    "wc",
    "stat",
    "file",
    "tree",
    "du",
    "df",
    "echo",
    "printf",
    "pwd",
    "which",
    "type",
    "whereis",
    "sed",
    "awk",
    "cut",
    "sort",
    "uniq",
    "tr",
    "diff",
    "cmp",
    "jq",
    "xxd",
    "od",
    "md5sum",
    "sha1sum",
    "sha256sum",
    "shasum",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "date",
    "env",
    "printenv",
    "uname",
    "whoami",
    "id",
];

/// 只读工具名白名单（工具入参无关）。
const READ_ONLY_TOOLS: &[&str] = &["Read", "Grep", "Glob"];

/// 一次工具调用的名称与入参，只读判定用。
#[derive(Clone, Debug, PartialEq)]
pub struct ToolUseInfo {
    /// 工具名。
    pub name: String,
    /// 工具入参（只读 bash 命令判定用）。
    pub input: Value,
}

/// `tool_use_id` → 工具调用信息。
pub type ToolIndex = HashMap<ToolCallId, ToolUseInfo>;

/// 从消息视图建立 `tool_use_id` → 工具调用信息的索引。
///
/// 工具结果块只携带 `tool_use_id`，工具名与入参在与之配对的助手 `ToolUse` 块里。
pub fn index_tool_uses(messages: &[Message]) -> ToolIndex {
    let mut index = ToolIndex::new();
    for message in messages {
        for block in message.blocks() {
            if let MessageBlock::ToolUse { id, name, input } = block {
                index.insert(
                    id.clone(),
                    ToolUseInfo {
                        name: name.clone(),
                        input: input.clone(),
                    },
                );
            }
        }
    }
    index
}

/// 某档位的裁剪策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StagePolicy {
    /// 受保护的用户轮数。
    pub protected_user_turns: usize,
    /// 保留的头部字符数。
    pub keep_head: usize,
    /// 保留的尾部字符数（硬档为 0）。
    pub keep_tail: usize,
    /// 单结果触发门槛。
    pub trigger_chars: usize,
}

impl StagePolicy {
    /// 档位对应的策略；`None` 档位没有策略。
    pub fn of(stage: HistoryPruneStage) -> Option<Self> {
        match stage {
            HistoryPruneStage::None => None,
            HistoryPruneStage::Soft => Some(Self {
                protected_user_turns: SOFT_PROTECTED_USER_TURNS,
                keep_head: SOFT_KEEP_HEAD_CHARS,
                keep_tail: SOFT_KEEP_TAIL_CHARS,
                trigger_chars: SOFT_TRIGGER_CHARS_PER_RESULT,
            }),
            HistoryPruneStage::Hard => Some(Self {
                protected_user_turns: HARD_PROTECTED_USER_TURNS,
                keep_head: HARD_KEEP_HEAD_CHARS,
                keep_tail: 0_usize,
                trigger_chars: HARD_KEEP_HEAD_CHARS,
            }),
        }
    }
}

/// 一条被裁剪的消息：原消息在视图里的位置与非持久化副本。
#[derive(Clone, Debug)]
pub struct PrunedMessage {
    /// 原消息在视图里的位置。
    pub index: usize,
    /// 原消息标识（替换区间用）。
    pub message_id: MessageId,
    /// 裁剪后的非持久化副本。
    pub message: Message,
    /// 估算释放的输入 token。
    pub freed_tokens: u64,
}

/// 一条逻辑消息的替换单元：同一消息 ID 的全部行（按视图顺序），命中行换成非持久化副本。
///
/// 一次模型回复的每个内容块在日志里各占一行、共用消息标识，`replace_message` 的区间按标识
/// 定位首行到末行，因此替换时必须带上这条消息的**全部行**，否则未命中的行会被移出视图。
#[derive(Clone, Debug)]
pub struct PruneGroup {
    /// 被裁剪的逻辑消息标识（替换区间两端都用它）。
    pub message_id: MessageId,
    /// 这条消息在视图里的全部行；命中行是裁剪副本，其余行原样保留。
    pub rows: Vec<Message>,
    /// 估算释放的输入 token。
    pub freed_tokens: u64,
}

/// 一轮投影的结果。
#[derive(Clone, Debug, Default)]
pub struct ProjectionOutcome {
    /// 按逻辑消息分组的替换单元。
    pub groups: Vec<PruneGroup>,
    /// 估算释放的输入 token。
    pub estimated_tokens_freed: u64,
    /// 软档文本裁剪的结果条数。
    pub soft_trimmed_results: u32,
    /// 硬档文本裁剪的结果条数。
    pub hard_trimmed_results: u32,
}

impl ProjectionOutcome {
    /// 是否实际裁剪了内容；只有它为真才置位周期状态。
    pub fn did_prune(&self) -> bool {
        !self.groups.is_empty()
    }
}

/// 按档位裁剪消息视图里的旧工具结果。
///
/// # 参数
/// - `messages`：当前消息视图。
/// - `stage`：本周期生效档位；`None` 时不做任何裁剪。
/// - `tools`：`tool_use_id` → 工具调用信息。
///
/// # 返回值
/// 被裁剪消息的非持久化副本与统计；没有可裁内容时 `pruned` 为空。
pub fn project_messages(
    messages: &[Message],
    stage: HistoryPruneStage,
    tools: &ToolIndex,
) -> ProjectionOutcome {
    let Some(policy) = StagePolicy::of(stage) else {
        return ProjectionOutcome::default();
    };
    let mut outcome = ProjectionOutcome::default();
    let mut pruned: Vec<PrunedMessage> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if user_turns_after(messages, index) < policy.protected_user_turns {
            continue;
        }
        let Some(hit) = project_message(message, index, tools, &policy) else {
            continue;
        };
        outcome.estimated_tokens_freed += hit.freed_tokens;
        match stage {
            HistoryPruneStage::Hard => outcome.hard_trimmed_results += 1_u32,
            _ => outcome.soft_trimmed_results += 1_u32,
        }
        pruned.push(hit);
    }
    outcome.groups = group_by_message(messages, &pruned);
    outcome
}

/// 把逐行命中的副本聚合为按逻辑消息分组的替换单元。
///
/// 一条消息的多个内容块在视图里**连续**排列并共用消息标识，所以按「连续同标识的行」聚合即可；
/// 这样既带上整条消息的全部行，也不会把标识相同但不相邻的消息合并。
fn group_by_message(messages: &[Message], pruned: &[PrunedMessage]) -> Vec<PruneGroup> {
    let mut groups: Vec<PruneGroup> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let hit = pruned.iter().find(|hit| hit.index == index);
        let id = message.head().id.clone();
        match groups.last_mut() {
            Some(group) if group.message_id == id => match hit {
                Some(hit) => {
                    group.rows.push(hit.message.clone());
                    group.freed_tokens += hit.freed_tokens;
                }
                None => group.rows.push(message.clone()),
            },
            _ => {
                if let Some(hit) = hit {
                    groups.push(PruneGroup {
                        message_id: id,
                        rows: vec![hit.message.clone()],
                        freed_tokens: hit.freed_tokens,
                    });
                }
            }
        }
    }
    groups
}

/// 段首的 `NAME=VALUE` 环境变量前缀。
fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        && name
            .chars()
            .next()
            .is_some_and(|character| !character.is_ascii_digit())
}

/// 单条消息的投影：裁剪它的工具结果块，产出非持久化副本。
fn project_message(
    message: &Message,
    index: usize,
    tools: &ToolIndex,
    policy: &StagePolicy,
) -> Option<PrunedMessage> {
    let mut copy = message.clone();
    let mut freed_chars = 0_usize;
    let mut freed_image_tokens = 0_u64;
    let conversation = copy.conversation_mut()?;
    for block in conversation.content.iter_mut() {
        let MessageBlock::ToolResult {
            tool_use_id,
            content,
            ..
        } = block
        else {
            continue;
        };
        let tool = tools.get(tool_use_id);
        let (chars, image_tokens) = prune_tool_result(content, tool, policy);
        freed_chars += chars;
        freed_image_tokens += image_tokens;
    }
    if freed_chars == 0_usize && freed_image_tokens == 0_u64 {
        return None;
    }
    let head = copy.head_mut();
    let original_uuid = head.uuid.clone();
    head.is_persist = false;
    head.is_mute = true;
    // 副本指回原条目：投影不写替换操作，原文仍在转录里，删除/回退的锚点要能定位到它。
    head.meta.insert(
        context_management_contracts::ORIGINAL_UUID_META.to_owned(),
        serde_json::Value::String(original_uuid),
    );
    let freed_tokens = freed_chars as u64 / TEXT_CHARS_PER_TOKEN + freed_image_tokens;
    Some(PrunedMessage {
        index,
        message_id: message.head().id.clone(),
        message: copy,
        freed_tokens,
    })
}

/// 裁剪一个工具结果块；返回（释放的字符数，释放的图片 token）。
fn prune_tool_result(
    content: &mut Value,
    tool: Option<&ToolUseInfo>,
    policy: &StagePolicy,
) -> (usize, u64) {
    // MCP 截图：只把数组里的 image 项换成占位文本，同一条结果里的文本与其余项保持原样。
    if tool.is_some_and(|tool| tool.name.starts_with(MCP_TOOL_PREFIX))
        && let Some(bytes) = placeholder_images(content)
    {
        return (0_usize, bytes / IMAGE_BASE64_BYTES_PER_TOKEN);
    }
    if !tool.is_some_and(|tool| is_read_only_tool(&tool.name, &tool.input)) {
        return (0_usize, 0_u64);
    }
    let Some(text) = text_of_content(content) else {
        return (0_usize, 0_u64);
    };
    if text.trim_start().starts_with(PERSISTED_OUTPUT_PREFIX) {
        return (0_usize, 0_u64);
    }
    let Some(pruned) = prune_text(&text, policy) else {
        return (0_usize, 0_u64);
    };
    let freed = text.chars().count().saturating_sub(pruned.chars().count());
    *content = Value::String(pruned);
    (freed, 0_u64)
}

/// 把文本裁成头部 + 省略标记 + 尾部；未达触发门槛或裁剪后不更短时返回 `None`。
pub fn prune_text(text: &str, policy: &StagePolicy) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= policy.trigger_chars {
        return None;
    }
    let head = take_chars(&chars, policy.keep_head);
    let tail_start = chars.len().saturating_sub(policy.keep_tail);
    let tail = if tail_start > policy.keep_head {
        take_chars(&chars[tail_start..], policy.keep_tail)
    } else {
        String::new()
    };
    let pruned = format!("{head}{TRIM_MARKER}{tail}");
    if pruned.chars().count() >= chars.len() {
        return None;
    }
    Some(pruned)
}

/// 取前 `count` 个字符；不足时取全部。
fn take_chars(chars: &[char], count: usize) -> String {
    chars.iter().take(count).collect()
}

/// 工具结果内容的文本；混合块（含图片等非文本块）返回 `None`，按受保护处理。
fn text_of_content(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => {
            let mut text = String::new();
            for block in blocks {
                let kind = block.get("type").and_then(Value::as_str)?;
                if kind != "text" {
                    return None;
                }
                text.push_str(block.get("text").and_then(Value::as_str)?);
            }
            Some(text)
        }
        _ => None,
    }
}

/// 把数组里的 image 项就地换成占位文本，返回被替换图片的 base64 字节数。
///
/// 只改写 image 项：同一条结果里的文本、资源引用与顺序都保留；没有 image 项时返回 `None`。
fn placeholder_images(content: &mut Value) -> Option<u64> {
    let Value::Array(blocks) = content else {
        return None;
    };
    let mut total = 0_u64;
    let mut found = false;
    for block in blocks.iter_mut() {
        if block.get("type").and_then(Value::as_str) == Some("image") {
            found = true;
            total += block
                .pointer("/source/data")
                .and_then(Value::as_str)
                .map_or(0_u64, |data| data.len() as u64);
            *block = serde_json::json!({"type": "text", "text": IMAGE_PLACEHOLDER});
        }
    }
    found.then_some(total)
}

/// 工具是否只读：工具名白名单，或只读 bash 命令。
pub fn is_read_only_tool(name: &str, input: &Value) -> bool {
    if READ_ONLY_TOOLS.contains(&name) {
        return true;
    }
    if name.eq_ignore_ascii_case("bash") || name.eq_ignore_ascii_case("shell") {
        return input
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(is_read_only_bash_command);
    }
    false
}

/// bash 命令是否只读：要求**每个**分段（按 `;` `&&` `||` `|` 与换行切分）都是只读命令。
///
/// 只看首个词不够：`cat a; rm b`、`echo x > f`、`git branch -D x` 都含写语义。这里对整条命令
/// 逐段判定，任何一段不满足就整条视为可写（结果受保护）。
pub fn is_read_only_bash_command(command: &str) -> bool {
    // 重定向本身就写文件（无论目标是 /dev/null 还是真实文件），一律不裁。
    if command.contains('>') || command.contains('<') {
        return false;
    }
    let mut segments = 0_usize;
    for segment in command.split([';', '|', '&', '\n', '\r']) {
        let tokens: Vec<&str> = segment
            .split_whitespace()
            .filter(|token| !token.is_empty())
            // 段首的 `NAME=VALUE` 是环境变量前缀；其余位置的 `=` 属于命令参数（如 --output=file）。
            .skip_while(|token| is_env_assignment(token))
            .collect();
        if tokens.is_empty() {
            continue;
        }
        segments += 1_usize;
        if !segment_is_read_only(&tokens) {
            return false;
        }
    }
    segments > 0_usize
}

/// 单个命令分段是否只读。
fn segment_is_read_only(tokens: &[&str]) -> bool {
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
    if program.eq_ignore_ascii_case("git") {
        return git_is_read_only(args);
    }
    if !READ_ONLY_COMMANDS.contains(program) {
        return false;
    }
    !command_writes(program, args)
}

/// 只读命令里带写入语义的参数：命中即整段视为可写。
fn command_writes(program: &str, args: &[&str]) -> bool {
    match program {
        // sed -i / --in-place 就地改写文件。
        "sed" => args.iter().any(|arg| arg.starts_with("-i")),
        // sort -o / --output 写结果到文件。
        "sort" => args
            .iter()
            .any(|arg| *arg == "-o" || arg.starts_with("--output")),
        // find -delete / -exec 会删文件或执行任意命令。
        "find" => args
            .iter()
            .any(|arg| matches!(*arg, "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir")),
        // date -s / --set 设置系统时间。
        "date" => args
            .iter()
            .any(|arg| *arg == "-s" || arg.starts_with("--set")),
        _ => false,
    }
}

/// `git` 子命令是否只读：写操作的子命令与参数一律拒绝。
fn git_is_read_only(args: &[&str]) -> bool {
    let Some((subcommand, rest)) = args.split_first() else {
        return false;
    };
    match *subcommand {
        // 分支只允许查看：-d/-D 删除、-m/-M 改名都是写操作。
        "branch" => !rest
            .iter()
            .any(|arg| matches!(*arg, "-d" | "-D" | "-m" | "-M" | "--delete" | "--move")),
        // remote 只允许查看：add/remove/set-url/rename/prune/update 都是写操作。
        "remote" => rest
            .first()
            .is_none_or(|arg| matches!(*arg, "-v" | "--verbose" | "show" | "get-url")),
        "status" | "log" | "diff" | "show" | "grep" | "blame" | "rev-parse" | "ls-files"
        | "describe" | "shortlog" => !rest.iter().any(|arg| arg.starts_with("--output")),
        _ => false,
    }
}

/// 视图里某条消息之后的用户轮数。
fn user_turns_after(messages: &[Message], index: usize) -> usize {
    messages
        .iter()
        .skip(index + 1)
        .filter(|message| matches!(message, Message::User(_)))
        .count()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_history_prune/projection.rs"]
mod tests;
