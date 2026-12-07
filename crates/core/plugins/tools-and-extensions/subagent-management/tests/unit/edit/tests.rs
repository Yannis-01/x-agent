use super::*;
use subagent_management_contracts::AgentFields;

fn fields(
    description: Option<&str>,
    system_prompt: Option<&str>,
    tools: Option<Vec<&str>>,
    model: Option<&str>,
    color: Option<&str>,
) -> AgentFields {
    AgentFields {
        description: description.map(str::to_owned),
        system_prompt: system_prompt.map(str::to_owned),
        tools: tools.map(|tools| tools.iter().map(|tool| tool.to_string()).collect()),
        model: model.map(str::to_owned),
        color: color.map(str::to_owned),
    }
}

fn set(value: &str) -> Change<String> {
    Change::Set(value.to_owned())
}

#[test]
fn normalize_distinguishes_keep_set_and_clear() {
    let changes = normalize(
        "reviewer",
        &fields(
            Some("  Reviews changes  "),
            Some(" You review. "),
            Some(vec!["Read", " *", "", "Grep"]),
            Some(""),
            Some(" blue "),
        ),
    )
    .unwrap();
    assert_eq!(changes.description.as_deref(), Some("Reviews changes"));
    assert_eq!(changes.system_prompt.as_deref(), Some("You review."));
    // 空项和通配符被丢弃；首尾空白被去掉。
    assert_eq!(
        changes.tools,
        Change::Set(vec!["Read".to_owned(), "Grep".to_owned()])
    );
    assert_eq!(changes.model, Change::Clear);
    assert_eq!(changes.color, set("blue"));

    // 请求没有提到的字段保持原样。
    let untouched = normalize("reviewer", &AgentFields::default()).unwrap();
    assert!(untouched.is_empty());
    assert_eq!(untouched.tools, Change::Keep);

    // 只剩通配符的工具列表等于清空。
    let wildcard = normalize("reviewer", &fields(None, None, Some(vec!["*"]), None, None)).unwrap();
    assert_eq!(wildcard.tools, Change::Clear);
}

#[test]
fn normalize_rejects_empty_required_text() {
    assert_eq!(
        normalize("reviewer", &fields(Some("  "), None, None, None, None)),
        Err(invalid("reviewer", "description must not be empty"))
    );
    assert_eq!(
        normalize("reviewer", &fields(None, Some(""), None, None, None)),
        Err(invalid("reviewer", "systemPrompt must not be empty"))
    );
    assert!(
        normalize(
            "reviewer",
            &fields(None, None, Some(vec!["Read\nWrite"]), None, None)
        )
        .is_err()
    );
}

#[test]
fn validate_name_follows_the_reading_rule() {
    assert!(validate_name("code-reviewer").is_ok());
    assert_eq!(
        validate_name("Code Reviewer"),
        Err(invalid(
            "Code Reviewer",
            "name must be 1 to 64 lowercase letters, digits or hyphens"
        ))
    );
}

#[test]
fn render_omits_unset_and_cleared_fields() {
    let changes = normalize(
        "reviewer",
        &fields(
            Some("Reviews: code \"changes\""),
            Some("You review changes."),
            Some(vec!["Read", "Bash(git *)"]),
            Some("inherit"),
            None,
        ),
    )
    .unwrap();
    assert_eq!(
        render("reviewer", &changes),
        "---\nname: reviewer\ndescription: 'Reviews: code \"changes\"'\n\
         tools: [Read, Bash(git *)]\nmodel: inherit\n---\nYou review changes.\n"
    );

    // 通配符和空值不写入文件。
    let cleared = normalize(
        "reviewer",
        &fields(
            Some("Reviews"),
            Some("Prompt."),
            Some(vec!["*"]),
            Some(""),
            None,
        ),
    )
    .unwrap();
    assert_eq!(
        render("reviewer", &cleared),
        "---\nname: reviewer\ndescription: Reviews\n---\nPrompt.\n"
    );
}

#[test]
fn rendered_files_parse_back_into_the_same_definition() {
    // 写出来的文件必须能被读取规则接受，否则新建的定义不会出现在目录里。
    let changes = normalize(
        "reviewer",
        &fields(
            Some("多行描述\n第二行 #nota-comment"),
            Some("第一行\n\n第三行"),
            Some(vec!["Read"]),
            Some("provider/model: x"),
            Some("red"),
        ),
    )
    .unwrap();
    let file = render("reviewer", &changes);
    let frontmatter = codeagent_extension_assets::parse_frontmatter(&file).unwrap();
    let definition = crate::definition::parse_definition(
        &frontmatter,
        subagent_management_contracts::AgentSource::User,
        "reviewer.md",
        "reviewer",
    )
    .unwrap()
    .unwrap();
    assert_eq!(definition.description, "多行描述\n第二行 #nota-comment");
    assert_eq!(definition.system_prompt, "第一行\n\n第三行");
    assert_eq!(
        definition.config.tools.as_deref(),
        Some(&["Read".to_owned()][..])
    );
    assert_eq!(
        definition.config.model.as_deref(),
        Some("provider/model: x")
    );
    assert_eq!(definition.config.color.as_deref(), Some("red"));
}

