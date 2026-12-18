use super::*;
use installer_plugin_api::ComponentSpec;
use std::collections::BTreeMap;

fn sample_components() -> Vec<ComponentSpec> {
    vec![
        ComponentSpec {
            id: "core".to_string(),
            name_zh: "核心".to_string(),
            name_en: "Core".to_string(),
            desc_zh: String::new(),
            desc_en: String::new(),
            size_mb: 10.0,
            required: true,
            default_selected: true,
            payload_path: Some("core.zip".to_string()),
            source_plugin_id: "core".to_string(),
            env_vars: BTreeMap::new(),
        },
        ComponentSpec {
            id: "git-tools".to_string(),
            name_zh: "Git 工具".to_string(),
            name_en: "Git Tools".to_string(),
            desc_zh: String::new(),
            desc_en: String::new(),
            size_mb: 2.0,
            required: false,
            default_selected: false,
            payload_path: None,
            source_plugin_id: "ext".to_string(),
            env_vars: BTreeMap::new(),
        },
        ComponentSpec {
            id: "cn-preset".to_string(),
            name_zh: "国内预设".to_string(),
            name_en: "CN Preset".to_string(),
            desc_zh: String::new(),
            desc_en: String::new(),
            size_mb: 1.0,
            required: false,
            default_selected: true,
            payload_path: None,
            source_plugin_id: "ext".to_string(),
            env_vars: BTreeMap::new(),
        },
    ]
}

#[test]
fn parse_component_selection_respects_required_none_all_and_upgrade() {
    let comps = sample_components();
    assert_eq!(
        parse_component_selection(Some("none"), &comps, None, false),
        vec!["core".to_string()]
    );
    assert_eq!(
        parse_component_selection(Some("all"), &comps, None, false),
        vec!["core".to_string(), "git-tools".to_string(), "cn-preset".to_string()]
    );
    let prev = PreviousInstallInfo {
        version: "2.3.0".to_string(),
        scope: InstallScope::CurrentUser,
        install_dir: PathBuf::from("/tmp/ca"),
        data_dir: PathBuf::from("/tmp/.cac"),
        components: vec!["core".to_string(), "git-tools".to_string()],
        desktop_shortcut: false,
        add_to_path: true,
        auto_start: false,
    };
    assert_eq!(
        parse_component_selection(None, &comps, Some(&prev), true),
        vec!["core".to_string(), "git-tools".to_string()]
    );
}

#[test]
fn expand_user_path_expands_tilde_and_home() {
    let base = if cfg!(windows) {
        std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\Test".to_string())
    } else {
        std::env::var("HOME").unwrap_or_else(|_| "/home/test".to_string())
    };
    let p = expand_user_path("~/CodeAgentCLI");
    let expected = PathBuf::from(format!(
        "{}/CodeAgentCLI",
        base.trim_end_matches(['/', '\\'])
    ));
    assert_eq!(p, expected);
}

#[test]
fn cli_parses_upgrade_and_env_marker_flags() {
    let args = CliArgs::try_parse_from([
        "codeagent-installer-cli",
        "--silent",
        "--upgrade",
        "--scope",
        "system",
        "--prefix",
        "/opt/CodeAgentCLI",
        "--config-dir",
        "/tmp/.cac",
        "--write-env-path-to",
        "/tmp/env_path.txt",
    ])
    .expect("parse cli args");
    assert!(args.silent);
    assert!(args.upgrade);
    assert!(matches!(args.scope, Some(CliScope::System)));
    assert_eq!(args.install_dir, Some(PathBuf::from("/opt/CodeAgentCLI")));
    assert_eq!(args.data_dir, Some(PathBuf::from("/tmp/.cac")));
    assert_eq!(args.write_env_path_to, Some(PathBuf::from("/tmp/env_path.txt")));
}

#[test]
fn write_env_path_marker_writes_env_sh_or_bin() {
    let root = std::env::temp_dir().join(format!("ca_cli_marker_test_{}", std::process::id()));
    let install_dir = root.join("install");
    std::fs::create_dir_all(&install_dir).unwrap();
    let marker = root.join("marker.txt");
    if !cfg!(windows) {
        std::fs::write(install_dir.join("env.sh"), "export CLI_INSTALL_DIR=/x\n").unwrap();
    }
    write_env_path_marker(&marker, &install_dir, UiLang::En).unwrap();
    let written = std::fs::read_to_string(&marker).unwrap();
    assert!(!written.trim().is_empty());
    let lang_written = std::fs::read_to_string(format!("{}.lang", marker.display())).unwrap();
    assert_eq!(lang_written.trim(), "en");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ui_lang_defaults_to_zh_and_respects_codeagent_lang_env() {
    assert_eq!(UiLang::detect_from_codeagent_env(None), UiLang::Zh);
    assert_eq!(UiLang::detect_from_codeagent_env(Some("")), UiLang::Zh);
    assert_eq!(UiLang::detect_from_codeagent_env(Some("C.UTF-8")), UiLang::Zh);
    assert_eq!(UiLang::detect_from_codeagent_env(Some("zh_CN")), UiLang::Zh);
    assert_eq!(UiLang::detect_from_codeagent_env(Some("en")), UiLang::En);
    assert_eq!(UiLang::detect_from_codeagent_env(Some("EN_US")), UiLang::En);
}

#[test]
fn parse_lang_switch_recognizes_zh_en_and_ignores_paths() {
    assert_eq!(parse_lang_switch("en"), Some(UiLang::En));
    assert_eq!(parse_lang_switch(" EN "), Some(UiLang::En));
    assert_eq!(parse_lang_switch("english"), Some(UiLang::En));
    assert_eq!(parse_lang_switch("zh"), Some(UiLang::Zh));
    assert_eq!(parse_lang_switch("zh-CN"), Some(UiLang::Zh));
    assert_eq!(parse_lang_switch("中文"), Some(UiLang::Zh));
    assert_eq!(parse_lang_switch("./en"), None);
    assert_eq!(parse_lang_switch("/tmp/zh"), None);
    assert_eq!(parse_lang_switch("~/.cac"), None);
}
