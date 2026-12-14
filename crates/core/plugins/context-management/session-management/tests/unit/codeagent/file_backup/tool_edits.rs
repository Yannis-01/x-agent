//! 工具还原策略（表驱动）与多替换反向还原的单元测试。

use super::*;

/// 还原策略表覆盖 `Edit` / `MultiEdit` / 整文件工具，表外工具不记录。
#[test]
fn revert_strategy_table() {
    let cases = [
        ("Edit", Some(RevertStrategy::SingleReplace)),
        ("MultiEdit", Some(RevertStrategy::MultiReplace)),
        ("NotebookEdit", Some(RevertStrategy::WholeFile)),
        ("Write", Some(RevertStrategy::WholeFile)),
        ("Bash", None),
        ("edit", None),
        ("", None),
    ];
    for (tool, expected) in cases {
        assert_eq!(revert_strategy(tool), expected, "工具 {tool}");
    }
}

/// 构造一个「没有结构化结果」的工具完成输入。
fn completion(tool_name: &str, tool_input: serde_json::Value) -> ToolCompletion {
    ToolCompletion {
        session_id: "session".to_string(),
        tool_name: tool_name.to_string(),
        tool_use_id: "toolu_1".to_string(),
        tool_input,
        structured: None,
        file_edits: None,
    }
}

/// `MultiEdit`：一次调用仍是单文件，但参数里是多条替换，按顺序保存。
#[test]
fn multi_edit_parse_keeps_replacement_order() {
    let input = serde_json::json!({
        "file_path": "src/lib.rs",
        "edits": [
            { "old_string": "alpha", "new_string": "beta" },
            { "old_string": "gamma", "new_string": "delta", "replace_all": true }
        ]
    });
    let edits = ToolEdit::parse(&completion("MultiEdit", input));
    assert_eq!(edits.len(), 1_usize);
    assert_eq!(edits[0].file_path, std::path::PathBuf::from("src/lib.rs"));
    assert_eq!(
        edits[0].kind,
        EditKind::Replace(vec![
            ReplaceOp {
                old_string: "alpha".to_string(),
                new_string: "beta".to_string(),
                replace_all: false,
            },
            ReplaceOp {
                old_string: "gamma".to_string(),
                new_string: "delta".to_string(),
                replace_all: true,
            },
        ])
    );
}

/// `MultiEdit` 缺少 `edits` 或列表为空时退化为整文件还原（取历史备份）。
#[test]
fn multi_edit_without_edits_falls_back_to_whole_file() {
    for input in [
        serde_json::json!({ "file_path": "a.txt" }),
        serde_json::json!({ "file_path": "a.txt", "edits": [] }),
        serde_json::json!({ "file_path": "a.txt", "edits": "alpha" }),
    ] {
        let edits = ToolEdit::parse(&completion("MultiEdit", input));
        assert_eq!(edits.len(), 1_usize);
        assert_eq!(edits[0].kind, EditKind::WholeFile);
    }
}

/// `Edit` 的 `replace_all` 与缺省值都进还原信息。
#[test]
fn single_edit_carries_replace_all() {
    let edits = ToolEdit::parse(&completion(
        "Edit",
        serde_json::json!({
            "file_path": "a.txt",
            "old_string": "one",
            "new_string": "two",
            "replace_all": true
        }),
    ));
    assert_eq!(edits.len(), 1_usize);
    assert_eq!(
        edits[0].kind,
        EditKind::Replace(vec![ReplaceOp {
            old_string: "one".to_string(),
            new_string: "two".to_string(),
            replace_all: true,
        }])
    );
    let default = ToolEdit::parse(&completion(
        "Edit",
        serde_json::json!({ "file_path": "a.txt", "old_string": "one", "new_string": "two" }),
    ));
    assert_eq!(
        default[0].kind,
        EditKind::Replace(vec![ReplaceOp {
            old_string: "one".to_string(),
            new_string: "two".to_string(),
            replace_all: false,
        }])
    );
}

/// 表外工具在没有确认结果时不记录；缺 `file_path` 也不记录。
#[test]
fn parse_skips_unknown_tools_and_missing_path() {
    assert!(
        ToolEdit::parse(&completion(
            "Bash",
            serde_json::json!({ "file_path": "a.txt", "old_string": "a", "new_string": "b" })
        ))
        .is_empty()
    );
    assert!(
        ToolEdit::parse(&completion(
            "Edit",
            serde_json::json!({ "old_string": "a", "new_string": "b" })
        ))
        .is_empty()
    );
}

/// 多替换按逆序撤销：工具顺序执行多条替换后，逆序反向替换能还原出编辑前内容。
#[test]
fn multi_edit_reverse_restores_original() {
    let original = "alpha\nbeta\ngamma\n";
    // 工具执行第一步 alpha→beta，第二步 beta→gamma（作用于第一步的结果）。
    let applied = original
        .replace("alpha", "beta")
        .replacen("beta", "gamma", 1);
    assert_eq!(applied, "gamma\nbeta\ngamma\n");
    let ops = vec![
        ReplaceOp {
            old_string: "alpha".to_string(),
            new_string: "beta".to_string(),
            replace_all: false,
        },
        ReplaceOp {
            old_string: "beta".to_string(),
            new_string: "gamma".to_string(),
            replace_all: false,
        },
    ];
    let (restored, missed) = apply_reverse(&applied, &ops);
    assert_eq!(missed, 0_usize);
    assert_eq!(restored, original, "逆序撤销还原出编辑前内容");
}

/// 反向替换未命中时计数并保留内容，不报错。
#[test]
fn reverse_replace_counts_misses() {
    let ops = vec![ReplaceOp {
        old_string: "absent".to_string(),
        new_string: "still-absent".to_string(),
        replace_all: true,
    }];
    let (restored, missed) = apply_reverse("unchanged", &ops);
    assert_eq!(restored, "unchanged");
    assert_eq!(missed, 1_usize);
}

/// 空替换（`old_string == new_string`）不参与还原，也不算未命中。
#[test]
fn reverse_replace_ignores_noop_replacement() {
    let ops = vec![ReplaceOp {
        old_string: "same".to_string(),
        new_string: "same".to_string(),
        replace_all: false,
    }];
    let (restored, missed) = apply_reverse("same", &ops);
    assert_eq!(restored, "same");
    assert_eq!(missed, 0_usize);
}

/// `replace_all` 反向替换全部出现位置。
#[test]
fn reverse_replace_all_restores_every_occurrence() {
    let ops = vec![ReplaceOp {
        old_string: "old".to_string(),
        new_string: "new".to_string(),
        replace_all: true,
    }];
    let (restored, missed) = apply_reverse("new-new-new", &ops);
    assert_eq!(restored, "old-old-old");
    assert_eq!(missed, 0_usize);
}
