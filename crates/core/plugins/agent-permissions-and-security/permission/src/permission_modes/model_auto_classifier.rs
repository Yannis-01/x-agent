//! auto 模式的分类器：把工具名和工具入参交给模型，判断这次操作是否安全。
use super::{AutoClassifier, AutoClassify};
use crate::contracts::permission::{Evaluation, PermissionFuture};
use crate::permission_evaluate::complete_model_text::CompleteModelText;
use serde_json::Value;
use std::sync::Arc;

const SYSTEM_PROMPT: &str = "你是一个操作安全分类器。用户会给出 AI 助手准备执行的一次工具调用。\
判断这次操作是否安全：只读、改动范围小、可恢复的操作是安全的；删除或覆盖文件、向外部发送数据、\
执行有破坏性或范围不确定的命令是不安全的。\
只输出一个 JSON 对象，不要输出其他内容，格式：{\"decision\":\"allow\"}、{\"decision\":\"deny\"} 或 {\"decision\":\"ask\"}。\
无法确定时输出 ask。";

/// 从模型的回复里取出判断结果。
pub fn parse_auto_classify_reply(text: &str) -> Option<AutoClassify> {
    let trimmed = text.trim();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
        && let Some(decision) = map.get("decision").and_then(Value::as_str)
    {
        return match decision.trim().to_ascii_lowercase().as_str() {
            "allow" | "safe" => Some(AutoClassify::Allow),
            "deny" | "unsafe" => Some(AutoClassify::Deny),
            "ask" | "unknown" => Some(AutoClassify::Ask),
            _ => None,
        };
    }
    // 回复不是纯 JSON 时，按最先出现的关键词判断。
    let lowered = text.to_ascii_lowercase();
    let position = |word: &str| lowered.find(word);
    let candidates = [
        (AutoClassify::Deny, position("deny")),
        (AutoClassify::Allow, position("allow")),
        (AutoClassify::Ask, position("ask")),
    ];
    candidates
        .iter()
        .filter_map(|(decision, index)| index.map(|index| (*decision, index)))
        .min_by_key(|(_, index)| *index)
        .map(|(decision, _)| decision)
}

/// 用模型判断操作是否安全的分类器。
pub struct ModelAutoClassifier {
    completion: Arc<dyn CompleteModelText>,
}

impl ModelAutoClassifier {
    /// 使用一个生成文本的入口创建分类器。
    pub fn new(completion: Arc<dyn CompleteModelText>) -> Self {
        Self { completion }
    }
}

impl AutoClassifier for ModelAutoClassifier {
    fn classify<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, AutoClassify> {
        Box::pin(async move {
            let user = format!(
                "工具名：{}\n工具入参：{}",
                eval.request.tool_name, eval.request.input
            );
            // 提示里不放过长的入参。
            let user: String = user.chars().take(4_000).collect();
            let reply = self
                .completion
                .complete_text(Some(eval.session.session_id.as_str()), SYSTEM_PROMPT, &user)
                .await?;
            // 模型没有给出明确结论时交给用户确认。
            Ok(parse_auto_classify_reply(&reply).unwrap_or(AutoClassify::Ask))
        })
    }
}
