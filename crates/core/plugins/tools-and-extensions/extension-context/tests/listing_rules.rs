//! 注入给模型的清单遵循的规则：只列模型可以调用的扩展、描述的长度、总长度
//! 上限，以及技能搜索开启时只列常驻的扩展。子代理清单遵循同样的长度规则，
//! 并且只列可以作为子代理派发的定义。

use codeagent_extension_assets::usage::{Recorded, UsageStat};
use codeagent_plugin_command_management::{CommandCatalog, CommandConfig};
use codeagent_plugin_extension_context::{
    Entry, MAX_AGENT_LISTING_CHARS, MAX_LISTING_CHARS, MAX_LISTING_DESC_CHARS, apply_budget,
    collect, collect_agents, describe, listing_budget, render, render_agents, render_mcp,
};
use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig};
use codeagent_plugin_subagent_management::{AgentCatalog, SubagentConfig};
use mcp_contracts::McpServerSummary;
use skill_command_contracts::{
    CommandCatalogService, SkillCatalogService, SkillSettings, SkillState,
};
use std::{collections::BTreeMap, fs, path::Path, sync::Arc};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentProvider, AgentSource,
    SubagentCatalogService,
};
use tempfile::TempDir;

fn skill(root: &Path, name: &str, frontmatter: &str) {
    let directory = root.join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\n{frontmatter}---\nBody.\n"),
    )
    .unwrap();
}

fn command(root: &Path, name: &str, frontmatter: &str) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join(format!("{name}.md")),
        format!("---\n{frontmatter}---\nBody.\n"),
    )
    .unwrap();
}

fn catalogues(user: &Path, project: &Path) -> (SkillCatalogService, CommandCatalogService) {
    let skills = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.join("skills"), project)).unwrap(),
    );
    let commands = CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(user.join("commands"), project)).unwrap(),
    );
    (skills, commands)
}

fn sample() -> (TempDir, TempDir, SkillCatalogService, CommandCatalogService) {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    skill(
        &user.path().join("skills"),
        "open",
        "description: Open to everyone.\n",
    );
    skill(
        &user.path().join("skills"),
        "brief",
        "description: Only a name for the model.\n",
    );
    skill(
        &user.path().join("skills"),
        "mine",
        "description: Mine alone.\n",
    );
    skill(
        &user.path().join("skills"),
        "manual",
        "description: Hidden from the model.\ndisable-model-invocation: true\n",
    );
    skill(
        &user.path().join("skills"),
        "look-dont-touch",
        "description: Listed, but the model may not call it.\ndisable-model-execution: true\n",
    );
    command(
        &user.path().join("commands"),
        "deploy",
        "description: Ship it.\n",
    );
    command(
        &user.path().join("commands"),
        "secret",
        "description: Not for the model.\nhide-from-slash-command-tool: true\n",
    );
    let (skills, commands) = catalogues(user.path(), project.path());
    skills.set_state("brief", SkillState::NameOnly).unwrap();
    skills.set_state("mine", SkillState::UserOnly).unwrap();
    // 技能搜索关闭：这个样例检查的是“哪些可以列出”，与是否常驻无关。
    skills
        .apply_settings(&SkillSettings {
            search_enabled: false,
            ..SkillSettings::default()
        })
        .unwrap();
    (user, project, skills, commands)
}

fn names(entries: &[Entry]) -> Vec<String> {
    entries.iter().map(|entry| entry.name.clone()).collect()
}

#[test]
fn only_what_the_model_may_see_is_listed() {
    let (_user, _project, skills, commands) = sample();
    let entries = collect(Some(&skills), Some(&commands), None);
    assert_eq!(
        names(&entries),
        ["brief", "deploy", "look-dont-touch", "open"]
    );
    // A skill in the `name-only` state appears with its name alone.
    let brief = entries.iter().find(|entry| entry.name == "brief").unwrap();
    assert!(brief.name_only);
    assert!(brief.description.is_empty());
    // Turning off model execution does not hide a skill; it only stops the Skill
    // tool from loading it for the model.
    let listed = entries
        .iter()
        .find(|entry| entry.name == "look-dont-touch")
        .unwrap();
    assert_eq!(listed.description, "Listed, but the model may not call it.");
    let text = render(&entries);
    assert!(text.contains("- `/brief`\n"), "{text}");
    assert!(text.contains("- `/deploy`: Ship it.\n"), "{text}");
    assert!(text.contains("- `/open`: Open to everyone.\n"), "{text}");
    for hidden in ["mine", "manual", "secret"] {
        assert!(
            !text.contains(hidden),
            "{hidden} is hidden from the model: {text}"
        );
    }
}