const YAML: &str = "# code reviewer\nname: reviewer\ndescription: Old description\n\
                    # tools are listed below\ntools:\n  - Read\n  - Grep\n\
                    maxTurns: 30\nmodel: old-model\ncolor: blue\n";

#[test]
fn edit_only_touches_the_changed_keys() {
    let changes = normalize(
        "reviewer",
        &fields(Some("New description"), None, None, Some("new-model"), None),
    )
    .unwrap();
    assert_eq!(
        edit("reviewer", YAML, &changes).unwrap(),
        "# code reviewer\nname: reviewer\ndescription: New description\n\
         # tools are listed below\ntools:\n  - Read\n  - Grep\n\
         maxTurns: 30\nmodel: new-model\ncolor: blue\n"
    );
}

#[test]
fn edit_replaces_multiline_values_and_appends_missing_keys() {
    // 工具从多行列表换成单行；原来没有的颜色被追加在末尾。
    let changes = normalize(
        "reviewer",
        &fields(None, None, Some(vec!["Bash"]), None, Some("red")),
    )
    .unwrap();
    assert_eq!(
        edit("reviewer", YAML, &changes).unwrap(),
        "# code reviewer\nname: reviewer\ndescription: Old description\n\
         # tools are listed below\ntools: [Bash]\n\
         maxTurns: 30\nmodel: old-model\ncolor: red\n"
    );
}

#[test]
fn edit_removes_cleared_keys() {
    let changes = normalize(
        "reviewer",
        &fields(None, None, Some(vec![]), Some(""), Some("")),
    )
    .unwrap();
    assert_eq!(
        edit("reviewer", YAML, &changes).unwrap(),
        "# code reviewer\nname: reviewer\ndescription: Old description\n\
         # tools are listed below\nmaxTurns: 30\n"
    );
}

#[test]
fn edit_keeps_the_line_ending_style_and_untouched_text() {
    let crlf = YAML.replace('\n', "\r\n");
    let changes = normalize("reviewer", &fields(Some("New"), None, None, None, None)).unwrap();
    assert_eq!(
        edit("reviewer", &crlf, &changes).unwrap(),
        "# code reviewer\r\nname: reviewer\r\ndescription: New\r\n\
         # tools are listed below\r\ntools:\r\n  - Read\r\n  - Grep\r\n\
         maxTurns: 30\r\nmodel: old-model\r\ncolor: blue\r\n"
    );
}

#[test]
fn edit_refuses_a_frontmatter_it_cannot_index() {
    // 流式写法的文件头没有顶格的 `name` 键，无法按行定位。
    let flow = "{name: reviewer, description: Old, model: old}\n";
    let changes = normalize("reviewer", &fields(Some("New"), None, None, None, None)).unwrap();
    assert_eq!(
        edit("reviewer", flow, &changes),
        Err(invalid(
            "reviewer",
            "the frontmatter is not in block layout and cannot be edited"
        ))
    );
}

#[test]
fn edited_files_parse_back() {
    let changes = normalize(
        "reviewer",
        &fields(
            Some("New"),
            Some("New prompt."),
            Some(vec!["Bash"]),
            None,
            Some("red"),
        ),
    )
    .unwrap();
    let file = format!(
        "---\n{}---\nNew prompt.\n",
        edit("reviewer", YAML, &changes).unwrap()
    );
    let frontmatter = codeagent_extension_assets::parse_frontmatter(&file).unwrap();
    let definition = crate::definition::parse_definition(
        &frontmatter,
        subagent_management_contracts::AgentSource::User,
        "reviewer.md",
        "reviewer",
    )
    .unwrap()
    .unwrap();
    assert_eq!(definition.description, "New");
    assert_eq!(definition.system_prompt, "New prompt.");
    assert_eq!(
        definition.config.tools.as_deref(),
        Some(&["Bash".to_owned()][..])
    );
    // 没有被提到的字段保留原值。
    assert_eq!(definition.config.max_turns, Some(30));
    assert_eq!(definition.config.model.as_deref(), Some("old-model"));
    assert_eq!(definition.config.color.as_deref(), Some("red"));
}
