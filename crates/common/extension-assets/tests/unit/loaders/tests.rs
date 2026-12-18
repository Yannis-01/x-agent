//! 技能目录和命令目录扫描的单元测试。

use crate::loaders::{LoadedCommand, LoadedSkill, scan_commands, scan_skills};
use crate::{DEFAULT_MAX_FILE_BYTES, Policy, RunContext, Shell};
use std::{fs, path::Path};
use tempfile::TempDir;

/// 在 `root` 下写一个文件，自动创建中间目录。`frontmatter` 为空时写出的文件
/// 没有文件头。
fn write(root: &Path, relative: &str, frontmatter: &str, body: &str) {
    let file = root.join(relative);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let content = if frontmatter.is_empty() {
        body.to_owned()
    } else {
        format!("---\n{frontmatter}---\n{body}")
    };
    fs::write(file, content).unwrap();
}

/// 展示用的路径：目录分隔符统一成正斜杠。
fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 扫描到的技能名称，按扫描顺序排列。
fn skill_names(root: &Path) -> Vec<String> {
    scan_skills(root, DEFAULT_MAX_FILE_BYTES)
        .into_iter()
        .map(|skill| skill.name)
        .collect()
}

/// 扫描到的命令名称，按扫描顺序排列。
fn command_names(root: &Path) -> Vec<String> {
    scan_commands(root, DEFAULT_MAX_FILE_BYTES)
        .into_iter()
        .map(|command| command.name)
        .collect()
}

/// 按名称取一份技能；没有加载到时让测试失败，并列出实际加载到的技能。
fn skill<'a>(skills: &'a [LoadedSkill], name: &str) -> &'a LoadedSkill {
    skills
        .iter()
        .find(|skill| skill.name == name)
        .unwrap_or_else(|| panic!("{name:?} was not loaded: {skills:?}"))
}

/// 按名称取一份命令；没有加载到时让测试失败，并列出实际加载到的命令。
fn command<'a>(commands: &'a [LoadedCommand], name: &str) -> &'a LoadedCommand {
    commands
        .iter()
        .find(|command| command.name == name)
        .unwrap_or_else(|| panic!("{name:?} was not loaded: {commands:?}"))
}

#[test]
fn a_directory_with_a_skill_file_is_a_bundle_skill() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        "deploy/SKILL.md",
        "name: deploy\ndescription: Ship a release\nversion: 3\nwhen-to-use: before a release\n",
        "\n# Deploy\n\nShip it.\n\n",
    );
    let skills = scan_skills(root.path(), DEFAULT_MAX_FILE_BYTES);
    assert_eq!(skill_names(root.path()), ["deploy"]);

    let deploy = skill(&skills, "deploy");
    assert_eq!(deploy.description, "Ship a release");
    assert_eq!(deploy.version.as_deref(), Some("3"));
    assert_eq!(deploy.when_to_use.as_deref(), Some("before a release"));
    // 正文是结束标记之后的内容，首尾空白已去掉。
    assert_eq!(deploy.content, "# Deploy\n\nShip it.");
    assert!(deploy.is_bundle);
    assert_eq!(deploy.directory, root.path().join("deploy"));
    assert_eq!(
        deploy.native_path,
        root.path().join("deploy").join("SKILL.md")
    );
    assert_eq!(
        deploy.path,
        display(&root.path().join("deploy").join("SKILL.md"))
    );
}

#[test]
fn a_markdown_file_is_a_single_file_skill() {
    let root = TempDir::new().unwrap();
    // 没有写 `name` 时取文件名。
    write(
        root.path(),
        "notes.md",
        "description: Take notes\n",
        "Write it down.",
    );
    // 顶层的技能可以用文件头里的 `name` 覆盖由文件名得到的名称。
    write(
        root.path(),
        "draft.md",
        "name: final-draft\ndescription: The final draft\n",
        "Body.",
    );
    // 根目录下直接放置的 `SKILL.md` 也是单文件技能：形态由文件系统判定，
    // 不能按文件名把它当成目录形式的技能。
    write(
        root.path(),
        "SKILL.md",
        "description: A root note\n",
        "Body.",
    );
    assert_eq!(skill_names(root.path()), ["SKILL", "final-draft", "notes"]);

    let skills = scan_skills(root.path(), DEFAULT_MAX_FILE_BYTES);
    let notes = skill(&skills, "notes");
    assert!(!notes.is_bundle);
    assert_eq!(notes.description, "Take notes");
    assert_eq!(notes.content, "Write it down.");
    assert_eq!(notes.directory, root.path().to_path_buf());
    assert_eq!(notes.native_path, root.path().join("notes.md"));
    assert_eq!(notes.path, display(&root.path().join("notes.md")));

    // `name` 只改变名称，文件还是原来那一个。
    assert_eq!(
        skill(&skills, "final-draft").native_path,
        root.path().join("draft.md")
    );

    let root_note = skill(&skills, "SKILL");
    assert!(!root_note.is_bundle);
    assert_eq!(root_note.native_path, root.path().join("SKILL.md"));
    assert_eq!(root_note.directory, root.path().to_path_buf());
}