#[test]
fn a_description_is_capped_and_carries_the_usage_hint() {
    let long = "x".repeat(MAX_LISTING_DESC_CHARS + 50);
    let description = describe(&long, None);
    assert_eq!(description.chars().count(), MAX_LISTING_DESC_CHARS);
    assert!(description.ends_with('…'));

    // The usage hint follows the description and shares the same cap.
    let combined = describe("Short.", Some("Use it for deployments."));
    assert_eq!(combined, "Short. Use it for deployments.");
    let hinted = describe(&"x".repeat(200), Some("Use it rarely."));
    assert!(hinted.ends_with("Use it rarely."), "{hinted}");
    assert_eq!(hinted.chars().count(), 215);
    // A hint that is already part of the description is not repeated.
    assert_eq!(
        describe("Deploy. Use it rarely.", Some("Use it rarely.")),
        "Deploy. Use it rarely."
    );
    // The description comes first; when it uses up the whole cap the hint is
    // cut off, as both share one limit.
    let swamped = describe(&long, Some("Use it rarely."));
    assert_eq!(swamped.chars().count(), MAX_LISTING_DESC_CHARS);
    assert!(!swamped.contains("Use it rarely."));
}

#[test]
fn the_listing_is_capped_at_8000_characters() {
    assert_eq!(MAX_LISTING_CHARS, 8_000);
    assert_eq!(listing_budget(), MAX_LISTING_CHARS);
}

#[test]
fn every_description_gives_up_the_same_number_of_characters() {
    let entry = |description: &str| Entry {
        name: "a".into(),
        description: description.to_owned(),
        bundled: false,
        name_only: false,
    };
    // Within the limit nothing changes.
    let mut entries = vec![entry("Twelve chars"), entry("Another twelve")];
    apply_budget(&mut entries, 100);
    assert_eq!(entries[0].description, "Twelve chars");

    // Ten characters too many and two descriptions: each gives up five. The
    // longer one keeps more than the shorter one.
    let mut over = vec![entry(&"y".repeat(40)), entry(&"z".repeat(30))];
    apply_budget(&mut over, 60);
    assert_eq!(over[0].description.chars().count(), 35);
    assert_eq!(over[1].description.chars().count(), 25);
    assert_eq!(
        over.iter()
            .map(|e| e.description.chars().count())
            .sum::<usize>(),
        60
    );
    assert!(over[0].description.ends_with('…'));

    // An odd excess cannot be split evenly: the total ends up a little below
    // the limit, never above it.
    let mut odd = vec![entry(&"y".repeat(10)), entry(&"z".repeat(10))];
    apply_budget(&mut odd, 15);
    assert!(
        odd.iter()
            .map(|e| e.description.chars().count())
            .sum::<usize>()
            <= 15
    );

    // A description shorter than its share is reduced to the name alone; the
    // rest of what it owed is shared out again among the others, so the total
    // still ends within the limit.
    let mut mixed = vec![
        entry("Short"),
        entry(&"y".repeat(40)),
        entry(&"z".repeat(40)),
    ];
    apply_budget(&mut mixed, 60);
    assert_eq!(mixed[0].description, "");
    assert_eq!(mixed[1].description.chars().count(), 30);
    assert_eq!(mixed[2].description.chars().count(), 30);

    // In the extreme case every description is reduced to the name.
    let mut extreme = vec![entry("Short"), entry(&"y".repeat(40))];
    apply_budget(&mut extreme, 0);
    assert!(extreme.iter().all(|entry| entry.description.is_empty()));

    // Entries without a description do not take a share.
    let mut names_only = vec![entry(""), entry(&"y".repeat(20))];
    apply_budget(&mut names_only, 10);
    assert_eq!(names_only[1].description.chars().count(), 10);
}

#[test]
fn without_a_registry_a_command_wins_a_name_shared_with_a_skill() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    skill(
        &user.path().join("skills"),
        "deploy",
        "description: The skill.\n",
    );
    command(
        &user.path().join("commands"),
        "deploy",
        "description: The command.\n",
    );
    let (skills, commands) = catalogues(user.path(), project.path());
    let entries = collect(Some(&skills), Some(&commands), None);
    assert_eq!(names(&entries), ["deploy"]);
    assert_eq!(entries[0].description, "The command.");
}

#[test]
fn with_few_extensions_everything_is_listed_whether_search_is_on_or_off() {
    let (_user, _project, skills, commands) = sample();
    let off = collect(Some(&skills), Some(&commands), None);
    assert_eq!(names(&off), ["brief", "deploy", "look-dont-touch", "open"]);

    // Skill search is on by default. With fewer candidates than the resident
    // limit, they all stay in the context.
    skills.apply_settings(&SkillSettings::default()).unwrap();
    assert!(skills.skill_search_enabled());
    let on = collect(Some(&skills), Some(&commands), None);
    assert_eq!(names(&on), ["brief", "deploy", "look-dont-touch", "open"]);
}

