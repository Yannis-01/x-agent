use super::*;

#[tokio::test]
async fn analyze_context_on_unknown_session_returns_session_not_found() {
    let (_runtime, _root, context) = mounted(Arc::new(support::FakeSession::new())).await;

    assert!(matches!(
        context
            .api
            .analyze_context(&SessionId::from("ghost"), None, model())
            .await,
        Err(ViewError::SessionNotFound)
    ));
}

#[tokio::test]
async fn analyze_context_reports_categories_and_total() {
    let _env = env_lock();
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg("m1", MessageRole::User),
        msg("m2", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    // memory / skills 分类与四类明细都由 meter 提供方给出（C1）。
                    Arc::new(
                        FakeMeter::working(10_000, 5, 7, 100_000)
                            .with_categories(1_200, 340)
                            .with_details(TokenDetails {
                                memory_files: vec![MemoryFileTokenDetail {
                                    path: "/repo/AGENTS.md".to_string(),
                                    r#type: "project".to_string(),
                                    tokens: 900,
                                }],
                                mcp_tools: vec![McpToolTokenDetail {
                                    name: "mcp_search".to_string(),
                                    tokens: 120,
                                    is_loaded: true,
                                }],
                                agents: vec![AgentTokenDetail {
                                    agent_type: "reviewer".to_string(),
                                    tokens: 200,
                                }],
                                skill_info: vec![SkillTokenDetail {
                                    name: "code-review".to_string(),
                                    tokens: 340,
                                }],
                            }),
                    ),
                )
                .await
                .unwrap();
            let _catalog = root
                .plugin(
                    FakeCatalogPlugin,
                    FakeCatalogConfig::new(
                        ToolsContext {
                            definitions: vec![tool()],
                        },
                        Arc::new(Mutex::new(Vec::new())),
                    ),
                )
                .await
                .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let data = handle.analyze_context(&s, None, model()).await.unwrap();

    let names: Vec<&str> = data
        .categories
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["system_prompt", "tools", "messages", "memory", "skills"]
    );
    let tokens: Vec<u64> = data.categories.iter().map(|item| item.tokens).collect();
    // 系统提示走 countTokens（1 条合成消息 × 7），工具分类只算工具（1 × 5），
    // 消息分类只算消息（2 × 10000）；memory / skills 来自 meter 的分类提供方。
    assert_eq!(tokens, [7, 5, 20_000, 1_200, 340]);
    // 四类明细同样由 meter 的明细提供方透出，不再是硬编码空表。
    assert_eq!(data.memory_files.len(), 1);
    assert_eq!(data.memory_files[0].path, "/repo/AGENTS.md");
    assert_eq!(data.memory_files[0].tokens, 900);
    assert_eq!(data.mcp_tools.len(), 1);
    assert_eq!(data.mcp_tools[0].name, "mcp_search");
    assert!(data.mcp_tools[0].is_loaded);
    assert_eq!(data.agents.len(), 1);
    assert_eq!(data.agents[0].agent_type, "reviewer");
    assert_eq!(data.skill_info.len(), 1);
    assert_eq!(data.skill_info[0].name, "code-review");
    assert_eq!(data.skill_info[0].tokens, 340);
    // 无 API 用量锚点时，总量 = 消息 20_000 + 系统提示 7；窗口与占比来自 meter。
    assert_eq!(data.total_tokens, 20_007);
    assert_eq!(data.max_tokens, 100_000);
    assert_eq!(data.percentage, 20);
    // 自动压缩阈值归属 compact-auto，context 不再计算。
    assert_eq!(data.auto_compact_threshold, None);
}