#[test]
fn skills_in_nested_directories_take_a_name_joined_with_colons() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        "docs/api/SKILL.md",
        "name: ignored\ndescription: The API\n",
        "Document the API.",
    );
    write(
        root.path(),
        "docs/style.md",
        "description: Style\n",
        "Write with style.",
    );
    // 含有 `SKILL.md` 的目录是一个技能，不再在它里面寻找更多的技能。
    write(
        root.path(),
        "team/SKILL.md",
        "description: A team\n",
        "Team.",
    );
    write(
        root.path(),
        "team/references/SKILL.md",
        "description: Not a skill\n",
        "Reference.",
    );
    // 命名空间目录至多向下 4 层：`w/x/y/z/v/SKILL.md` 能找到，再深一层的找不到。
    write(
        root.path(),
        "w/x/y/z/v/SKILL.md",
        "description: Five segments\n",
        "Body.",
    );
    write(
        root.path(),
        "p/q/r/s/t/u/SKILL.md",
        "description: Six segments\n",
        "Body.",
    );

    assert_eq!(
        skill_names(root.path()),
        ["docs:api", "docs:style", "team", "w:x:y:z:v"]
    );

    let skills = scan_skills(root.path(), DEFAULT_MAX_FILE_BYTES);
    // 位于嵌套子目录中的目录形式技能以目录层级为名称，文件头里的 `name` 不
    // 覆盖它。
    let api = skill(&skills, "docs:api");
    assert!(api.is_bundle);
    assert_eq!(api.description, "The API");
    assert_eq!(api.directory, root.path().join("docs").join("api"));
    assert_eq!(
        api.native_path,
        root.path().join("docs").join("api").join("SKILL.md")
    );
    assert_eq!(
        api.path,
        display(&root.path().join("docs").join("api").join("SKILL.md"))
    );
    // 嵌套的单文件技能同样带命名空间，所在目录是它自己的上一级。
    let style = skill(&skills, "docs:style");
    assert!(!style.is_bundle);
    assert_eq!(style.directory, root.path().join("docs"));
    assert_eq!(style.native_path, root.path().join("docs").join("style.md"));
}

#[test]
fn files_that_are_not_usable_skills_are_skipped() {
    let root = TempDir::new().unwrap();
    // 没有 frontmatter 的文件可能是说明或参考文档，不是技能。
    write(
        root.path(),
        "plain.md",
        "",
        "# Just notes\n\nNo frontmatter here.\n",
    );
    // 有文件头但没有正文。
    write(
        root.path(),
        "empty.md",
        "description: Nothing follows\n",
        "  \n\n",
    );
    // 文件头不是合法的 YAML。
    write(root.path(), "broken.md", "description: [\n", "Body.");
    // 不是 Markdown 的文件不读取。
    write(
        root.path(),
        "notes.txt",
        "description: Not Markdown\n",
        "Body.",
    );
    // 由文件名得到的名称不合法。
    write(
        root.path(),
        "bad name.md",
        "description: Bad name\n",
        "Body.",
    );
    // 文件头里声明的名称不合法。
    write(
        root.path(),
        "renamed.md",
        "name: not valid\ndescription: Bad declared name\n",
        "Body.",
    );
    write(root.path(), "good.md", "description: Good\n", "Body.");

    assert_eq!(skill_names(root.path()), ["good"]);
}

#[test]
fn a_root_that_cannot_be_read_yields_nothing() {
    let root = TempDir::new().unwrap();
    let missing = root.path().join("missing");
    assert!(scan_skills(&missing, DEFAULT_MAX_FILE_BYTES).is_empty());
    assert!(scan_commands(&missing, DEFAULT_MAX_FILE_BYTES).is_empty());
    // 目录存在但是空的。
    assert!(scan_skills(root.path(), DEFAULT_MAX_FILE_BYTES).is_empty());
    assert!(scan_commands(root.path(), DEFAULT_MAX_FILE_BYTES).is_empty());
}

