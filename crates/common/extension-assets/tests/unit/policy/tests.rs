use crate::parse_frontmatter;
use crate::policy::{
    CommandFields, FieldReport, Policy, RunContext, Shell, glob_is_valid, parse_command_fields,
    parse_policy, parse_skill_fields, placeholder_hints, validate_skill_file,
};

fn frontmatter(yaml: &str) -> crate::Frontmatter {
    parse_frontmatter(&format!("---\n{yaml}\n---\nBody.\n")).unwrap()
}

fn issue_fields(report: &FieldReport) -> Vec<&str> {
    report
        .issues
        .iter()
        .map(|issue| issue.field.as_str())
        .collect()
}

#[test]
fn policy_defaults_to_callable_by_everyone() {
    let (policy, report) = parse_policy(&frontmatter("name: demo"));
    assert!(report.is_valid());
    assert_eq!(
        policy,
        Policy {
            user_invocable: true,
            context: RunContext::Inline,
            ..Policy::default()
        }
    );
}

#[test]
fn policy_reads_every_field() {
    let (policy, report) = parse_policy(&frontmatter(
        "argument-hint: \"[issue-number]\"\n\
         arguments: issue_number priority\n\
         disable-model-invocation: true\n\
         disable-model-execution: true\n\
         user-invocable: false\n\
         allowed-tools: [Read, Grep, Bash(git status)]\n\
         disallowed-tools: Bash(rm -rf *)\n\
         model: default\n\
         effort: high\n\
         context: fork\n\
         agent: code-reviewer\n\
         hooks:\n          PreToolUse:\n            - matcher: Bash\n              hooks:\n                - type: command\n                  command: echo hi\n\
         shell: bash\n",
    ));
    assert!(report.is_valid(), "{report:?}");
    assert_eq!(policy.argument_hint.as_deref(), Some("[issue-number]"));
    assert_eq!(policy.arguments, ["issue_number", "priority"]);
    assert!(policy.disable_model_invocation);
    assert!(policy.disable_model_execution);
    assert!(!policy.user_invocable);
    assert_eq!(policy.allowed_tools, ["Read", "Grep", "Bash(git status)"]);
    assert_eq!(policy.disallowed_tools, ["Bash(rm -rf *)"]);
    assert_eq!(policy.model.as_deref(), Some("default"));
    assert_eq!(policy.effort.as_deref(), Some("high"));
    assert_eq!(policy.context, RunContext::Fork);
    assert_eq!(policy.agent.as_deref(), Some("code-reviewer"));
    assert_eq!(policy.hooks["PreToolUse"].len(), 1);
    assert_eq!(policy.shell, Some(Shell::Bash));
}

#[test]
fn field_names_accept_three_spellings() {
    let (kebab, _) = parse_policy(&frontmatter("disable-model-invocation: true"));
    let (snake, _) = parse_policy(&frontmatter("disable_model_invocation: true"));
    let (camel, _) = parse_policy(&frontmatter("disableModelInvocation: true"));
    assert!(kebab.disable_model_invocation);
    assert!(snake.disable_model_invocation);
    assert!(camel.disable_model_invocation);
}

#[test]
fn a_list_written_as_one_string_keeps_parenthesised_rules_whole() {
    let (policy, report) = parse_policy(&frontmatter(
        "allowed-tools: Read, Bash(git status), Grep(a b)\n",
    ));
    assert!(report.is_valid(), "{report:?}");
    assert_eq!(
        policy.allowed_tools,
        ["Read", "Bash(git status)", "Grep(a b)"]
    );
}

#[test]
fn named_arguments_drop_empty_and_numeric_names() {
    let (policy, report) = parse_policy(&frontmatter("arguments: [first, '', 42, second]"));
    assert!(report.is_valid());
    assert_eq!(policy.arguments, ["first", "second"]);
}

