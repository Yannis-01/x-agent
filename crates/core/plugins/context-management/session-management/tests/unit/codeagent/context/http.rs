use super::*;
use crate::codeagent::context_token_meter::{AttachmentTokensByName, ToolTokensByName};
use context_management_contracts::context::context::CategoryItem;
use context_management_contracts::context::context_token_meter::{
    McpToolTokenDetail, SkillTokenDetail,
};

#[test]
fn context_keeps_exact_integer_counts_before_the_query_waterfall() {
    let large = (1_u64 << 53) + 1;
    let data = ContextData {
        total_tokens: large,
        max_tokens: large - 1,
        percentage: 100,
        auto_compact_threshold: Some(large),
        categories: vec![CategoryItem {
            name: "tools".into(),
            tokens: large,
            is_deferred: None,
        }],
        memory_files: vec![],
        agents: vec![],
        mcp_tools: vec![
            McpToolTokenDetail {
                name: "hidden".into(),
                tokens: 1,
                is_loaded: false,
            },
            McpToolTokenDetail {
                name: "loaded".into(),
                tokens: large,
                is_loaded: true,
            },
        ],
        skill_info: vec![SkillTokenDetail {
            name: "skill".into(),
            tokens: large,
        }],
        message_breakdown: context_management_contracts::context::context::MessageBreakdown {
            tool_call_tokens: large,
            ..Default::default()
        },
        api_usage:
            context_management_contracts::context::context_token_meter::NormalizedTokenUsage {
                input_tokens: large,
                ..Default::default()
            },
    };
    let by_type = BreakdownByType {
        tool_calls: vec![ToolTokensByName {
            name: "tool".into(),
            call_tokens: large,
            result_tokens: u64::MAX,
        }],
        attachments: vec![AttachmentTokensByName {
            name: "file".into(),
            tokens: large,
        }],
    };
    let value = context_json("session".into(), default_model(), &data, &by_type);
    for path in [
        "/totalTokens",
        "/token_budget/used",
        "/autoCompactThreshold",
        "/categories/0/tokens",
        "/mcpTools/0/tokens",
        "/skills/tokens",
        "/messageBreakdown/toolCallTokens",
        "/messageBreakdown/toolCallsByType/0/callTokens",
        "/messageBreakdown/attachmentsByType/0/tokens",
        "/apiUsage/input_tokens",
    ] {
        assert_eq!(
            value.pointer(path).and_then(Value::as_u64),
            Some(large),
            "{path}"
        );
    }
    assert_eq!(value["token_budget"]["available"].as_u64(), Some(0));
    assert_eq!(
        value["messageBreakdown"]["toolCallsByType"][0]["resultTokens"].as_u64(),
        Some(u64::MAX)
    );
    assert_eq!(value["mcpTools"][0]["name"], "loaded");
    assert!(value.get("attachments").is_none());
    serde_json::from_value::<SessionContextResponse200>(value).unwrap();
}