#[test]
fn with_many_extensions_only_the_most_used_ones_stay_in_the_context() {
    /// 提供固定使用记录的存储。
    struct Fixed(Arc<BTreeMap<String, UsageStat>>);

    impl codeagent_extension_assets::usage::UsageStore for Fixed {
        fn record(&self, _name: &str) -> std::io::Result<Recorded> {
            Ok(Recorded::Ignored)
        }

        fn stats(&self) -> Arc<BTreeMap<String, UsageStat>> {
            Arc::clone(&self.0)
        }
    }

    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    for index in 0_i32..35_i32 {
        skill(
            &user.path().join("skills"),
            &format!("s{index:02}"),
            "description: A skill.\n",
        );
    }
    command(
        &user.path().join("commands"),
        "hot-command",
        "description: Used often.\n",
    );
    // Two extensions have been used, yesterday: `s34` three times and
    // `hot-command` once. The usage records come from the store that the skill
    // management plugin installs; provide one for this test.
    let yesterday = 1_000_u64 * 86_400;
    let recorded = |usage_count: u64| UsageStat {
        usage_count,
        timestamp: Some(yesterday),
    };
    let stats: BTreeMap<String, UsageStat> = [
        ("hot-command".to_owned(), recorded(1)),
        ("s34".to_owned(), recorded(3)),
    ]
    .into_iter()
    .collect();
    let store: Arc<dyn codeagent_extension_assets::usage::UsageStore> =
        Arc::new(Fixed(Arc::new(stats)));
    codeagent_extension_assets::usage::install_store(Arc::clone(&store));
    let (skills, commands) = catalogues(user.path(), project.path());
    let entries = collect(Some(&skills), Some(&commands), None);
    let listed = names(&entries);

    // Thirty stay: the used ones, then the others by name.
    assert_eq!(listed.len(), 30, "{listed:?}");
    assert!(listed.contains(&"s34".to_owned()), "{listed:?}");
    assert!(listed.contains(&"hot-command".to_owned()), "{listed:?}");
    // The ones at the end of the alphabet give way.
    for index in 29_i32..34_i32 {
        assert!(!listed.contains(&format!("s{index:02}")), "{listed:?}");
    }
    // A used skill outranks skills that were never used.
    assert!(listed.contains(&"s00".to_owned()));

    // The configuration can keep an extension in the context whatever its use.
    skills
        .apply_settings(&SkillSettings {
            always_resident: vec!["s33".to_owned()],
            ..SkillSettings::default()
        })
        .unwrap();
    let entries = collect(Some(&skills), Some(&commands), None);
    let listed = names(&entries);
    assert!(listed.contains(&"s33".to_owned()), "{listed:?}");
    assert!(listed.contains(&"s34".to_owned()), "{listed:?}");
    codeagent_extension_assets::usage::remove_store(store);
}

#[test]
fn the_listing_ends_up_in_the_request_with_descriptions() {
    let (_user, _project, skills, commands) = sample();
    let entries = collect(Some(&skills), Some(&commands), None);
    let text = render(&entries);
    assert!(text.contains("`/open`: Open to everyone."), "{text}");
    assert!(text.contains("`/deploy`: Ship it."), "{text}");
}

// ---- MCP 服务器清单 ----

fn server(name: &str, tool_count: usize) -> McpServerSummary {
    McpServerSummary {
        name: name.to_owned(),
        tool_count,
    }
}

#[test]
fn the_mcp_listing_names_each_connected_server_and_its_tool_count() {
    let text = render_mcp(&[server("filesystem", 16), server("time", 3)]);
    assert!(text.contains("已连接的 MCP 服务器"), "{text}");
    // 告诉模型这些服务器的工具在工具列表里的名称形式。
    assert!(text.contains("mcp__<服务器名>__"), "{text}");
    assert!(text.contains("- `filesystem`：16 个工具"), "{text}");
    assert!(text.contains("- `time`：3 个工具"), "{text}");
}

#[test]
fn a_server_without_tools_is_still_listed() {
    let text = render_mcp(&[server("empty", 0)]);
    assert!(text.contains("- `empty`：没有提供工具"), "{text}");
}

#[test]
fn nothing_is_rendered_without_connected_servers() {
    assert_eq!(render_mcp(&[]), "");
}

// ---- 子代理清单 ----

/// 在一个目录里写一份子代理定义。
fn agent(root: &Path, name: &str, frontmatter: &str) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join(format!("{name}.md")),
        format!("---\nname: {name}\n{frontmatter}---\nYou review code.\n"),
    )
    .unwrap();
}

/// 一个真实的子代理目录：内置定义，加上 `user` 的 `agents` 目录里的定义。
fn agent_catalogue(user: &Path) -> SubagentCatalogService {
    SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
        user.join("agents"),
        user.join("unused-project-agents"),
    )))
}

