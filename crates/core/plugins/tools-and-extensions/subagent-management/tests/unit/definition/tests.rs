use serde_json::json;
use std::collections::BTreeMap;
use subagent_management_contracts::{
    AgentCatalogError, AgentDefinition, AgentEffort, AgentIsolation, AgentMcpServer, AgentMemory,
    AgentMode, AgentPermissionMode, AgentSource, parse_agent_definition,
};

const PROMPT: &str = "You review code changes.";

fn parse(yaml: &str, body: &str) -> Result<Option<AgentDefinition>, AgentCatalogError> {
    let file = format!("---\n{yaml}\n---\n{body}");
    let frontmatter = codeagent_extension_assets::parse_frontmatter(&file).unwrap();
    parse_agent_definition(
        &frontmatter,
        AgentSource::User,
        "agents/reviewer.md",
        "reviewer",
    )
}

fn definition(yaml: &str, body: &str) -> AgentDefinition {
    parse(yaml, body)
        .unwrap()
        .expect("the file declares a name")
}

fn object(value: serde_json::Value) -> BTreeMap<String, serde_json::Value> {
    value
        .as_object()
        .expect("an object")
        .clone()
        .into_iter()
        .collect()
}

#[test]
fn a_definition_carries_its_frontmatter_fields() {
    let agent = definition(
        "name: code-reviewer\ndescription: Reviews code changes\n\
         tools: [Read, Grep]\nmodel: mainModel\neffort: high\nmaxTurns: 30\n\
         memory: project\npermissionMode: plan\nskills: [code-review]\n\
         background: true\nisolation: worktree\ncolor: blue\ninitialPrompt: Read the diff first\n\
         mode: all",
        PROMPT,
    );
    assert_eq!(agent.name, "code-reviewer");
    assert_eq!(agent.description, "Reviews code changes");
    assert_eq!(agent.source, AgentSource::User);
    assert_eq!(agent.path, "agents/reviewer.md");
    assert_eq!(agent.system_prompt, PROMPT);
    let config = &agent.config;
    assert_eq!(config.mode, AgentMode::All);
    assert_eq!(
        config.tools.as_deref(),
        Some(&["Read".to_owned(), "Grep".to_owned()][..])
    );
    assert_eq!(config.model.as_deref(), Some("mainModel"));
    assert_eq!(config.effort, Some(AgentEffort::High));
    assert_eq!(config.max_turns, Some(30));
    assert_eq!(config.memory, Some(AgentMemory::Project));
    assert_eq!(config.permission_mode, Some(AgentPermissionMode::Plan));
    assert_eq!(config.skills, ["code-review"]);
    assert!(config.background);
    assert_eq!(config.isolation, Some(AgentIsolation::Worktree));
    assert_eq!(config.color.as_deref(), Some("blue"));
    assert_eq!(
        config.initial_prompt.as_deref(),
        Some("Read the diff first")
    );
    // 没有声明的字段保持默认值。
    assert!(config.disallowed_tools.is_empty());
    assert!(config.mcp_servers.is_empty());
    assert!(config.hooks.is_empty());
}

#[test]
fn markdown_without_a_name_is_not_a_definition() {
    assert_eq!(
        parse("description: Just a reference document", "Some notes."),
        Ok(None)
    );
}

#[test]
fn invalid_names_and_descriptions_are_rejected() {
    // 名称存在但类型或格式不对：报告为无效，并带上可以定位它的信息。
    assert_eq!(
        parse("name: 42\ndescription: numbered", PROMPT),
        Err(AgentCatalogError::Invalid(
            "reviewer".to_owned(),
            "name must be a string".to_owned()
        ))
    );
    assert_eq!(
        parse("name: Code Reviewer\ndescription: spaced", PROMPT),
        Err(AgentCatalogError::Invalid(
            "Code Reviewer".to_owned(),
            "name must be 1 to 64 lowercase letters, digits or hyphens".to_owned()
        ))
    );
    assert_eq!(
        parse("name: reviewer\ndescription: [a, b]", PROMPT),
        Err(AgentCatalogError::Invalid(
            "reviewer".to_owned(),
            "description must be a string".to_owned()
        ))
    );
}

#[test]
fn an_empty_system_prompt_is_rejected() {
    assert_eq!(
        parse("name: reviewer\ndescription: reviews", "   \n\n"),
        Err(AgentCatalogError::Invalid(
            "reviewer".to_owned(),
            "system prompt is empty".to_owned()
        ))
    );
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
}

