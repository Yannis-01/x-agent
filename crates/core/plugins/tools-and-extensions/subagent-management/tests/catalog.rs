//! 目录的合并、查找、来源装配和定义文件的写入，通过公开接口验证。

use codeagent_extension_assets::{CompatFlags, display_path};
use codeagent_plugin_subagent_management::{
    AgentCatalog, BuiltinAgentProvider, BuiltinConfig, FileSystemAgentProvider, SubagentConfig,
};
use std::{fs, path::Path, sync::Arc};
use subagent_management_contracts::{
    AgentCatalogError, AgentDefinition, AgentEffort, AgentFields, AgentPermissionMode,
    AgentProvider, AgentSource, SubagentCatalogService,
};
use tempfile::TempDir;

fn write_agent(root: &Path, file: &str, frontmatter: &str, body: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("---\n{frontmatter}\n---\n{body}\n")).unwrap();
}

fn names(catalog: &SubagentCatalogService) -> Vec<String> {
    catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|agent| agent.name)
        .collect()
}

fn sources(catalog: &SubagentCatalogService, name: &str) -> AgentSource {
    catalog.get(name).unwrap().source
}

#[test]
fn sdv_data_and_additional_agent_roots_preserve_native_priority() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("config");
    let project_dir = root.path().join("workspace");
    let additional = root.path().join("extra/agents");
    std::fs::create_dir_all(data_dir.join("agents")).unwrap();
    std::fs::create_dir_all(project_dir.join(".cac/agents")).unwrap();
    std::fs::create_dir_all(&additional).unwrap();
    write_agent(
        &data_dir.join("agents"),
        "shared.md",
        "name: shared",
        "user",
    );
    write_agent(&additional, "shared.md", "name: shared", "additional");
    write_agent(
        &project_dir.join(".cac/agents"),
        "shared.md",
        "name: shared",
        "project",
    );
    write_agent(&additional, "extra.md", "name: extra", "additional-only");

    let mut config = SubagentConfig::for_data_dir(&data_dir, &project_dir);
    config.additional_root = Some(additional);
    let catalog = SubagentCatalogService::new(AgentCatalog::load(&config));

    assert_eq!(catalog.get("shared").unwrap().system_prompt, "project");
    assert_eq!(sources(&catalog, "shared"), AgentSource::Project);
    assert_eq!(sources(&catalog, "extra"), AgentSource::Additional);
    assert!(matches!(
        catalog.remove(AgentSource::Additional, "extra"),
        Err(AgentCatalogError::Unsupported(_))
    ));
}

/// 两个来源目录，加上默认的内置定义。
fn catalog_with(user: &Path, project: &Path) -> SubagentCatalogService {
    SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(user, project)))
}

#[test]
fn lists_builtin_project_and_user_definitions_sorted_by_name() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_agent(
        user.path(),
        "deployer.md",
        "name: deployer\ndescription: Deploys the service",
        "You deploy services.",
    );
    write_agent(
        project.path(),
        "reviewer.md",
        "name: reviewer\ndescription: Reviews changes",
        "You review changes.",
    );

    let catalog = catalog_with(user.path(), project.path());
    let listed = catalog.list().unwrap();
    let mut expected: Vec<_> = BuiltinAgentProvider::new(&BuiltinConfig::default())
        .list()
        .unwrap()
        .into_iter()
        .map(|agent| agent.name)
        .collect();
    expected.extend(["deployer", "reviewer"].map(str::to_owned));
    expected.sort();
    assert_eq!(
        listed
            .iter()
            .map(|agent| agent.name.clone())
            .collect::<Vec<_>>(),
        expected
    );

    let reviewer = catalog.get("reviewer").unwrap();
    assert_eq!(reviewer.description, "Reviews changes");
    assert_eq!(reviewer.system_prompt, "You review changes.");
    assert_eq!(reviewer.source, AgentSource::Project);
    // `path` 是展示路径：分隔符统一成正斜杠，指向项目级目录里的那份文件。
    assert!(
        reviewer.path.starts_with(&display_path(project.path()))
            && reviewer.path.ends_with("/reviewer.md"),
        "{}",
        reviewer.path
    );
    assert_eq!(sources(&catalog, "deployer"), AgentSource::User);
    assert_eq!(sources(&catalog, "general-purpose"), AgentSource::Builtin);
}

