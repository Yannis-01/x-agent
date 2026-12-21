//! Workflow 合同校验的集成测试。
//!
//! 只通过公开接口 `validate` 验证规则，不触及私有实现。

use codeagent_plugin_execution_plans::workflow::contract::{
    CAPABILITY, EMPTY_SCRIPT, EXPORT, LEGACY_WRAPPER, MARKDOWN_FENCE, META_FIELD, META_NOT_FIRST,
    NONDETERMINISTIC, SERIAL_MEGA, TYPESCRIPT, validate,
};

const VALID_META: &str =
    "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\n";

fn valid_script(body: &str) -> String {
    format!("{VALID_META}{body}")
}

fn codes(source: &str) -> Vec<&'static str> {
    validate(source)
        .expect_err("script must be rejected")
        .into_iter()
        .map(|diagnostic| diagnostic.code)
        .collect()
}

#[test]
fn empty_script_is_rejected() {
    let diagnostics = validate("   \n\t\n").expect_err("empty script must be rejected");
    assert_eq!(diagnostics[0].code, EMPTY_SCRIPT);
}

#[test]
fn meta_is_parsed() {
    let source = "export const meta = { name: 'refactor', description: '并行审查', phases: [{ title: '审查' }, { title: '修复' }] }\nreturn 1";
    let meta = validate(source).expect("valid script");
    assert_eq!(meta.name, "refactor");
    assert_eq!(meta.description, "并行审查");
    assert_eq!(meta.phases, ["审查", "修复"]);
}

#[test]
fn meta_must_come_first() {
    let source = "const before = 1\nexport const meta = { name: 'a', description: 'b', phases: [{ title: 'c' }] }\nreturn before";
    assert!(codes(source).contains(&META_NOT_FIRST));
}

#[test]
fn missing_description_is_reported() {
    let source = "export const meta = { name: 'a', phases: [{ title: 'c' }] }\nreturn 1";
    assert!(codes(source).contains(&META_FIELD));
}

#[test]
fn forbidden_capabilities_are_rejected() {
    for source in [
        "import fs from 'fs'\nreturn 1",
        "const p = process.env.X\nreturn p",
        "const f = globalThis\nreturn f",
    ] {
        assert!(codes(source).contains(&CAPABILITY), "{source}");
    }
}

#[test]
fn non_determinism_is_rejected() {
    for source in [
        "const t = Date.now()\nreturn t",
        "const r = Math.random()\nreturn r",
        "const d = new Date()\nreturn d",
    ] {
        assert!(codes(source).contains(&NONDETERMINISTIC), "{source}");
    }
}

#[test]
fn markdown_fence_is_rejected() {
    assert!(codes("```js\nreturn 1\n```").contains(&MARKDOWN_FENCE));
}

#[test]
fn typescript_syntax_is_rejected() {
    let source = valid_script("const value = 1 as number\nreturn value");
    assert!(codes(&source).contains(&TYPESCRIPT));
}

#[test]
fn extra_export_is_rejected() {
    let source = valid_script("export const other = 1\nreturn other");
    assert!(codes(&source).contains(&EXPORT));
}

#[test]
fn legacy_wrapper_is_rejected() {
    assert!(codes("workflow('demo', () => 1)").contains(&LEGACY_WRAPPER));
}

#[test]
fn serial_mega_antipattern_is_rejected() {
    let mut script = String::from(VALID_META);
    for index in 0..6 {
        script.push_str(&format!("await agent('task {index}')\n"));
    }
    script.push_str("return 1");
    assert!(codes(&script).contains(&SERIAL_MEGA));
}

#[test]
fn valid_script_passes_with_all_rules() {
    let source = valid_script(
        "const files = await agent('列出文件')\nconst issues = await parallel(files.map(file => () => agent(`审查 ${file}`)))\nreturn { files, issues }",
    );
    assert!(validate(&source).is_ok());
}

#[test]
fn strings_and_comments_do_not_trigger_rules() {
    let source = "// import fs\n/* Date.now() */\nexport const meta = { name: 'a', description: 'import fs', phases: [{ title: 'c' }] }\nreturn 'Math.random'";
    assert!(validate(source).is_ok());
}

#[test]
fn diagnostics_are_stable_and_ordered() {
    assert_eq!(
        codes("```\nimport fs from 'fs'\n```"),
        [MARKDOWN_FENCE, CAPABILITY]
    );
}

#[test]
fn error_codes_are_stable_strings() {
    assert_eq!(
        [
            EMPTY_SCRIPT,
            MARKDOWN_FENCE,
            CAPABILITY,
            NONDETERMINISTIC,
            TYPESCRIPT,
            EXPORT,
            LEGACY_WRAPPER,
            META_NOT_FIRST,
            META_FIELD,
            SERIAL_MEGA,
        ],
        [
            "empty_script",
            "markdown_fence",
            "capability",
            "nondeterministic",
            "typescript",
            "export",
            "legacy_wrapper",
            "meta_not_first",
            "meta_field",
            "serial_mega",
        ]
    );
}
