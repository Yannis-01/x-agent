use super::*;
use codeagent_plugin_session_management::ContextServiceSnapshot;

#[tokio::test]
async fn post_hooks_run_after_sections_in_registration_order() {
    let (_runtime, prompt) = direct_prompt().await;
    let _guard = env_lock().await;
    prompt.register_section(section(0, "s")).unwrap();
    prompt
        .register_post_system_prompt_hook(append_hook("H1"))
        .unwrap();
    prompt
        .register_post_system_prompt_hook(append_hook("H2"))
        .unwrap();

    // 后置 hook 在完整提示词（内置段 + 测试段）之后按登记顺序追加。
    let mut expected = expected_prompt(None, &["s"]);
    expected.extend(["H1".to_string(), "H2".to_string()]);
    assert_eq!(
        prompt
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        expected
    );
}

#[tokio::test]
async fn transform_hook_can_rewrite_the_prompt() {
    // 改写结果必须不少于动态段数（测试段 + 三个内置段），否则按截断保护丢弃。
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::sync(|_, _| {
            Ok(SystemPromptTransformDecision {
                system_prompt: vec![
                    "X".to_string(),
                    "Y".to_string(),
                    "Z".to_string(),
                    "W".to_string(),
                ],
            })
        }))
        .await;
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "X".to_string(),
            "Y".to_string(),
            "Z".to_string(),
            "W".to_string()
        ]
    );
}

#[tokio::test]
async fn transform_hook_error_falls_back_to_unmodified_prompt() {
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::sync(|_, _| {
            Err(CallbackError::new("boom"))
        }))
        .await;
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        expected_prompt(None, &["s"])
    );
}

#[tokio::test]
async fn transform_hook_passes_when_subscriber_passes_through() {
    let (_runtime, service) = mounted_prompt(Listener::<SystemPromptTransformEvent>::around(
        |_, input, next| Box::pin(async move { next.run(input).await }),
    ))
    .await;
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        expected_prompt(None, &["s"])
    );
}

#[tokio::test]
async fn transform_around_subscriber_can_rewrite_the_prompt() {
    // around 订阅方不调用 `next`：直接给出改写结果，后面的订阅方与链尾都不再执行。
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::around(|_, _, _| {
            Box::pin(async move {
                Ok(SystemPromptTransformDecision {
                    system_prompt: vec![
                        "X".to_string(),
                        "Y".to_string(),
                        "Z".to_string(),
                        "W".to_string(),
                    ],
                })
            })
        }))
        .await;
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "X".to_string(),
            "Y".to_string(),
            "Z".to_string(),
            "W".to_string()
        ]
    );
}

#[tokio::test]
async fn transform_mapper_rewrite_reaches_the_prompt() {
    // mapper 改写载荷里的提示词，链尾采用它；改写结果同样不得少于动态段数。
    let (_runtime, service) = mounted_prompt(Listener::<SystemPromptTransformEvent>::mapper(
        |_, mut input| async move {
            input.system_prompt = vec![
                "X".to_string(),
                "Y".to_string(),
                "Z".to_string(),
                "W".to_string(),
            ];
            Ok(input)
        },
    ))
    .await;
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "X".to_string(),
            "Y".to_string(),
            "Z".to_string(),
            "W".to_string()
        ]
    );
}

#[tokio::test]
async fn transform_hook_receives_section_names_in_output_order() {
    let captured = Arc::new(Mutex::new(None));
    let sink = captured.clone();
    let (_runtime, service) = mounted_prompt(Listener::<SystemPromptTransformEvent>::sync(
        move |_, input| {
            let decision = SystemPromptTransformDecision {
                system_prompt: input.system_prompt.clone(),
            };
            *sink.lock().unwrap() = Some(input);
            Ok(decision)
        },
    ))
    .await;
    let _guard = env_lock().await;
    // 先登记 priority 更大的段，验证段名清单跟随输出顺序而不是登记顺序。
    service
        .api
        .register_section(named_section("late", 20, "l"))
        .unwrap();
    service
        .api
        .register_section(named_section("early", 10, "e"))
        .unwrap();
    service
        .api
        .register_system_prompt_template("T".to_string())
        .unwrap();

    let expected = expected_prompt(Some("T"), &["e", "l"]);
    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        expected
    );

    let input: TransformHookInput = captured.lock().unwrap().take().unwrap();
    assert_eq!(input.system_prompt, expected);
    // 段名是真实段名、按输出顺序排列，模板不进入段名清单；三个内置段同样在清单里。
    assert_eq!(
        input.section_names,
        vec![
            "product_preamble".to_string(),
            "harness".to_string(),
            "early".to_string(),
            "late".to_string(),
            "env_info_simple".to_string(),
        ]
    );
}