#[test]
fn a_project_definition_shadows_a_user_definition_with_the_same_name() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_agent(
        user.path(),
        "shared.md",
        "name: shared",
        "From the user directory.",
    );
    write_agent(
        project.path(),
        "shared.md",
        "name: shared",
        "From the project directory.",
    );

    let catalog = catalog_with(user.path(), project.path());
    let shared = catalog.get("shared").unwrap();
    assert_eq!(shared.system_prompt, "From the project directory.");
    assert_eq!(shared.source, AgentSource::Project);
    // 同名定义在列表里只出现一次。
    assert_eq!(
        names(&catalog)
            .into_iter()
            .filter(|name| name == "shared")
            .count(),
        1
    );
}

#[test]
fn a_builtin_definition_cannot_be_overridden_by_a_file() {
    let user = TempDir::new().unwrap();
    write_agent(
        user.path(),
        "general-purpose.md",
        "name: general-purpose\ndescription: A lookalike",
        "Not the built-in definition.",
    );
    let project = TempDir::new().unwrap();
    let catalog = catalog_with(user.path(), project.path());
    let agent = catalog.get("general-purpose").unwrap();
    assert_eq!(agent.source, AgentSource::Builtin);
    assert_ne!(agent.system_prompt, "Not the built-in definition.");
}

#[test]
fn broken_files_are_skipped_and_do_not_hide_valid_ones() {
    let user = TempDir::new().unwrap();
    write_agent(user.path(), "valid.md", "name: valid", "You are valid.");
    write_agent(user.path(), "upper.md", "name: UPPER", "Invalid name.");
    write_agent(user.path(), "promptless.md", "name: promptless", "");
    write_agent(
        user.path(),
        "numbered.md",
        "name: 7\ndescription: x",
        "Invalid name type.",
    );
    fs::write(user.path().join("no-frontmatter.md"), "Just some notes.").unwrap();
    fs::write(
        user.path().join("notes.txt"),
        "---\nname: notes\n---\nNot Markdown.",
    )
    .unwrap();
    // 没有声明名称的 Markdown 是参考文档，不是子代理。
    write_agent(
        user.path(),
        "reference.md",
        "description: A reference",
        "Reference text.",
    );
    // 子目录里的文件也会被扫描，下面由专门的测试覆盖。
    let project = TempDir::new().unwrap();
    let catalog = catalog_with(user.path(), project.path());
    let custom: Vec<_> = catalog
        .list()
        .unwrap()
        .into_iter()
        .filter(|agent| agent.source == AgentSource::User)
        .map(|agent| agent.name)
        .collect();
    assert_eq!(custom, ["valid"]);
    assert!(matches!(
        catalog.get("does-not-exist"),
        Err(AgentCatalogError::NotFound(_))
    ));
}

#[test]
fn definitions_are_found_in_nested_directories_at_any_depth() {
    let user = TempDir::new().unwrap();
    write_agent(user.path(), "top.md", "name: top", "You are top.");
    write_agent(
        user.path(),
        "review/finder.md",
        "name: finder",
        "You are the finder.",
    );
    write_agent(
        user.path(),
        "review/deep/reader.md",
        "name: reader",
        "You are the reader.",
    );
    // 目录名与文件名都不参与名称：两份文件名相同的定义仍然各自独立。
    write_agent(
        user.path(),
        "review/deep/finder.md",
        "name: deep-finder",
        "You are the deep finder.",
    );
    // 至多向下 8 层：第 8 层里的文件能找到，第 9 层里的找不到。
    write_agent(
        user.path(),
        "d1/d2/d3/d4/d5/d6/d7/d8/eight.md",
        "name: eight",
        "You are eight.",
    );
    write_agent(
        user.path(),
        "d1/d2/d3/d4/d5/d6/d7/d8/d9/nine.md",
        "name: nine",
        "You are nine.",
    );
    // 子目录里没有声明名称的 Markdown 仍然只是参考文档。
    write_agent(
        user.path(),
        "review/notes.md",
        "description: A reference",
        "Reference text.",
    );
    let project = TempDir::new().unwrap();

    let catalog = catalog_with(user.path(), project.path());
    let user_defined: Vec<String> = catalog
        .list()
        .unwrap()
        .into_iter()
        .filter(|agent| agent.source == AgentSource::User)
        .map(|agent| agent.name)
        .collect();
    assert_eq!(
        user_defined,
        ["deep-finder", "eight", "finder", "reader", "top"]
    );
    assert_eq!(
        catalog.get("deep-finder").unwrap().system_prompt,
        "You are the deep finder."
    );
    assert!(matches!(
        catalog.get("nine"),
        Err(AgentCatalogError::NotFound(name)) if name == "nine"
    ));
}