#[test]
fn the_description_falls_back_to_the_first_line_of_the_body() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        "deploy.md",
        "name: deploy\n",
        "\n#  Deploy the service  \n\nSteps follow.\n",
    );
    write(
        root.path(),
        "long.md",
        "name: long\n",
        &format!("{}\nMore.", "x".repeat(600)),
    );
    write(
        root.path(),
        "fix.md",
        "allowed-tools: Read\n",
        "# Fix an issue\n\nRun the checks.",
    );

    let skills = scan_skills(root.path(), DEFAULT_MAX_FILE_BYTES);
    // 取正文的第一行非空内容，去掉行首的 `#` 和首尾空白。
    assert_eq!(skill(&skills, "deploy").description, "Deploy the service");
    // 至多保留 500 个字符。
    let long = skill(&skills, "long");
    assert_eq!(long.description.chars().count(), 500);
    assert!(long.description.starts_with("xxx"));

    let commands = scan_commands(root.path(), DEFAULT_MAX_FILE_BYTES);
    assert_eq!(command(&commands, "fix").description, "Fix an issue");
}

#[test]
fn commands_take_their_name_from_the_path_joined_with_colons() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        "review.md",
        "description: Review a change\nname: Code review\n",
        "Review $branch.",
    );
    write(
        root.path(),
        "team/fix.md",
        "description: Fix an issue\n",
        "Fix it.",
    );
    write(
        root.path(),
        "team/deep/nested.md",
        "description: Nested\n",
        "Body.",
    );
    // 命令目录至多向下 8 层：第 8 层里的文件能找到，第 9 层里的找不到。
    write(
        root.path(),
        "d1/d2/d3/d4/d5/d6/d7/d8/cmd.md",
        "description: Deep\n",
        "Body.",
    );
    write(
        root.path(),
        "d1/d2/d3/d4/d5/d6/d7/d8/d9/cmd.md",
        "description: Too deep\n",
        "Body.",
    );

    assert_eq!(
        command_names(root.path()),
        [
            "d1:d2:d3:d4:d5:d6:d7:d8:cmd",
            "review",
            "team:deep:nested",
            "team:fix"
        ]
    );

    let commands = scan_commands(root.path(), DEFAULT_MAX_FILE_BYTES);
    let review = command(&commands, "review");
    assert_eq!(review.description, "Review a change");
    assert_eq!(review.content, "Review $branch.");
    assert_eq!(review.directory, root.path().to_path_buf());
    assert_eq!(review.native_path, root.path().join("review.md"));
    assert_eq!(review.path, display(&root.path().join("review.md")));
    // 文件头里的 `name` 只用于显示，不改变命令的名称。
    assert_eq!(review.fields.display_name.as_deref(), Some("Code review"));

    let fix = command(&commands, "team:fix");
    assert_eq!(fix.directory, root.path().join("team"));
    assert_eq!(fix.native_path, root.path().join("team").join("fix.md"));
    assert_eq!(fix.path, display(&root.path().join("team").join("fix.md")));
}

#[test]
fn a_command_file_without_frontmatter_is_all_body() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        "plain.md",
        "",
        "# Ship it\n\nRun the release.\n",
    );
    // 正文的第一行是空行时，说明取第一行有内容的部分。
    write(root.path(), "spaced.md", "", "\n\nDo the thing.\n");

    let commands = scan_commands(root.path(), DEFAULT_MAX_FILE_BYTES);
    let plain = command(&commands, "plain");
    // 名称取自文件名，说明取正文的第一行，整个文件都是正文。
    assert_eq!(plain.description, "Ship it");
    assert_eq!(plain.content, "# Ship it\n\nRun the release.");
    assert_eq!(plain.fields.policy, Policy::default());
    assert_eq!(command(&commands, "spaced").description, "Do the thing.");
}

#[test]
fn a_command_file_without_frontmatter_still_needs_a_body() {
    let root = TempDir::new().unwrap();
    write(root.path(), "blank.md", "", " \n\t\n");
    // 文件头存在但写坏了：这样的文件不是“没有文件头”，仍然跳过。
    write(
        root.path(),
        "broken.md",
        "description: [unterminated\n",
        "Body.",
    );

    assert!(command_names(root.path()).is_empty());
}

#[test]
fn files_that_are_not_usable_commands_are_skipped() {
    let root = TempDir::new().unwrap();
    write(
        root.path(),
        "empty.md",
        "description: Nothing follows\n",
        " \n",
    );
    write(
        root.path(),
        "notes.txt",
        "description: Not Markdown\n",
        "Body.",
    );
    // 由路径得到的名称不合法：名称里不能有空格。
    write(
        root.path(),
        "not valid.md",
        "description: Not valid\n",
        "Body.",
    );
    write(root.path(), "good.md", "description: Good\n", "Body.");

    assert_eq!(command_names(root.path()), ["good"]);
}

