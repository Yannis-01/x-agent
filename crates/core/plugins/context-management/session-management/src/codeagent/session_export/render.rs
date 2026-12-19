//! 导出文本里不依赖消息的固定段落：文件头、子代理章节标题与引用清单行。消息正文复用
//! `codec::render_message`，与消息端点的文本形态一致。

use std::path::Path;

use core_contracts::SessionId;

use super::ExportReference;

/// 文件头三行：`# codeagent session export`、`session: {id}`、`cwd: {cwd}`，空一行。
pub(crate) fn header(session_id: &SessionId, cwd: &Path) -> String {
    format!(
        "# codeagent session export\nsession: {session_id}\ncwd: {}\n\n",
        cwd.display()
    )
}

/// 子代理章节标题：空一行后 `# Subagent: {agent_id}`，再空一行。
pub(crate) fn subagent_header(agent_id: &str) -> String {
    format!("\n# Subagent: {agent_id}\n\n")
}

/// 引用清单的一行：`- [{kind}] {label} ({id}) [{availability}]`。
///
/// `availability` 取 `present` / `missing` / `unverified`：三态在正文里可区分，读的人不需要
/// 回来问导出时刻有没有核对过。
pub(crate) fn reference_line(reference: &ExportReference) -> String {
    let availability = reference.availability.as_str();
    format!(
        "- [{}] {} ({}) [{availability}]\n",
        reference.kind, reference.display_label, reference.reference_id
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_export/render/tests.rs"]
mod tests;