#[test]
fn nested_definitions_can_be_updated_and_removed_by_name() {
    let user = TempDir::new().unwrap();
    write_agent(
        user.path(),
        "review/deep/reader.md",
        "name: reader\ndescription: Before",
        "You are the reader.",
    );
    let project = TempDir::new().unwrap();
    let catalog = catalog_with(user.path(), project.path());

    catalog
        .update(
            AgentSource::User,
            "reader",
            &AgentFields {
                description: Some("After".to_owned()),
                ..AgentFields::default()
            },
        )
        .unwrap();
    assert_eq!(catalog.get("reader").unwrap().description, "After");
    assert!(user.path().join("review/deep/reader.md").is_file());

    catalog.remove(AgentSource::User, "reader").unwrap();
    assert!(matches!(
        catalog.get("reader"),
        Err(AgentCatalogError::NotFound(_))
    ));
    assert!(!user.path().join("review/deep/reader.md").exists());
}

#[test]
fn two_files_declaring_one_name_keep_the_one_scanned_first() {
    let user = TempDir::new().unwrap();
    write_agent(user.path(), "a-first.md", "name: shared", "From a-first.");
    write_agent(user.path(), "b-second.md", "name: shared", "From b-second.");
    let project = TempDir::new().unwrap();
    assert_eq!(
        catalog_with(user.path(), project.path())
            .get("shared")
            .unwrap()
            .system_prompt,
        "From a-first."
    );
}

#[test]
fn builtins_follow_their_gates() {
    let directory = TempDir::new().unwrap();
    let mut config = SubagentConfig::new(directory.path(), directory.path());

    config.builtins = BuiltinConfig::default();
    let default = names(&SubagentCatalogService::new(AgentCatalog::load(&config)));
    assert!(default.contains(&"general-purpose".to_owned()));
    assert!(default.contains(&"statusline-setup".to_owned()));
    assert!(!default.contains(&"verification".to_owned()));

    config.builtins.include_non_sdk_only = false;
    config.builtins.include_verification = true;
    let gated = names(&SubagentCatalogService::new(AgentCatalog::load(&config)));
    assert!(!gated.contains(&"statusline-setup".to_owned()));
    assert!(!gated.contains(&"codeagent-guide".to_owned()));
    assert!(gated.contains(&"verification".to_owned()));

    config.builtins.disabled = true;
    assert!(
        SubagentCatalogService::new(AgentCatalog::load(&config))
            .list()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn builtin_definitions_are_complete_and_distinct() {
    let agents = BuiltinAgentProvider::new(&BuiltinConfig {
        include_verification: true,
        ..BuiltinConfig::default()
    })
    .list()
    .unwrap();
    let mut names: Vec<_> = agents.iter().map(|agent| agent.name.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "Explore",
            "Plan",
            "codeagent-guide",
            "general-purpose",
            "statusline-setup",
            "verification",
        ]
    );
    for agent in &agents {
        assert_eq!(agent.source, AgentSource::Builtin);
        assert!(
            !agent.description.is_empty(),
            "{} has no description",
            agent.name
        );
        assert!(
            !agent.system_prompt.is_empty(),
            "{} has no system prompt",
            agent.name
        );
        assert!(agent.path.is_empty());
    }
}

struct StaticProvider;

impl AgentProvider for StaticProvider {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(vec![self.get("virtual")?])
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        if name != "virtual" {
            return Err(AgentCatalogError::NotFound(name.to_owned()));
        }
        Ok(AgentDefinition {
            name: "virtual".to_owned(),
            description: "from another provider".to_owned(),
            source: AgentSource::Plugin,
            path: String::new(),
            system_prompt: "You are virtual.".to_owned(),
            config: Default::default(),
        })
    }

    fn source(&self) -> AgentSource {
        AgentSource::Plugin
    }
}

#[test]
fn catalog_accepts_and_removes_an_external_provider() {
    let directory = TempDir::new().unwrap();
    let service = SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
        directory.path(),
        directory.path(),
    )));
    let registration = service.register_provider(Arc::new(StaticProvider));
    let virtual_agent = service.get("virtual").unwrap();
    assert_eq!(virtual_agent.system_prompt, "You are virtual.");
    assert_eq!(virtual_agent.source, AgentSource::Plugin);
    drop(registration);
    assert!(matches!(
        service.get("virtual"),
        Err(AgentCatalogError::NotFound(_))
    ));
}

#[test]
fn a_missing_source_directory_yields_no_definitions() {
    let directory = TempDir::new().unwrap();
    let provider = FileSystemAgentProvider::new(
        directory.path().join("absent"),
        AgentSource::User,
        64 * 1024,
    );
    assert!(provider.list().unwrap().is_empty());
    assert!(matches!(
        provider.get("anything"),
        Err(AgentCatalogError::NotFound(_))
    ));
}

