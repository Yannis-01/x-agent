//! 子代理定义解析规则的单元测试。

use super::parse_agent_definition;
use crate::{
    AgentCatalogError, AgentDefinition, AgentEffort, AgentIsolation, AgentMemory, AgentMode,
    AgentPermissionMode, AgentSource,
};
use codeagent_extension_assets::parse_frontmatter;

const PROMPT: &str = "You review code changes.";

/// 解析一份文件：`yaml` 是文件头，`body` 是正文。
fn parse(yaml: &str, body: &str) -> Result<Option<AgentDefinition>, AgentCatalogError> {
    let file = format!("---\n{yaml}\n---\n{body}");
    let frontmatter = parse_frontmatter(&file).unwrap();
    parse_agent_definition(
        &frontmatter,
        AgentSource::User,
        "agents/reviewer.md",
        "reviewer",
    )
}

/// 解析一份有效的定义。
fn definition(yaml: &str, body: &str) -> AgentDefinition {
    parse(yaml, body)
        .unwrap()
        .expect("the file declares a name")
}

fn invalid(name: &str, reason: &str) -> AgentCatalogError {
    AgentCatalogError::Invalid(name.to_owned(), reason.to_owned())
}

#[test]
fn markdown_without_a_name_is_not_a_definition() {
    // 没有 `name` 的 Markdown 当作参考文档：不是错误，调用方静默跳过。
    assert_eq!(
        parse("description: Just a reference document", "Some notes."),
        Ok(None)
    );
}

#[test]
fn a_name_that_is_not_a_valid_identifier_is_rejected() {
    // 名称的类型不对：还没有可用的名称，错误里带上标签。
    assert_eq!(
        parse("name: 42\ndescription: numbered", PROMPT),
        Err(invalid("reviewer", "name must be a string"))
    );
    // 名称的格式不对：错误里带上文件里写的名称，便于定位。
    let too_long = "a".repeat(65);
    for name in ["Code Reviewer", "-reviewer", "reviewer-", too_long.as_str()] {
        assert_eq!(
            parse(&format!("name: {name}\ndescription: reviews"), PROMPT),
            Err(invalid(
                name,
                "name must be 1 to 64 lowercase letters, digits or hyphens"
            )),
            "{name:?}"
        );
    }
}

#[test]
fn a_description_that_is_not_a_string_is_rejected() {
    for description in ["[a, b]", "42"] {
        assert_eq!(
            parse(
                &format!("name: reviewer\ndescription: {description}"),
                PROMPT
            ),
            Err(invalid("reviewer", "description must be a string")),
            "{description:?}"
        );
    }
}

#[test]
fn a_missing_description_falls_back_to_the_name() {
    assert_eq!(definition("name: reviewer", PROMPT).description, "reviewer");
    assert_eq!(
        definition("name: reviewer\ndescription:   ", PROMPT).description,
        "reviewer"
    );
    assert_eq!(
        definition("name: reviewer\ndescription:", PROMPT).description,
        "reviewer"
    );
    // 写了描述时使用描述，并去掉首尾空白。
    assert_eq!(
        definition("name: reviewer\ndescription:  Reviews changes  ", PROMPT).description,
        "Reviews changes"
    );
}

/// Literal newline escapes in descriptions are restored for display and delegation hints.
#[test]
fn description_literal_newlines_are_unescaped() {
    assert_eq!(
        definition("name: reviewer\ndescription: First\\nSecond", PROMPT).description,
        "First\nSecond"
    );
}

#[test]
fn an_empty_body_makes_the_definition_invalid() {
    for body in ["", "   \n\n", "\n\t\n"] {
        assert_eq!(
            parse("name: reviewer\ndescription: reviews", body),
            Err(invalid("reviewer", "system prompt is empty")),
            "{body:?}"
        );
    }
}

#[test]
fn the_definition_carries_its_source_location_and_prompt() {
    let file = format!("---\nname: code-reviewer\n---\n\n{PROMPT}\n\n");
    let frontmatter = parse_frontmatter(&file).unwrap();
    let definition = parse_agent_definition(
        &frontmatter,
        AgentSource::Plugin,
        "plugins/review/agents/code-reviewer.md",
        "code-reviewer",
    )
    .unwrap()
    .unwrap();
    assert_eq!(definition.name, "code-reviewer");
    assert_eq!(definition.source, AgentSource::Plugin);
    assert_eq!(definition.path, "plugins/review/agents/code-reviewer.md");
    // 正文去掉首尾空白。
    assert_eq!(definition.system_prompt, PROMPT);
}