#[tokio::test]
async fn async_transform_listener_can_rewrite_the_prompt() {
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::new(|_, _| async {
            tokio::task::yield_now().await;
            Ok(SystemPromptTransformDecision {
                system_prompt: vec![
                    "async-X".to_string(),
                    "async-Y".to_string(),
                    "async-Z".to_string(),
                    "async-W".to_string(),
                ],
            })
        }))
        .await;
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "async-X".to_string(),
            "async-Y".to_string(),
            "async-Z".to_string(),
            "async-W".to_string()
        ]
    );
}

#[tokio::test]
async fn transform_hook_keeps_polling_after_a_pass_through_subscriber() {
    let (_runtime, root) = support::runtime();
    let pass_through: Listener<SystemPromptTransformEvent> =
        Listener::around(|_, input, next| Box::pin(async move { next.run(input).await }));
    let rewrite: Listener<SystemPromptTransformEvent> = Listener::sync(|_, _| {
        Ok(SystemPromptTransformDecision {
            system_prompt: vec![
                "X".to_string(),
                "Y".to_string(),
                "Z".to_string(),
                "W".to_string(),
            ],
        })
    });
    for (name, listener) in [
        ("test.pass-through", pass_through),
        ("test.rewrite", rewrite),
    ] {
        root.plugin(
            FunctionPlugin::new(name, move |ctx: PluginRunContext, _: Arc<()>| {
                ctx.on(listener.clone().options(ListenerOptions::global()))
                    .unwrap();
                async { Ok::<_, Infallible>(()) }
            }),
            (),
        )
        .await
        .unwrap();
    }
    root.plugin(ContextPromptPlugin, ()).await.unwrap();
    let service = root.service_snapshot::<ContextPromptService>().unwrap();
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    // 透传型订阅方不得终止轮询：后面的改写型订阅方仍然生效。
    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "X".to_string(),
            "Y".to_string(),
            "Z".to_string(),
            "W".to_string()
        ]
    );
}

#[tokio::test]
async fn protected_sections_survive_transform_rewrite() {
    // 改写结果覆盖全部动态段（测试段 + 三个内置段），保护段仍按原文本恢复。
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::sync(|_, _| {
            Ok(SystemPromptTransformDecision {
                system_prompt: vec![
                    "X".to_string(),
                    "Y".to_string(),
                    "Z".to_string(),
                    "W".to_string(),
                    "V".to_string(),
                    "U".to_string(),
                ],
            })
        }))
        .await;
    let _guard = env_lock().await;
    service
        .api
        .register_section(named_section("plain", 0, "s"))
        .unwrap();
    service
        .api
        .register_section(named_section("session_guidance", 10, "G"))
        .unwrap();
    service
        .api
        .register_section(named_section("frc", 20, "F"))
        .unwrap();

    // 普通段（含三个内置段）被改写成 X / Y / Z / W / V / U，保护段按原文本恢复：
    // 段名清单前三项是内置前言、harness 与 plain，session_guidance 与 frc 分别落在输出位置 3、4。
    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "X".to_string(),
            "Y".to_string(),
            "Z".to_string(),
            "G".to_string(),
            "F".to_string(),
            "U".to_string()
        ]
    );
}