#[tokio::test]
async fn analyze_context_without_meter_reports_zero_estimates() {
    let _env = env_lock();
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg_with_text(
        "m1",
        MessageRole::User,
        &"a".repeat(400),
    )]);
    let (_runtime, _root, context) = mounted(fake).await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    // 无计量服务：估算归 meter，本插件不本地粗估，分类与总量记 0，报告照常返回。
    let data = handle.analyze_context(&s, None, model()).await.unwrap();

    let messages = data
        .categories
        .iter()
        .find(|item| item.name == "messages")
        .expect("messages category");
    assert_eq!(messages.tokens, 0);
    assert_eq!(data.max_tokens, 0);
    assert_eq!(data.percentage, 0);
    assert_eq!(data.auto_compact_threshold, None);
    assert_eq!(data.total_tokens, 0);
    // 计量服务缺席时 memory / skills 分类与四类明细走兜底（0 / 空表），
    // 同时 `provider_category_tokens` / `token_details` 各记一条带原因的 debug。
    for name in ["memory", "skills"] {
        let category = data
            .categories
            .iter()
            .find(|item| item.name == name)
            .expect("category");
        assert_eq!(category.tokens, 0);
    }
    assert!(data.memory_files.is_empty());
    assert!(data.mcp_tools.is_empty());
    assert!(data.agents.is_empty());
    assert!(data.skill_info.is_empty());
}

#[tokio::test]
async fn analyze_context_reports_message_breakdown_and_api_usage() {
    let _env = env_lock();
    let fake = Arc::new(support::FakeSession::new());
    let usage = NormalizedTokenUsage {
        input_tokens: 30,
        output_tokens: 4,
        ..NormalizedTokenUsage::default()
    };
    let mut assistant = msg_with_text("a1", MessageRole::Assistant, &"b".repeat(8));
    assistant.usage = Some(usage);
    let mut tool_use = msg("a2", MessageRole::Assistant);
    tool_use.content = vec![MessageBlock::ToolUse {
        id: ToolUseId("tu".into()),
        name: "Read".into(),
        input: serde_json::json!({ "path": "x".repeat(400) }),
    }];
    let mut tool_result = msg("t1", MessageRole::Tool);
    tool_result.content = vec![MessageBlock::ToolResult {
        tool_use_id: ToolUseId("tu".into()),
        content: serde_json::json!("r".repeat(400)),
        is_error: false,
    }];
    let mut attachment_message = msg("at1", MessageRole::User);
    attachment_message.kind = MessageKind::Attachment;
    attachment_message.content = vec![MessageBlock::Attachment(serde_json::json!({
        "content": "s".repeat(400),
    }))];
    // 最后一条是 assistant：截断点落在末尾，五类块都落在统计序列内。
    fake.set_messages(vec![
        msg_with_text("m1", MessageRole::User, &"a".repeat(400)),
        tool_use,
        tool_result,
        attachment_message,
        assistant,
    ]);
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(100, 0, 0, 100_000).with_last_usage(usage)),
                )
                .await
                .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let data = handle.analyze_context(&s, None, model()).await.unwrap();

    // 分项统一走 meter 的消息估算：每桶按消息条数计；其余三类只断言被分到各自的桶里。
    assert_eq!(data.message_breakdown.user_message_tokens, 100);
    assert_eq!(data.message_breakdown.assistant_message_tokens, 100);
    assert!(data.message_breakdown.tool_call_tokens > 0);
    assert!(data.message_breakdown.tool_result_tokens > 0);
    assert!(data.message_breakdown.attachment_tokens > 0);
    // 最近一次 API 用量由 meter 提供（context 不再本地扫描）。
    assert_eq!(data.api_usage, usage);
}

#[tokio::test]
async fn analyze_context_breakdown_stops_at_last_assistant_message() {
    let _env = env_lock();
    let fake = Arc::new(support::FakeSession::new());
    let mut assistant = msg_with_text("a1", MessageRole::Assistant, &"b".repeat(8));
    assistant.usage = Some(NormalizedTokenUsage {
        input_tokens: 3,
        ..NormalizedTokenUsage::default()
    });
    // 最后一条 assistant 之后的工具结果尚未进入下一次请求，不计入分项。
    let mut trailing = msg("t1", MessageRole::Tool);
    trailing.content = vec![MessageBlock::ToolResult {
        tool_use_id: ToolUseId("tu".into()),
        content: serde_json::json!("r".repeat(400)),
        is_error: false,
    }];
    fake.set_messages(vec![
        msg_with_text("m1", MessageRole::User, &"a".repeat(400)),
        assistant,
        trailing,
    ]);
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(100, 1, 1, 100_000)),
                )
                .await
                .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let data = handle.analyze_context(&s, None, model()).await.unwrap();

    // 设计 AR-USG-M01：计数序列截断到最后一条 assistant 消息。
    assert_eq!(data.message_breakdown.user_message_tokens, 100);
    assert_eq!(data.message_breakdown.assistant_message_tokens, 100);
    assert_eq!(data.message_breakdown.tool_result_tokens, 0);
}

