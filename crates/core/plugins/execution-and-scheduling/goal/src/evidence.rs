//! goal 的证据：把这次 Run 里会话中可见的内容渲染成一段文本，供评估器阅读。
//!
//! 证据只包含对话里可见的内容，思考内容不包含（设计 7.4 节）。各部分之间用一个空行分隔；
//! 部分内部的空行被去掉，所以空行只出现在两个部分之间。总长度超过 [`EVIDENCE_LIMIT`] 个
//! 字符时保留最近的内容，并在最前面加上一行说明。
//!
//! 本模块只做文本转换：不读取会话，也不调用模型。

use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use serde_json::Value;

/// 证据的总长度上限（字符数）。
pub const EVIDENCE_LIMIT: usize = 24_000;

/// 证据被截断时放在最前面的说明，带它后面那一个换行。
const OMITTED_MARKER: &str = "[earlier transcript omitted]\n";

/// 各部分之间的分隔：一个空行。
const PART_SEPARATOR: &str = "\n\n";

/// 从会话消息构造证据。
///
/// `first_message_id` 有值时，从标识（消息的 `uuid`）等于它的那条消息开始；给出的标识在
/// `messages` 里找不到时，全部消息都计入。为空时同样计入全部消息。
///
/// 渲染规则见设计 7.4 节的表：
///
/// | 消息内容 | 在证据里的形式 |
/// |---|---|
/// | 用户或助手的文本 | `[user]` 或 `[assistant]`，下一行是正文 |
/// | 工具调用 | `[tool_use:<工具名>]`，下一行是入参的 JSON |
/// | 工具结果 | `[tool_result:<调用标识>]`，下一行是结果文本 |
/// | 思考内容 | 不包含 |
/// | 图片、文档、附件、扩展内容 | `[<类型> omitted]` |
pub fn build(messages: &[Message], first_message_id: Option<&str>) -> String {
    let start = first_message_id
        .and_then(|id| messages.iter().position(|message| message.uuid == id))
        .unwrap_or(0);
    let parts: Vec<String> = messages[start..].iter().flat_map(render_message).collect();
    truncate(&parts.join(PART_SEPARATOR))
}

/// 一条消息渲染出的各个部分。没有任何可见内容的消息不产生部分。
fn render_message(message: &Message) -> Vec<String> {
    let role = match message.role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    };
    message
        .content
        .iter()
        .filter_map(|block| render_block(role, block))
        .collect()
}

/// 一个内容块渲染出的部分；这个块没有可见内容时返回 `None`。
fn render_block(role: &str, block: &MessageBlock) -> Option<String> {
    match block {
        MessageBlock::Text(text) => part(&format!("[{role}]"), text),
        // 思考内容不属于对话里可见的内容。
        MessageBlock::Thinking(_) => None,
        MessageBlock::ToolUse { name, input, .. } => {
            part(&format!("[tool_use:{}]", tool_name(name)), &json(input))
        }
        MessageBlock::ToolResult {
            tool_use_id,
            content,
            ..
        } => Some(tool_result(&tool_use_id.0, content)),
        // 图片、文档、附件和扩展内容不输出它们的数据，只留下一行说明。说明本身不带角色标签，
        // 与设计 7.4 节的表一致。
        MessageBlock::Image(_) => Some("[image omitted]".to_owned()),
        MessageBlock::Document(_) => Some("[document omitted]".to_owned()),
        MessageBlock::Attachment(_) => Some("[attachment omitted]".to_owned()),
        MessageBlock::Extension(_) => Some("[extension omitted]".to_owned()),
    }
}

/// 工具的名字，或工具结果对应的调用标识，在证据里的写法：为空时记为 `unknown`。
fn tool_name(name: &str) -> &str {
    if name.is_empty() { "unknown" } else { name }
}

/// 工具结果：标签，下一行是结果文本。
///
/// 结果里没有可见内容，或可见内容只有空白时，只有标签：保留标签，让评估器看到这次调用确实
/// 返回过。
fn tool_result(tool_use_id: &str, content: &Value) -> String {
    let label = format!("[tool_result:{}]", tool_name(tool_use_id));
    tool_result_text(content)
        .and_then(|text| part(&label, &text))
        .unwrap_or(label)
}

/// 工具结果的可见文本。
///
/// 字符串原样输出；数组里的每一项按它的类型输出，项之间换行；其余 JSON 值输出它的 JSON。
/// 结果为空值，或数组里没有任何有可见内容的项时返回 `None`。
fn tool_result_text(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(tool_result_part).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Null => None,
        other => Some(json(other)),
    }
}

/// 工具结果数组里的一项的可见内容；没有可见内容时返回 `None`。
fn tool_result_part(item: &Value) -> Option<String> {
    match item.get("type").and_then(Value::as_str) {
        Some("text") => item.get("text").and_then(Value::as_str).map(str::to_owned),
        Some("image") => Some("[image omitted]".to_owned()),
        Some("document") => Some("[document omitted]".to_owned()),
        // 思考内容不属于对话里可见的内容。
        Some("thinking") | Some("redacted_thinking") => None,
        // 其他有类型的项按类型标出；没有类型的项没有可标的名字。
        Some(kind) => Some(format!("[{kind} omitted]")),
        None => None,
    }
}

/// 一个带标签的部分：第一行是 `label`，后面是正文里的各个非空行。
///
/// 正文里没有非空行时返回 `None`：没有正文的文本块不产生只有标签的部分。
fn part(label: &str, body: &str) -> Option<String> {
    let lines: Vec<&str> = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    (!lines.is_empty()).then(|| format!("{label}\n{}", lines.join("\n")))
}

/// JSON 值的文本形式：写在一行里，不转义非 ASCII 字符。
///
/// 设计 7.4 节的表里有一行“二进制的工具内容”，参考实现把 `Uint8Array`、`ArrayBuffer` 一类的值
/// 换成 `[binary payload omitted]`。会话消息里的内容都是 JSON 值，其中没有二进制类型，所以这里
/// 没有需要替换的内容，也没有对应的标记。
///
/// JSON 写在一行里，也是为了让空行只出现在两个部分之间（见模块文档）：带缩进的 JSON 里有
/// 换行，字符串值里还可能出现连续两个换行，都会被当成部分的边界。
fn json(value: &Value) -> String {
    // `serde_json::Value` 的序列化不会失败，所以不需要处理错误的分支。
    serde_json::to_string(value).expect("a JSON value always serialises")
}

/// 超过 [`EVIDENCE_LIMIT`] 个字符时保留最近的内容（设计 7.4.1 节）。
///
/// 1. 从末尾向前取 [`EVIDENCE_LIMIT`] 个字符。
/// 2. 在取到的内容里找到第一个空行，从空行之后开始，让保留的部分从一条消息的边界开始；取到的
///    内容里没有空行，或空行已经在末尾时，保留取到的全部内容。
/// 3. 在最前面加上 [`OMITTED_MARKER`]。
///
/// 长度按字符计，不按字节计：按字节截断可能把一个字符切成两半。
fn truncate(evidence: &str) -> String {
    let total = evidence.chars().count();
    if total <= EVIDENCE_LIMIT {
        return evidence.to_owned();
    }
    // 跳过前面的字符，只保留末尾的那些。
    let tail: String = evidence.chars().skip(total - EVIDENCE_LIMIT).collect();
    let kept = match tail.find(PART_SEPARATOR) {
        Some(boundary) if boundary + PART_SEPARATOR.len() < tail.len() => {
            &tail[boundary + PART_SEPARATOR.len()..]
        }
        _ => tail.as_str(),
    };
    format!("{OMITTED_MARKER}{kept}")
}