#[tokio::test]
async fn protected_sections_restore_by_tail_alignment_when_hook_appends() {
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::sync(|_, _| {
            Ok(SystemPromptTransformDecision {
                system_prompt: vec![
                    "X".to_string(),
                    "Y".to_string(),
                    "Z".to_string(),
                    "W".to_string(),
                    "extra".to_string(),
                    "A".to_string(),
                    "B".to_string(),
                ],
            })
        }))
        .await;
    let _guard = env_lock().await;
    service
        .api
        .register_section(named_section("plain", 0, "s"))
        .unwrap();
    service
        .api
        .register_section(named_section("summarize_tool_results", 10, "S"))
        .unwrap();
    service
        .api
        .register_section(named_section("frc", 20, "F"))
        .unwrap();

    // hook 追加了一段：尾部位置整体后移，保护段仍按尾部索引恢复。
    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "X".to_string(),
            "Y".to_string(),
            "Z".to_string(),
            "W".to_string(),
            "S".to_string(),
            "F".to_string(),
            "B".to_string()
        ]
    );
}

#[tokio::test]
async fn protected_sections_restore_with_template_prefix() {
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::sync(|_, _| {
            Ok(SystemPromptTransformDecision {
                system_prompt: vec![
                    "X".to_string(),
                    "Y".to_string(),
                    "Z".to_string(),
                    "W".to_string(),
                    "V".to_string(),
                ],
            })
        }))
        .await;
    let _guard = env_lock().await;
    service
        .api
        .register_section(named_section("plain", 0, "s"))
        .unwrap();
    // 空段被过滤：既不进入段名清单，也不占尾部位置。
    service
        .api
        .register_section(named_section("empty", 10, ""))
        .unwrap();
    service
        .api
        .register_section(named_section("frc", 20, "F"))
        .unwrap();
    service
        .api
        .register_system_prompt_template("T".to_string())
        .unwrap();

    // 组装结果是模板前缀 + 五个动态段 [T, 前言, harness, s, F]，段名清单只有五项
    // [product_preamble, harness, plain, frc, env_info_simple]，保护段的尾部基准要加上模板前缀：
    // frc 取 original[1 + 3] = F，若忽略模板前缀会错位恢复成别的段。模板不是保护段。
    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        vec![
            "X".to_string(),
            "Y".to_string(),
            "Z".to_string(),
            "F".to_string(),
            "V".to_string()
        ]
    );
}

#[tokio::test]
async fn truncated_transform_result_keeps_the_original_prompt() {
    let (_runtime, service) =
        mounted_prompt(Listener::<SystemPromptTransformEvent>::sync(|_, _| {
            Ok(SystemPromptTransformDecision {
                system_prompt: vec!["X".to_string()],
            })
        }))
        .await;
    let _guard = env_lock().await;
    service
        .api
        .register_section(named_section("plain", 0, "s"))
        .unwrap();
    service
        .api
        .register_section(named_section("session_guidance", 10, "G"))
        .unwrap();

    // 改写结果比动态段还短，尾部无法对齐：丢弃改写，保留原提示词。
    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        expected_prompt(None, &["s", "G"])
    );
}

#[tokio::test]
async fn transform_hook_fails_open_after_an_erroring_subscriber() {
    let (_runtime, root) = support::runtime();
    // waterfall 分发：某个订阅方报错即终止链条，分发失败按 fail-open 保留原提示词。
    let failing: Listener<SystemPromptTransformEvent> =
        Listener::sync(|_, _| Err(CallbackError::new("boom")));
    let rewrite: Listener<SystemPromptTransformEvent> = Listener::sync(|_, _| {
        Ok(SystemPromptTransformDecision {
            system_prompt: vec!["X".to_string(), "Y".to_string(), "Z".to_string()],
        })
    });
    for (name, listener) in [("test.failing", failing), ("test.rewrite", rewrite)] {
        root.plugin(
            FunctionPlugin::new(name, move |ctx: PluginRunContext, _: Arc<()>| {
                ctx.on(listener.clone().options(ListenerOptions::global()))
                    .unwrap();
                async { Ok::<_, Infallible>(()) }
            }),
            (),
        )
        .await
        .unwrap();
    }
    root.plugin(ContextPromptPlugin, ()).await.unwrap();
    let service = root.service_snapshot::<ContextPromptService>().unwrap();
    let _guard = env_lock().await;
    service.api.register_section(section(0, "s")).unwrap();

    // 分发失败按 fail-open 保留组装出的原提示词。
    assert_eq!(
        service
            .api
            .get_system_prompt(&SessionId::from("session"), opts("m"))
            .await
            .unwrap(),
        expected_prompt(None, &["s"])
    );
}