#[test]
fn invalid_optional_values_are_treated_as_undeclared() {
    let agent = definition(
        "name: reviewer\n\
         effort: someday\nmaxTurns: 0\nmemory: everywhere\npermissionMode: bubble\n\
         isolation: container\nmode: sidekick\nbackground: yes\nmodel: [a]\n\
         skills: [code-review, 7]",
        PROMPT,
    );
    let config = &agent.config;
    assert_eq!(config.effort, None);
    assert_eq!(config.max_turns, None);
    assert_eq!(config.memory, None);
    // `bubble` 是内部模式，不能在定义里声明。
    assert_eq!(config.permission_mode, None);
    assert_eq!(config.isolation, None);
    assert_eq!(config.mode, AgentMode::Subagent);
    assert!(!config.background);
    assert_eq!(config.model, None);
    // 序列里类型不对的项被丢弃，其余保留。
    assert_eq!(config.skills, ["code-review"]);
}

#[test]
fn effort_accepts_named_levels_and_positive_integers() {
    let effort = |value: &str| {
        definition(&format!("name: reviewer\neffort: {value}"), PROMPT)
            .config
            .effort
    };
    assert_eq!(effort("xhigh"), Some(AgentEffort::Xhigh));
    assert_eq!(effort("3"), Some(AgentEffort::Level(3)));
    assert_eq!(effort("-1"), None);
    assert_eq!(effort("0"), None);
    assert_eq!(effort("1.5"), None);
}

#[test]
fn tools_accepts_a_string_a_list_or_a_name_to_switch_mapping() {
    let tools = |value: &str| {
        definition(&format!("name: reviewer\ntools: {value}"), PROMPT)
            .config
            .tools
    };
    assert_eq!(tools("Read"), Some(vec!["Read".to_owned()]));
    // 单个字符串里可以用逗号分隔多个工具。
    assert_eq!(
        tools("Read, Bash(git *)"),
        Some(vec!["Read".to_owned(), "Bash(git *)".to_owned()])
    );
    assert_eq!(
        tools("[Read, Grep]"),
        Some(vec!["Read".to_owned(), "Grep".to_owned()])
    );
    assert_eq!(
        tools("{Read: true, Edit: false}"),
        Some(vec!["Read".to_owned()])
    );
    // 类型不对时视为未声明，即继承全部工具。
    assert_eq!(tools("42"), None);

    let agent = definition(
        "name: reviewer\ntools: {Read: true, Edit: false}\ndisallowedTools: Write",
        PROMPT,
    );
    assert_eq!(agent.config.disallowed_tools, ["Edit", "Write"]);
}

#[test]
fn mcp_servers_accept_references_and_inline_definitions() {
    let servers = |value: &str| {
        definition(&format!("name: reviewer\nmcpServers: {value}"), PROMPT)
            .config
            .mcp_servers
    };
    assert_eq!(
        servers("[repo-tools]"),
        [AgentMcpServer::Named("repo-tools".to_owned())]
    );
    assert_eq!(
        servers("[repo-tools, {command: npx, args: [-y, server]}]"),
        [
            AgentMcpServer::Named("repo-tools".to_owned()),
            AgentMcpServer::Inline(object(json!({"command": "npx", "args": ["-y", "server"]}),)),
        ]
    );
    // 顶层映射的键是服务器名称。
    assert_eq!(
        servers("{repo-tools: {command: npx}}"),
        [AgentMcpServer::Inline(object(
            json!({"name": "repo-tools", "command": "npx"})
        ))]
    );
    // 类型不对的项被过滤。
    assert!(servers("[42]").is_empty());
}

#[test]
fn hooks_are_carried_verbatim() {
    let agent = definition(
        "name: reviewer\nhooks:\n  SubagentStart:\n    - matcher: \"*\"\n      command: echo hi",
        PROMPT,
    );
    assert_eq!(
        agent.config.hooks,
        [(
            "SubagentStart".to_owned(),
            json!([{"matcher": "*", "command": "echo hi"}])
        )]
        .into_iter()
        .collect()
    );
    // hooks 不是映射时视为未声明。
    assert!(
        definition("name: reviewer\nhooks: yes", PROMPT)
            .config
            .hooks
            .is_empty()
    );
}