#[tokio::test]
async fn analyze_context_breakdown_uses_meter_per_subset() {
    let _env = env_lock();
    let fake = Arc::new(support::FakeSession::new());
    let mut assistant = msg_with_text("a1", MessageRole::Assistant, &"b".repeat(8));
    assistant.usage = Some(NormalizedTokenUsage::default());
    fake.set_messages(vec![
        msg_with_text("m1", MessageRole::User, &"a".repeat(400)),
        assistant,
    ]);
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            // api_tokens 每条 7：用户桶 1 条、助手桶 1 条，其余桶为空不发计量。
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(7, 1, 7, 100_000)),
                )
                .await
                .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let data = handle.analyze_context(&s, None, model()).await.unwrap();

    assert_eq!(data.message_breakdown.user_message_tokens, 7);
    assert_eq!(data.message_breakdown.assistant_message_tokens, 7);
    assert_eq!(data.message_breakdown.tool_call_tokens, 0);
    assert_eq!(data.message_breakdown.attachment_tokens, 0);
}

#[tokio::test]
async fn analyze_context_reports_zero_estimates_when_meter_fails() {
    let _env = env_lock();
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![
        msg_with_text("m1", MessageRole::User, &"a".repeat(400_000)),
        msg("a1", MessageRole::Assistant),
    ]);
    let (_runtime, root, context) = mounted(fake).await;
    // 在仓 meter 桩的形态：服务在场但所有入口返回 Err。
    let _meter = root
        .plugin(FakeMeterPlugin, Arc::new(FakeMeter::failing(100_000)))
        .await
        .unwrap();
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let data = handle.analyze_context(&s, None, model()).await.unwrap();

    let messages = data
        .categories
        .iter()
        .find(|item| item.name == "messages")
        .expect("messages category");
    // 计量入口失败：本插件不本地粗估，分类与总量记 0。
    assert_eq!(messages.tokens, 0);
    assert_eq!(data.total_tokens, messages.tokens);
    // 窗口查询失败记 0，占比同样为 0。
    assert_eq!(data.max_tokens, 0);
    assert_eq!(data.percentage, 0);
    assert_eq!(data.auto_compact_threshold, None);
    // 分类与明细的提供方报错时按 0 / 空表回退，并留下带原因的 debug。
    for name in ["memory", "skills"] {
        let category = data
            .categories
            .iter()
            .find(|item| item.name == name)
            .expect("category");
        assert_eq!(category.tokens, 0);
    }
    assert!(data.memory_files.is_empty());
    assert!(data.skill_info.is_empty());
}

#[test]
fn context_command_parses_only_empty_arguments() {
    assert_eq!(parse_context_command(""), Ok(ContextCommandArgs));
    assert_eq!(parse_context_command("  "), Ok(ContextCommandArgs));
    assert!(parse_context_command("--verbose").is_err());
}

#[tokio::test]
async fn run_context_command_returns_the_context_report() {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg_with_text(
        "m1",
        MessageRole::User,
        &"a".repeat(400),
    )]);
    let (_runtime, root, context) =
        mounted_with_setup(fake, FakePrompt::new("SYS"), |root| async move {
            let _meter = root
                .plugin(
                    FakeMeterPlugin,
                    Arc::new(FakeMeter::working(100, 1, 0, 100_000)),
                )
                .await
                .unwrap();
        })
        .await;
    let s = SessionId::from("s");
    let handle = context.api.create_session_context(&s).await.unwrap();

    let data = handle
        .run_context_command(&s, ContextCommandArgs, model())
        .await
        .unwrap();

    let messages = data
        .categories
        .iter()
        .find(|item| item.name == "messages")
        .expect("messages category");
    assert_eq!(messages.tokens, 100);
    assert_eq!(data.total_tokens, 100);
}