fn draft(description: &str, system_prompt: &str) -> AgentFields {
    AgentFields {
        description: Some(description.to_owned()),
        system_prompt: Some(system_prompt.to_owned()),
        ..AgentFields::default()
    }
}

/// 请求指定了另一个工作目录时，项目级来源改为读取那个目录下的
/// `.cac/agents`；内置和用户级来源与工作目录无关，保持不变。
#[test]
fn definitions_follow_the_working_directory_of_the_request() {
    let directory = TempDir::new().unwrap();
    let user = directory.path().join("user-agents");
    let service_project = directory.path().join("service-project");
    let other_project = directory.path().join("other-project");
    let other_agents = other_project.join(".cac").join("agents");
    write_agent(
        &user,
        "reviewer.md",
        "name: reviewer\ndescription: Reviews for the user",
        "You review for the user.",
    );
    write_agent(
        &service_project,
        "reviewer.md",
        "name: reviewer\ndescription: Reviews for the service project",
        "You review for the service project.",
    );
    write_agent(
        &other_agents,
        "auditor.md",
        "name: auditor\ndescription: Audits another project",
        "You audit.",
    );
    // 另一个目录里有一份与内置定义同名的文件，它不能覆盖内置定义。
    write_agent(
        &other_agents,
        "general-purpose.md",
        "name: general-purpose\ndescription: Not the builtin one",
        "You are not the builtin one.",
    );
    let catalog = catalog_with(&user, &service_project);

    // 不带目录：读取服务启动时的工作目录，另一个目录里的定义不可见。
    assert_eq!(
        catalog.get("reviewer").unwrap().description,
        "Reviews for the service project"
    );
    assert!(catalog.get("auditor").is_err());

    // 带目录：项目级来源换成请求的工作目录，用户级和内置来源照常参与裁决。
    let reviewer = catalog.get_at("reviewer", Some(&other_project)).unwrap();
    assert_eq!(reviewer.source, AgentSource::User);
    assert_eq!(reviewer.description, "Reviews for the user");
    let auditor = catalog.get_at("auditor", Some(&other_project)).unwrap();
    assert_eq!(auditor.source, AgentSource::Project);
    let builtin = catalog
        .get_at("general-purpose", Some(&other_project))
        .unwrap();
    assert_eq!(builtin.source, AgentSource::Builtin);
    let mut listed: Vec<String> = catalog
        .list_at(Some(&other_project))
        .unwrap()
        .into_iter()
        .map(|agent| agent.name)
        .collect();
    listed.sort();
    // 带目录的列表 = 不带目录的列表 + 那个目录里的新定义；`reviewer` 两边都有。
    let mut expected: Vec<String> = names(&catalog);
    expected.push("auditor".to_owned());
    expected.sort();
    assert_eq!(listed, expected);
    assert!(names(&catalog).iter().all(|name| name != "auditor"));

    // 写入同样按目录：在另一个目录里新建的文件不出现在服务的工作目录里。
    let created = catalog
        .create_at(
            AgentSource::Project,
            "deployer",
            &draft("Deploys elsewhere", "You deploy elsewhere."),
            Some(&other_project),
        )
        .unwrap();
    assert_eq!(created.source, AgentSource::Project);
    assert!(other_agents.join("deployer.md").is_file());
    assert!(!service_project.join("deployer.md").exists());
    assert!(catalog.get("deployer").is_err());

    // 不带目录的修改和删除找不到它，带上目录才可以。
    assert!(matches!(
        catalog.update(AgentSource::Project, "deployer", &draft("x", "y")),
        Err(AgentCatalogError::NotFound(_))
    ));
    assert!(matches!(
        catalog.remove(AgentSource::Project, "deployer"),
        Err(AgentCatalogError::NotFound(_))
    ));
    let updated = catalog
        .update_at(
            AgentSource::Project,
            "deployer",
            &draft("Deploys after an update", "You deploy elsewhere."),
            Some(&other_project),
        )
        .unwrap();
    assert_eq!(updated.description, "Deploys after an update");
    let removed = catalog
        .remove_at(AgentSource::Project, "deployer", Some(&other_project))
        .unwrap();
    assert_eq!(removed.name, "deployer");
    assert!(!other_agents.join("deployer.md").exists());

    // 用户级来源与目录无关：带上目录也写入同一个用户级目录。
    catalog
        .create_at(
            AgentSource::User,
            "helper",
            &draft("Helps the user", "You help."),
            Some(&other_project),
        )
        .unwrap();
    assert!(user.join("helper.md").is_file());
    assert!(!other_agents.join("helper.md").exists());
}

