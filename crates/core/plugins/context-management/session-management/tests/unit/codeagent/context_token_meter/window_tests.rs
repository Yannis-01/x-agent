//! 窗口解析优先级：模型能力声明 → 模型族规则表 → 默认保守窗口。

use super::*;

fn model(model_id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some("provider".into()),
        model_id: model_id.into(),
    }
}

#[test]
fn declared_window_wins_over_the_family_table() {
    let declared = ModelCapabilities {
        context_window: Some(123_456),
        ..ModelCapabilities::default()
    };
    let limits = resolve_window_limits(Some(&declared), &model("claude-sonnet-4-5"));
    assert_eq!(limits.context_window, 123_456);
    assert_eq!(limits.max_input, 123_456);
    // 未声明输出上限时按窗口 1/4、绝对 32k 封顶。
    assert_eq!(limits.max_output, 30_864);
}

#[test]
fn declared_input_and_output_limits_are_honored() {
    let declared = ModelCapabilities {
        context_window: Some(500_000),
        max_input_tokens: Some(400_000),
        max_output_tokens: Some(16_384),
        ..ModelCapabilities::default()
    };
    let limits = resolve_window_limits(Some(&declared), &model("gemini-2.5-pro"));
    assert_eq!(limits.context_window, 500_000);
    assert_eq!(limits.max_input, 400_000);
    assert_eq!(limits.max_output, 16_384);
}

#[test]
fn zero_or_missing_declaration_falls_back_to_the_family_table() {
    let zeroed = ModelCapabilities {
        context_window: Some(0),
        ..ModelCapabilities::default()
    };
    let claude = resolve_window_limits(Some(&zeroed), &model("claude-sonnet-4-5"));
    assert_eq!(claude.context_window, DEFAULT_CONTEXT_WINDOW);

    let gemini = resolve_window_limits(None, &model("Gemini-2.5-Pro"));
    assert_eq!(gemini.context_window, LARGE_CONTEXT_WINDOW);

    // 未命中任何模型族：默认窗口，输出按 32k 封顶。
    let unknown = resolve_window_limits(None, &model("zhipu/glm-5.4"));
    assert_eq!(unknown.context_window, DEFAULT_CONTEXT_WINDOW);
    assert_eq!(unknown.max_input, DEFAULT_CONTEXT_WINDOW);
    assert_eq!(unknown.max_output, MAX_OUTPUT_CAP);
}