#[test]
fn invalid_values_fall_back_to_defaults_and_are_reported_with_lines() {
    let (policy, report) = parse_policy(&frontmatter(
        "name: demo\ncontext: sideways\nshell: zsh\ndisable-model-invocation: maybe\n",
    ));
    assert_eq!(policy.context, RunContext::Inline);
    assert_eq!(policy.shell, None);
    assert!(!policy.disable_model_invocation);
    let reported: Vec<(&str, Option<u64>)> = report
        .issues
        .iter()
        .map(|issue| (issue.field.as_str(), issue.line))
        .collect();
    assert_eq!(
        reported,
        [
            ("disable-model-invocation", Some(5)),
            ("context", Some(3)),
            ("shell", Some(4)),
        ]
    );
    assert!(report.issues.iter().all(|issue| issue.suggestion.is_some()));
}

#[test]
fn skill_paths_are_ignored_when_one_pattern_is_invalid() {
    let (fields, report) =
        parse_skill_fields(&frontmatter("paths:\n  - \"src/**/*.rs\"\n  - \"a[0\"\n"));
    assert!(fields.paths.is_empty());
    assert_eq!(issue_fields(&report), ["paths"]);
    let (fields, report) = parse_skill_fields(&frontmatter("paths: \"src/**/*.rs\""));
    assert!(report.is_valid());
    assert_eq!(fields.paths, ["src/**/*.rs"]);
}

#[test]
fn glob_validity_checks_paired_brackets() {
    assert!(glob_is_valid("src/**/*.rs"));
    assert!(glob_is_valid("src/**/[a-c].rs"));
    assert!(glob_is_valid("src/{a,b}/*.rs"));
    assert!(!glob_is_valid("a[0"));
    assert!(!glob_is_valid("a]"));
    assert!(!glob_is_valid("{a"));
}

#[test]
fn command_fields_read_the_display_name_and_the_hiding_switch() {
    let (fields, report) = parse_command_fields(&frontmatter(
        "name: Ship it\nhide-from-slash-command-tool: true\n",
    ));
    assert!(report.is_valid(), "{report:?}");
    assert_eq!(fields.display_name.as_deref(), Some("Ship it"));
    assert!(fields.hide_from_slash_command_tool);
    assert_eq!(
        fields,
        CommandFields {
            display_name: Some("Ship it".to_owned()),
            hide_from_slash_command_tool: true,
            ..CommandFields::default()
        }
    );
}

#[test]
fn validation_reports_a_file_without_description_or_body() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("SKILL.md");
    std::fs::write(&file, "---\nname: empty\n---\n\n").unwrap();
    let report = validate_skill_file(&file).unwrap();
    assert!(!report.is_valid());
    assert_eq!(issue_fields(&report), ["description"]);

    std::fs::write(&file, "---\nname: empty\ndescription: Fine\n---\nBody.\n").unwrap();
    assert!(validate_skill_file(&file).unwrap().is_valid());
}

#[test]
fn line_numbers_count_from_the_start_of_the_file() {
    let parsed = frontmatter("name: demo\ndisable-model-invocation: true");
    assert_eq!(parsed.line_of("name"), Some(2));
    assert_eq!(parsed.line_of("disable-model-invocation"), Some(3));
    assert_eq!(parsed.line_of("missing"), None);
}

#[test]
fn hints_prefer_the_declared_argument_hint() {
    let (fields, _) = parse_command_fields(&frontmatter("argument-hint: \"[issue-number]\""));
    assert_eq!(
        placeholder_hints("Fix $ARGUMENTS", &fields),
        ["[issue-number]"]
    );
}

#[test]
fn hints_list_the_placeholders_of_the_body_in_order() {
    let (fields, _) = parse_command_fields(&frontmatter("arguments: issue priority"));
    let body = "Fix $issue then $ARGUMENTS[1], $0, $* and $ARGUMENTS. Again $0. $unknown stays.";
    assert_eq!(
        placeholder_hints(body, &fields),
        ["$issue", "$ARGUMENTS[1]", "$0", "$*", "$ARGUMENTS"]
    );
    let (fields, _) = parse_command_fields(&frontmatter("description: demo"));
    assert_eq!(
        placeholder_hints("No placeholders here.", &fields),
        Vec::<String>::new()
    );
}