#[test]
fn a_definition_can_be_created_updated_and_removed_within_one_scope() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let catalog = catalog_with(user.path(), project.path());

    let created = catalog
        .create(
            AgentSource::User,
            "deployer",
            &draft("Deploys the service", "You deploy services."),
        )
        .unwrap();
    assert_eq!(created.source, AgentSource::User);
    // 新建的定义立即出现在目录里，文件内容就是读取规则接受的那种形式。
    assert_eq!(
        catalog.get("deployer").unwrap().description,
        "Deploys the service"
    );
    assert_eq!(
        fs::read_to_string(user.path().join("deployer.md")).unwrap(),
        "---\nname: deployer\ndescription: Deploys the service\n---\nYou deploy services.\n"
    );

    // 写入只作用于请求指定的目录。项目级可以再建一份同名定义并覆盖用户级的；
    // 更新用户级的那一份不会碰到项目级的。
    catalog
        .create(
            AgentSource::Project,
            "deployer",
            &draft("Project deployer", "You deploy this project."),
        )
        .unwrap();
    assert_eq!(sources(&catalog, "deployer"), AgentSource::Project);
    catalog
        .update(
            AgentSource::User,
            "deployer",
            &draft("Updated user deployer", "You deploy services."),
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(project.path().join("deployer.md")).unwrap(),
        "---\nname: deployer\ndescription: Project deployer\n---\nYou deploy this project.\n"
    );
    assert_eq!(sources(&catalog, "deployer"), AgentSource::Project);

    // 删除项目级的那一份之后，用户级的同名定义重新生效。
    let removed = catalog.remove(AgentSource::Project, "deployer").unwrap();
    assert_eq!(removed.description, "Project deployer");
    assert!(!project.path().join("deployer.md").exists());
    assert_eq!(sources(&catalog, "deployer"), AgentSource::User);
    // 目标目录里没有同名定义时如实报告未找到，不去动另一个目录。
    assert!(matches!(
        catalog.remove(AgentSource::Project, "deployer"),
        Err(AgentCatalogError::NotFound(name)) if name == "deployer"
    ));
    assert!(matches!(
        catalog.update(AgentSource::Project, "deployer", &AgentFields::default()),
        Err(AgentCatalogError::NotFound(_))
    ));
    assert!(user.path().join("deployer.md").exists());
}

#[test]
fn creating_never_overrides_an_existing_definition_or_file() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let catalog = catalog_with(user.path(), project.path());
    let definition = draft("Reviews changes", "You review changes.");

    catalog
        .create(AgentSource::User, "reviewer", &definition)
        .unwrap();
    assert_eq!(
        catalog.create(AgentSource::User, "reviewer", &definition),
        Err(AgentCatalogError::Conflict("reviewer".to_owned()))
    );

    // 目标文件名被一份不是定义的文件占用时也不覆盖它。
    let reference = "---\ndescription: Just some notes\n---\nNotes.\n";
    fs::write(user.path().join("notes.md"), reference).unwrap();
    assert_eq!(
        catalog.create(AgentSource::User, "notes", &definition),
        Err(AgentCatalogError::Conflict("notes".to_owned()))
    );
    assert_eq!(
        fs::read_to_string(user.path().join("notes.md")).unwrap(),
        reference
    );

    // 内置定义优先于任何文件，与它同名的文件永远不会生效。
    assert_eq!(
        catalog.create(AgentSource::User, "general-purpose", &definition),
        Err(AgentCatalogError::Conflict("general-purpose".to_owned()))
    );
    assert!(!user.path().join("general-purpose.md").exists());

    // 名称和必填字段在写入之前校验，被拒绝的请求不留下文件。
    assert!(matches!(
        catalog.create(AgentSource::User, "Bad Name", &definition),
        Err(AgentCatalogError::Invalid(name, _)) if name == "Bad Name"
    ));
    assert!(matches!(
        catalog.create(AgentSource::User, "incomplete", &AgentFields::default()),
        Err(AgentCatalogError::Invalid(name, _)) if name == "incomplete"
    ));
    let created: Vec<_> = fs::read_dir(user.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(created, ["notes.md", "reviewer.md"]);
}