fn definition(name: &str, description: &str, source: AgentSource) -> AgentDefinition {
    AgentDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        source,
        path: String::new(),
        system_prompt: "You review code.".to_owned(),
        config: AgentConfig::default(),
    }
}

/// 插件管理登记来源时走的就是 `AgentProvider`。这里用一个最小的实现模拟
/// 一个启用的插件携带的子代理。
struct PluginSource(Vec<AgentDefinition>);

impl AgentProvider for PluginSource {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(self.0.clone())
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.0
            .iter()
            .find(|agent| agent.name == name)
            .cloned()
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn source(&self) -> AgentSource {
        AgentSource::Plugin
    }
}

#[test]
fn subagents_are_listed_under_their_exact_names() {
    let user = TempDir::new().unwrap();
    agent(
        &user.path().join("agents"),
        "reviewer",
        "description: Reviews a change.\n",
    );
    let entries = collect_agents(&agent_catalogue(user.path()));
    let listed = names(&entries);
    // 内置的子代理和本地的定义都从同一个目录取出。派发时按名称精确查找，
    // 所以名称原样保留，包括内置子代理的大写形式。
    for name in ["Explore", "Plan", "general-purpose", "reviewer"] {
        assert!(listed.contains(&name.to_owned()), "{listed:?}");
    }
    let mut sorted = listed.clone();
    sorted.sort();
    // 按名称排序：每一轮的内容稳定。
    assert_eq!(listed, sorted);
    let text = render_agents(&entries);
    assert!(text.contains("可用子代理"), "{text}");
    // 告诉模型怎样委托，以及名称区分大小写。
    assert!(text.contains("subagent_type"), "{text}");
    assert!(text.contains("区分大小写"), "{text}");
    assert!(text.contains("- `reviewer`: Reviews a change.\n"), "{text}");
    // 只列名称和描述，不列系统提示。
    assert!(!text.contains("You review code."), "{text}");
}

#[test]
fn a_definition_that_cannot_be_dispatched_is_not_listed() {
    let user = TempDir::new().unwrap();
    let agents = user.path().join("agents");
    agent(&agents, "reviewer", "description: Reviews a change.\n");
    // 只能作为主会话代理的定义不能作为子代理派发；两种角色都可以的照常列出。
    agent(
        &agents,
        "planner",
        "description: Runs as the main agent.\nmode: primary\n",
    );
    agent(
        &agents,
        "helper",
        "description: Works in either role.\nmode: all\n",
    );
    let listed = names(&collect_agents(&agent_catalogue(user.path())));
    assert!(listed.contains(&"reviewer".to_owned()), "{listed:?}");
    assert!(listed.contains(&"helper".to_owned()), "{listed:?}");
    assert!(!listed.contains(&"planner".to_owned()), "{listed:?}");
}

#[test]
fn subagent_descriptions_are_capped_and_the_listing_stays_within_its_budget() {
    let user = TempDir::new().unwrap();
    let long = "r".repeat(MAX_LISTING_DESC_CHARS + 50);
    for index in 0..40 {
        agent(
            &user.path().join("agents"),
            &format!("agent-{index:02}"),
            &format!("description: {long}\n"),
        );
    }
    let entries = collect_agents(&agent_catalogue(user.path()));
    // 名称不参与截断，子代理全部列出。
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.name.starts_with("agent-"))
            .count(),
        40
    );
    let total: usize = entries
        .iter()
        .map(|entry| entry.description.chars().count())
        .sum();
    assert!(total <= MAX_AGENT_LISTING_CHARS, "{total}");
    for entry in &entries {
        assert!(entry.description.chars().count() <= MAX_LISTING_DESC_CHARS);
    }
}

#[test]
fn a_registered_source_is_listed_until_it_is_unregistered() {
    let user = TempDir::new().unwrap();
    let catalogue = agent_catalogue(user.path());
    assert!(!names(&collect_agents(&catalogue)).contains(&"team-market:team-reviewer".to_owned()));
    // 插件携带的子代理由插件管理登记为目录的一个来源。
    let registration = catalogue.register_provider(Arc::new(PluginSource(vec![definition(
        "team-market:team-reviewer",
        "Reviews changes for the team.",
        AgentSource::Plugin,
    )])));
    let text = render_agents(&collect_agents(&catalogue));
    assert!(
        text.contains("- `team-market:team-reviewer`: Reviews changes for the team.\n"),
        "{text}"
    );
    // 插件停用或卸载时登记被丢弃，它的子代理随之消失。
    drop(registration);
    assert!(
        !names(&collect_agents(&catalogue)).contains(&"team-market:team-reviewer".to_owned()),
        "an unregistered source is no longer listed"
    );
}

#[test]
fn nothing_is_rendered_without_subagents() {
    assert_eq!(render_agents(&[]), "");
}