#[test]
fn invalid_behaviour_fields_are_treated_as_undeclared() {
    let agent = definition(
        "name: reviewer\n\
         effort: someday\nmaxTurns: 0\nmemory: everywhere\npermissionMode: yolo\n\
         isolation: container\nmode: sidekick\nbackground: yes\nmodel: [a]\n\
         skills: [code-review, 7]",
        PROMPT,
    );
    let config = &agent.config;
    assert_eq!(config.effort, None);
    assert_eq!(config.max_turns, None);
    assert_eq!(config.memory, None);
    assert_eq!(config.permission_mode, None);
    assert_eq!(config.isolation, None);
    // 无效的取值不会让定义被拒绝：`mode` 回落到默认值，开关回落到 `false`。
    assert_eq!(config.mode, AgentMode::Subagent);
    assert!(!config.background);
    assert_eq!(config.model, None);
    // 序列里类型不对的项被丢弃，其余保留。
    assert_eq!(config.skills, ["code-review"]);
}

#[test]
fn bubble_is_declarable_in_a_definition() {
    // bubble 不是第七种会话模式，只在定义面有效：派生语义是"继承父会话模式 + 询问冒泡"。
    let agent = definition("name: reviewer\npermissionMode: bubble", PROMPT);
    assert_eq!(
        agent.config.permission_mode,
        Some(AgentPermissionMode::Bubble)
    );
    assert_eq!(
        AgentPermissionMode::Bubble.as_str(),
        "bubble",
        "the declarable name stays camelCase-free: bubble is written as-is"
    );
}

#[test]
fn valid_behaviour_fields_are_carried() {
    let agent = definition(
        "name: reviewer\nmode: all\npermissionMode: plan\neffort: 3\nmaxTurns: 12\n\
         memory: local\ntools: {Read: true, Edit: false}\ndisallowedTools: Write\n\
         background: true\nisolation: worktree\nmodel: inherit\n",
        PROMPT,
    );
    let config = &agent.config;
    assert_eq!(config.mode, AgentMode::All);
    assert_eq!(config.permission_mode, Some(AgentPermissionMode::Plan));
    assert_eq!(config.effort, Some(AgentEffort::Level(3)));
    assert_eq!(config.max_turns, Some(12));
    assert_eq!(config.memory, Some(AgentMemory::Local));
    assert_eq!(config.tools.as_deref(), Some(&["Read".to_owned()][..]));
    assert_eq!(config.disallowed_tools, ["Edit", "Write"]);
    assert!(config.background);
    assert_eq!(config.isolation, Some(AgentIsolation::Worktree));
    assert_eq!(config.model.as_deref(), Some("inherit"));
}

/// UT for legacy tool names in agent policy fields.
///
/// # Brief
/// - Parse legacy names from both allowed and disallowed agent fields.
/// - Map only the tool prefix and preserve a parenthesized rule suffix.
#[test]
fn ut_legacy_agent_tool_names_are_normalized() {
    let agent = definition(
        "name: reviewer\ntools: [Task, KillShell]\ndisallowedTools: [AgentOutputTool, Task(prompt:*)]",
        PROMPT,
    );

    assert_eq!(
        agent.config.tools.as_deref(),
        Some(&["Agent".to_owned(), "TaskStop".to_owned()][..])
    );
    assert_eq!(
        agent.config.disallowed_tools,
        ["TaskOutput", "Agent(prompt:*)"]
    );
}

#[test]
fn a_wildcard_in_the_tool_list_means_every_tool() {
    // 运行时按名称精确匹配工具，`*` 必须解析成“不限制”，不能留在白名单里。
    for tools in [
        "tools: \"*\"",
        "tools: [\"*\", Read]",
        "tools: {\"*\": true, Read: true}",
    ] {
        let agent = definition(&format!("name: reviewer\n{tools}"), PROMPT);
        assert_eq!(agent.config.tools, None, "{tools}");
        assert!(agent.config.disallowed_tools.is_empty(), "{tools}");
    }
    // 映射里显式关闭的工具，在 `*` 表示全部工具时仍然被禁用。
    let agent = definition(
        "name: reviewer\ntools: {\"*\": true, Edit: false, Write: false}",
        PROMPT,
    );
    assert_eq!(agent.config.tools, None);
    assert_eq!(agent.config.disallowed_tools, ["Edit", "Write"]);
    // 显式的空列表表示禁用全部工具，与 `*` 的含义不同。
    let agent = definition("name: reviewer\ntools: []", PROMPT);
    assert_eq!(agent.config.tools.as_deref(), Some(&[][..]));
}