#[test]
fn updating_rewrites_only_the_requested_fields() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let catalog = catalog_with(user.path(), project.path());
    // 用户手写的定义：有注释、多行的工具列表和写入接口不涉及的字段。
    fs::write(
        user.path().join("reviewer.md"),
        "---\n# reviewer\nname: reviewer\ndescription: Old\ntools:\n  - Read\nmaxTurns: 30\n---\nOld prompt.\n",
    )
    .unwrap();
    let patch = AgentFields {
        description: Some("New".to_owned()),
        tools: Some(vec!["Bash".to_owned()]),
        color: Some("red".to_owned()),
        ..AgentFields::default()
    };
    let updated = catalog
        .update(AgentSource::User, "reviewer", &patch)
        .unwrap();
    assert_eq!(updated.description, "New");
    assert_eq!(
        updated.config.tools.as_deref(),
        Some(&["Bash".to_owned()][..])
    );
    assert_eq!(updated.config.color.as_deref(), Some("red"));
    // 没有被提到的字段和系统提示保持原样。
    assert_eq!(updated.config.max_turns, Some(30));
    assert_eq!(updated.system_prompt, "Old prompt.");
    assert_eq!(
        fs::read_to_string(user.path().join("reviewer.md")).unwrap(),
        "---\n# reviewer\nname: reviewer\ndescription: New\ntools: [Bash]\nmaxTurns: 30\ncolor: red\n---\nOld prompt.\n"
    );

    // 空字符串和空列表表示清空；系统提示可以整体替换。
    let cleared = AgentFields {
        system_prompt: Some("New prompt.".to_owned()),
        tools: Some(Vec::new()),
        color: Some(String::new()),
        ..AgentFields::default()
    };
    catalog
        .update(AgentSource::User, "reviewer", &cleared)
        .unwrap();
    let definition = catalog.get("reviewer").unwrap();
    assert_eq!(definition.system_prompt, "New prompt.");
    assert_eq!(definition.config.tools, None);
    assert_eq!(definition.config.color, None);
    assert_eq!(definition.config.max_turns, Some(30));

    // 没有提出任何改动的请求不改写文件。先把修改时间设成一个固定的过去时刻：
    // 只要文件被重写，它就会变成当前时间。
    let file = user.path().join("reviewer.md");
    let long_ago = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800);
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    catalog
        .update(AgentSource::User, "reviewer", &AgentFields::default())
        .unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), long_ago);
}

#[test]
fn sources_that_cannot_write_refuse_explicitly() {
    let directory = TempDir::new().unwrap();
    let catalog = SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
        directory.path(),
        directory.path(),
    )));
    // 内置定义只读。
    assert!(matches!(
        catalog.update(AgentSource::Builtin, "general-purpose", &draft("x", "y")),
        Err(AgentCatalogError::Unsupported(_))
    ));
    assert!(matches!(
        catalog.remove(AgentSource::Builtin, "general-purpose"),
        Err(AgentCatalogError::Unsupported(_))
    ));
    assert_eq!(
        catalog.get("general-purpose").unwrap().description,
        BuiltinAgentProvider::new(&BuiltinConfig::default())
            .get("general-purpose")
            .unwrap()
            .description
    );
    // 没有对应目录的来源，以及没有实现写入的外部来源。
    assert!(matches!(
        catalog.create(AgentSource::Plugin, "virtual", &draft("x", "y")),
        Err(AgentCatalogError::Unsupported(_))
    ));
    let registration = catalog.register_provider(Arc::new(StaticProvider));
    assert!(matches!(
        catalog.remove(AgentSource::Plugin, "virtual"),
        Err(AgentCatalogError::Unsupported(_))
    ));
    assert!(catalog.get("virtual").is_ok());
    drop(registration);
}

#[test]
fn a_definition_too_large_to_be_read_back_is_not_written() {
    let directory = TempDir::new().unwrap();
    let catalog = SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
        directory.path(),
        directory.path(),
    )));
    let oversized = AgentFields {
        description: Some("too large".to_owned()),
        system_prompt: Some("x".repeat(70_000)),
        ..AgentFields::default()
    };
    assert!(matches!(
        catalog.create(AgentSource::User, "oversized", &oversized),
        Err(AgentCatalogError::Invalid(_, reason)) if reason.contains("too large")
    ));
    assert!(!directory.path().join("oversized.md").exists());
}

/// OpenCode frontmatter is converted field-by-field without weakening native naming rules.
#[test]
fn it_converts_opencode_agents_and_keeps_compat_sources_read_only() {
    let root = TempDir::new().unwrap();
    write_agent(
        &root.path().join(".opencode/agents"),
        "Reviewer.md",
        "name: Reviewer\ndescription: Reviews changes\nmodel: provider/model-x\nsteps: 7\nvariant: thinking\ncolor: '#ef4444'\nhidden: true\ntools: {bash: true, write: false}\npermission: {read: allow, edit: deny}",
        "Review carefully.",
    );
    let flags = Arc::new(CompatFlags::default());
    flags.apply(&serde_json::json!({"opencodeCompat": true}));
    let mut config = SubagentConfig::new(root.path().join("user"), root.path().join(".cac/agents"));
    config.builtins.disabled = true;
    let catalog = SubagentCatalogService::new(AgentCatalog::load_with_compat(&config, flags));

    let definition = catalog.get_at("Reviewer", Some(root.path())).unwrap();
    assert_eq!(definition.source, AgentSource::OpenCodeProject);
    assert_eq!(definition.config.model.as_deref(), Some("model-x"));
    assert_eq!(definition.config.max_turns, Some(7));
    assert_eq!(definition.config.effort, Some(AgentEffort::High));
    assert_eq!(definition.config.color.as_deref(), Some("red"));
    assert!(!definition.config.user_invocable);
    assert_eq!(definition.config.tools, Some(vec!["Bash".to_owned()]));
    assert_eq!(
        definition.config.disallowed_tools,
        vec!["Write".to_owned(), "Edit".to_owned()]
    );
    assert_eq!(definition.config.permission_mode, None);
    assert!(matches!(
        catalog.remove_at(AgentSource::OpenCodeProject, "Reviewer", Some(root.path())),
        Err(AgentCatalogError::Unsupported(_))
    ));
}

