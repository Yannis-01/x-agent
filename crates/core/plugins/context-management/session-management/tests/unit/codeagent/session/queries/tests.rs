use super::*;
use serde_json::json;

fn metas(pairs: &[(&str, &str)]) -> HashMap<String, MetaValue> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), json!(value)))
        .collect()
}

#[test]
fn resolve_title_walks_custom_title_then_ai_title_then_first_prompt() {
    assert_eq!(
        resolve_title(&metas(&[("custom_title", "Fix login")]), Some("prompt")),
        "Fix login"
    );
    assert_eq!(
        resolve_title(
            &metas(&[("custom_title", "Fix login"), ("ai_title", "AI")]),
            None
        ),
        "Fix login"
    );
    assert_eq!(
        resolve_title(&metas(&[("ai_title", "AI")]), Some("prompt")),
        "AI"
    );
    assert_eq!(resolve_title(&HashMap::new(), Some("prompt")), "prompt");
    assert_eq!(resolve_title(&HashMap::new(), None), DEFAULT_TITLE);
    assert_eq!(DEFAULT_TITLE, "(session)");
}

#[test]
fn resolve_title_downgrades_only_placeholder_custom_titles() {
    // 占位标题（空白，或以占位前缀开头）让位给下一环。
    assert_eq!(
        resolve_title(
            &metas(&[("custom_title", " untitled: draft "), ("ai_title", "AI")]),
            Some("prompt")
        ),
        "AI"
    );
    assert_eq!(
        resolve_title(&metas(&[("custom_title", "New session")]), Some("prompt")),
        "prompt"
    );
    // 占位降级只作用于 custom_title（AR-SE-39）：ai_title 按原值使用，占位前缀与首尾空白都不改动。
    assert_eq!(
        resolve_title(
            &metas(&[("custom_title", "untitled: x"), ("ai_title", "New session")]),
            None
        ),
        "New session"
    );
    assert_eq!(
        resolve_title(&metas(&[("ai_title", " untitled: draft ")]), Some("prompt")),
        " untitled: draft "
    );
}

#[test]
fn resolve_title_skips_blank_and_non_string_values() {
    // 纯空白的 ai_title 与首条 prompt 视为没有。
    assert_eq!(
        resolve_title(&metas(&[("ai_title", "  ")]), Some("prompt")),
        "prompt"
    );
    assert_eq!(resolve_title(&HashMap::new(), Some("  ")), DEFAULT_TITLE);
    // 值不是字符串的元数据不成标题。
    let numeric = HashMap::from([(META_CUSTOM_TITLE.to_owned(), json!(7))]);
    assert_eq!(resolve_title(&numeric, None), DEFAULT_TITLE);
    assert_eq!(meta_text(&numeric, META_CUSTOM_TITLE), None);
    // 字段名是常量。
    assert_eq!(
        (
            META_CUSTOM_TITLE,
            META_AI_TITLE,
            META_FIRST_PROMPT,
            META_TAG,
            ARCHIVED_TAG
        ),
        (
            "custom_title",
            "ai_title",
            "first_prompt",
            "tag",
            "archived"
        )
    );
}

#[test]
fn stored_first_prompt_precedes_the_explicit_fallback() {
    // 标题插件落在 session-meta 的 first_prompt 优先于调用方显式提供的回退文本。
    assert_eq!(
        resolve_title(
            &metas(&[("first_prompt", "stored prompt")]),
            Some("summary prompt")
        ),
        "stored prompt"
    );
    // ai_title 仍然优先于 first_prompt。
    assert_eq!(
        resolve_title(
            &metas(&[("ai_title", "AI"), ("first_prompt", "stored prompt")]),
            None
        ),
        "AI"
    );
    // 存储值为空白时使用调用方显式提供的回退文本。
    assert_eq!(
        resolve_title(&metas(&[("first_prompt", "  ")]), Some("summary prompt")),
        "summary prompt"
    );
}

#[test]
fn resume_command_switches_directory_then_runs_the_brand() {
    assert_eq!(
        resume_command("codeagent", Path::new("/proj"), &SessionId::from("s")),
        "cd /proj\ncodeagent --sessions s"
    );
}

#[test]
fn simplify_verbatim_turns_verbatim_drive_and_unc_paths_into_plain_ones() {
    // 普通路径、相对路径、空路径与非 Windows 路径没有前缀可去：原样返回。
    for plain in [
        r"C:\Windows\System32",
        r"..\x",
        "/usr/bin",
        "relative/path",
        "",
    ] {
        assert_eq!(
            simplify_verbatim(Path::new(plain)),
            PathBuf::from(plain),
            "{plain}"
        );
    }
    // `canonicalize()` 在 Windows 上的结果：盘符路径带 `\\?\` 前缀，UNC 路径带 `\\?\UNC\`。
    #[cfg(windows)]
    {
        assert_eq!(
            simplify_verbatim(Path::new(r"\\?\C:\Windows\System32")),
            PathBuf::from(r"C:\Windows\System32")
        );
        assert_eq!(
            simplify_verbatim(Path::new(r"\\?\C:\")),
            PathBuf::from(r"C:\")
        );
        assert_eq!(
            simplify_verbatim(Path::new(r"\\?\UNC\server\share\dir")),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            simplify_verbatim(Path::new(r"\\?\UNC\server\share")),
            PathBuf::from(r"\\server\share")
        );
        // 去掉前缀就不再指向同一位置的 verbatim 路径原样返回。
        assert_eq!(
            simplify_verbatim(Path::new(r"\\?\Volume{1234-5678}\x")),
            PathBuf::from(r"\\?\Volume{1234-5678}\x")
        );
    }
}

#[test]
fn same_directory_compares_canonical_forms_and_falls_back_to_the_raw_path() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    assert!(same_directory(dir.path(), &canonical));
    // 只有一方能规范化（另一方不存在）时视为不同。
    assert!(!same_directory(dir.path(), Path::new("/nowhere")));
    // 双方都无法规范化：比较原路径。
    assert!(same_directory(Path::new("/p"), Path::new("/p")));
    assert!(!same_directory(Path::new("/p"), Path::new("/q")));
    assert_eq!(canonical_or_self(Path::new("/p")), PathBuf::from("/p"));
}