#[test]
fn the_policy_fields_of_the_frontmatter_are_parsed() {
    let skills = TempDir::new().unwrap();
    write(
        skills.path(),
        "review/SKILL.md",
        "description: Review\ndisable-model-invocation: true\nargument-hint: \"[branch]\"\n\
         arguments: branch severity\nmodel: default\neffort: high\ncontext: fork\n\
         agent: reviewer\nallowed-tools: Read, Grep\nshell: powershell\npaths:\n  - \"src/**/*.rs\"\n",
        "Review $branch with $severity.",
    );
    let loaded = scan_skills(skills.path(), DEFAULT_MAX_FILE_BYTES);
    let policy = &skill(&loaded, "review").fields.policy;
    assert!(policy.disable_model_invocation);
    assert!(!policy.disable_model_execution);
    assert!(policy.user_invocable);
    assert_eq!(policy.argument_hint.as_deref(), Some("[branch]"));
    assert_eq!(policy.arguments, ["branch", "severity"]);
    assert_eq!(policy.model.as_deref(), Some("default"));
    assert_eq!(policy.effort.as_deref(), Some("high"));
    assert_eq!(policy.context, RunContext::Fork);
    assert_eq!(policy.agent.as_deref(), Some("reviewer"));
    assert_eq!(policy.allowed_tools, ["Read", "Grep"]);
    assert_eq!(policy.shell, Some(Shell::PowerShell));
    assert_eq!(skill(&loaded, "review").fields.paths, ["src/**/*.rs"]);

    let commands = TempDir::new().unwrap();
    write(
        commands.path(),
        "review.md",
        "description: Review a change\nname: Code review\nargument-hint: \"[branch]\"\n\
         allowed-tools: [Read, Grep]\nversion: \"1.2.0\"\n",
        "Review $branch.",
    );
    write(
        commands.path(),
        "fix.md",
        "description: Fix an issue\n",
        "Fix $1 then $ARGUMENTS, again $0 and $2.",
    );
    let loaded = scan_commands(commands.path(), DEFAULT_MAX_FILE_BYTES);
    let review = command(&loaded, "review");
    assert_eq!(review.fields.display_name.as_deref(), Some("Code review"));
    assert_eq!(review.fields.version.as_deref(), Some("1.2.0"));
    assert_eq!(review.fields.hints, ["[branch]"]);
    assert_eq!(review.fields.policy.allowed_tools, ["Read", "Grep"]);
    // 没有写 `argument-hint` 时，参数提示由正文里的占位符按第一次出现的顺序推导。
    assert_eq!(
        command(&loaded, "fix").fields.hints,
        ["$1", "$ARGUMENTS", "$0", "$2"]
    );
}

#[test]
fn invalid_policy_values_fall_back_to_their_defaults() {
    let skills = TempDir::new().unwrap();
    write(
        skills.path(),
        "broken/SKILL.md",
        "description: demo\ncontext: sideways\nshell: zsh\npaths: \"a[0\"\nuser-invocable: nope\n",
        "Body.",
    );
    let loaded = scan_skills(skills.path(), DEFAULT_MAX_FILE_BYTES);
    let broken = skill(&loaded, "broken");
    let policy = &broken.fields.policy;
    assert_eq!(policy.context, RunContext::Inline);
    assert_eq!(policy.shell, None);
    assert!(policy.user_invocable);
    // 通配符写错时忽略整个 `paths` 字段，技能仍然可以加载。
    assert!(broken.fields.paths.is_empty());

    let commands = TempDir::new().unwrap();
    write(
        commands.path(),
        "broken.md",
        "description: demo\ncontext: sideways\nuser-invocable: nope\n\
         hide-from-slash-command-tool: maybe\nargument-hint: \"  \"\n",
        "Fix $1.",
    );
    let loaded = scan_commands(commands.path(), DEFAULT_MAX_FILE_BYTES);
    let broken = command(&loaded, "broken");
    assert_eq!(broken.fields.policy.context, RunContext::Inline);
    assert!(broken.fields.policy.user_invocable);
    assert!(!broken.fields.hide_from_slash_command_tool);
    // `argument-hint` 只有空白时视为没有声明，参数提示改由正文里的占位符推导。
    assert_eq!(broken.fields.hints, ["$1"]);
}