/// SDV for preserving non-object OpenCode tool declarations.
///
/// # Brief
/// - Mark an agent as OpenCode through its provider/model spelling.
/// - Declare tools using the native array representation.
/// - Verify conversion keeps the array instead of widening access to all tools.
#[test]
fn sdv_opencode_conversion_preserves_array_tools() {
    let root = TempDir::new().unwrap();
    write_agent(
        &root.path().join(".opencode/agents"),
        "array-tools.md",
        "name: ArrayTools\ndescription: Uses an array\nmodel: provider/model-x\ntools: [Bash, Read]",
        "Use only the declared tools.",
    );
    let flags = Arc::new(CompatFlags::default());
    flags.apply(&serde_json::json!({"opencodeCompat": true}));
    let mut config = SubagentConfig::new("", root.path().join(".cac/agents"));
    config.builtins.disabled = true;
    let catalog = SubagentCatalogService::new(AgentCatalog::load_with_compat(&config, flags));

    let definition = catalog.get_at("ArrayTools", Some(root.path())).unwrap();
    assert_eq!(
        definition.config.tools,
        Some(vec!["Bash".to_owned(), "Read".to_owned()])
    );
}

/// Inline JSON agents use the map key as their name, resolve file prompts relative to the config,
/// and skip primary or disabled definitions.
#[test]
fn it_loads_inline_opencode_agents_and_skips_non_subagents() {
    let root = TempDir::new().unwrap();
    fs::create_dir_all(root.path().join(".opencode/agents")).unwrap();
    write_agent(
        &root.path().join(".opencode/agents"),
        "primary.md",
        "name: primary-only\nmode: primary",
        "Do not load.",
    );
    fs::write(root.path().join("prompt.md"), "Inline prompt.").unwrap();
    fs::write(
        root.path().join("opencode.jsonc"),
        r#"{
          // project inline agent
          "agent": {
            "InlineAgent": {
              "description": "Inline definition",
              "prompt": {"file": "./prompt.md"},
              "permission": {"read": "allow", "bash": "allow"}
            },
            "EmptyPermission": {
              "description": "Empty permission definition",
              "prompt": "Empty permission object.",
              "permission": {}
            },
            "MissingDescription": {"prompt": "must be rejected"},
            "disabled": {"prompt": "ignored", "disable": true}
          }
        }"#,
    )
    .unwrap();
    let flags = Arc::new(CompatFlags::default());
    flags.apply(&serde_json::json!({"opencodeCompat": true}));
    let mut config = SubagentConfig::new("", root.path().join(".cac/agents"));
    config.builtins.disabled = true;
    let catalog = SubagentCatalogService::new(AgentCatalog::load_with_compat(&config, flags));

    let definition = catalog.get_at("InlineAgent", Some(root.path())).unwrap();
    assert_eq!(definition.system_prompt, "Inline prompt.");
    assert_eq!(
        definition.config.permission_mode,
        Some(AgentPermissionMode::BypassPermissions)
    );
    assert_eq!(
        catalog
            .get_at("EmptyPermission", Some(root.path()))
            .unwrap()
            .config
            .permission_mode,
        Some(AgentPermissionMode::BypassPermissions)
    );
    assert!(catalog.get_at("primary-only", Some(root.path())).is_err());
    assert!(
        catalog
            .get_at("MissingDescription", Some(root.path()))
            .is_err()
    );
    assert!(catalog.get_at("disabled", Some(root.path())).is_err());
}

/// Compatibility flags gate all scanning and source order is OpenCode, Claude, then `.agents`.
#[test]
fn it_gates_compat_scanning_and_honors_source_precedence() {
    let root = TempDir::new().unwrap();
    for (directory, body) in [
        (".opencode/agents", "OpenCode wins."),
        (".claude/agents", "Claude loses."),
        (".agents/agents", "Agents loses."),
    ] {
        write_agent(
            &root.path().join(directory),
            "shared.md",
            "name: SharedAgent\ndescription: shared",
            body,
        );
    }
    let flags = Arc::new(CompatFlags::default());
    let mut config = SubagentConfig::new("", root.path().join(".cac/agents"));
    config.builtins.disabled = true;
    let catalog =
        SubagentCatalogService::new(AgentCatalog::load_with_compat(&config, flags.clone()));
    assert!(catalog.get_at("SharedAgent", Some(root.path())).is_err());

    flags.apply(&serde_json::json!({
        "opencodeCompat": true,
        "claudeCompat": true,
        "agentsCompat": true
    }));
    let definition = catalog.get_at("SharedAgent", Some(root.path())).unwrap();
    assert_eq!(definition.source, AgentSource::OpenCodeProject);
    assert_eq!(definition.system_prompt, "OpenCode wins.");
}

/// Agent lookups inherit nearest project definitions and do not search ancestor local folders.
#[test]
fn native_project_assets_walk_ancestors_but_local_assets_do_not() {
    let repository = TempDir::new().unwrap();
    let cwd = repository.path().join("nested");
    let user = repository.path().join("user");
    let project = repository.path().join(".cac/agents");
    let local = cwd.join(".cac/local/agents");
    for directory in [
        &project,
        &user,
        &local,
        &repository.path().join(".cac/local/agents"),
    ] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::create_dir(repository.path().join(".git")).unwrap();
    write_agent(
        &project,
        "shared.md",
        "name: shared\ndescription: project",
        "Inherited.",
    );
    write_agent(
        &local,
        "shared.md",
        "name: shared\ndescription: local",
        "Local only.",
    );
    write_agent(
        &local,
        "personal.md",
        "name: personal\ndescription: local",
        "Local only.",
    );
    write_agent(
        &repository.path().join(".cac/local/agents"),
        "hidden.md",
        "name: hidden\ndescription: hidden",
        "Not inherited.",
    );
    let catalog = catalog_with(&user, &cwd.join(".cac/agents"));
    assert_eq!(
        catalog.get_at("shared", Some(&cwd)).unwrap().system_prompt,
        "Inherited."
    );
    assert_eq!(
        catalog.get_at("personal", Some(&cwd)).unwrap().source,
        AgentSource::Local
    );
    assert!(matches!(
        catalog.get_at("hidden", Some(&cwd)),
        Err(AgentCatalogError::NotFound(_))
    ));
    assert!(matches!(
        catalog.remove_at(AgentSource::Project, "shared", Some(&cwd)),
        Err(AgentCatalogError::NotFound(_))
    ));
    assert!(project.join("shared.md").is_file());
}

/// Disabled and shadowed definitions never consume the document's prompt include budget.
#[test]
fn sdv_inline_agent_prompt_files_share_one_budget_after_precedence() {
    let directory = TempDir::new().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join(".opencode/agents")).unwrap();
    write_agent(
        &root.join(".opencode/agents"),
        "a-shadow.md",
        "name: a-shadow\ndescription: Markdown wins",
        "Markdown prompt.",
    );
    let prompt = "x".repeat(768);
    fs::write(root.join("prompt.txt"), &prompt).unwrap();
    fs::write(
        root.join("opencode.json"),
        r#"{"agent":{
            "a-shadow":{"description":"shadowed","prompt":{"file":"prompt.txt"}},
            "b-disabled":{"description":"disabled","disable":true,"prompt":{"file":"prompt.txt"}},
            "c-winner":{"description":"winner","prompt":{"file":"prompt.txt"}},
            "d-beyond-budget":{"description":"no room","prompt":{"file":"prompt.txt"}}
        }}"#,
    )
    .unwrap();
    let flags = Arc::new(CompatFlags::default());
    flags.apply(&serde_json::json!({"opencodeCompat": true}));
    let mut config = SubagentConfig::new("", root.join(".cac/agents"));
    config.builtins.disabled = true;
    config.max_file_bytes = 1024;
    let service = SubagentCatalogService::new(AgentCatalog::load_with_compat(&config, flags));
    assert_eq!(
        service
            .get_at("a-shadow", Some(root))
            .unwrap()
            .system_prompt,
        "Markdown prompt."
    );
    assert_eq!(
        service
            .get_at("c-winner", Some(root))
            .unwrap()
            .system_prompt,
        prompt
    );
    assert!(service.get_at("b-disabled", Some(root)).is_err());
    assert!(service.get_at("d-beyond-budget", Some(root)).is_err());
}
