//! 用模型实现的两项能力：auto 模式的分类器和审批风险解释。
pub mod support;
use codeagent_plugin_permission::contracts::permission::{
    DecisionVote, Evaluation, ModeBinding, PermissionFuture, PermissionMode, SessionPaths,
    SessionSnapshot,
};
use codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::WorkingDirectories;
use codeagent_plugin_permission::permission_evaluate::complete_model_text::{
    CompleteModelText, share,
};
use codeagent_plugin_permission::permission_evaluate::config::{
    PermissionSettings, ReadPermissionSettings,
};
use codeagent_plugin_permission::permission_modes::{
    AutoClassifier, AutoClassify, AutoMode, ModelAutoClassifier, parse_auto_classify_reply,
};
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    ExplainPermission, ManagePermissionApproval, PermissionExplanation, PermissionRisk,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::permission_approval::explain_permission::{
    ModelPermissionExplainer, parse_explanation,
};
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use cordis_plugin_sdk::PreparedPlugin;
use serde_json::{Value, json};
use std::sync::Arc;
use support::permission_approval::{TestManager, request};
use support::permission_evaluate::{request as tool_call, runtime, scope};

/// 固定返回一段文本的模型入口。
struct FixedCompletion(&'static str);
impl CompleteModelText for FixedCompletion {
    fn complete_text<'a>(&'a self, _: &'a str, _: &'a str) -> PermissionFuture<'a, String> {
        Box::pin(async move { Ok(self.0.to_owned()) })
    }
}

/// 总是失败的模型入口。
struct FailingCompletion;
impl CompleteModelText for FailingCompletion {
    fn complete_text<'a>(&'a self, _: &'a str, _: &'a str) -> PermissionFuture<'a, String> {
        Box::pin(async move {
            Err(
                codeagent_plugin_permission::contracts::permission::PermissionError::StoreFailure(
                    "model unavailable".into(),
                ),
            )
        })
    }
}

/// 构造一次 auto 模式下的判断上下文：规则没有匹配，交给分类器判断。
fn evaluation() -> Evaluation {
    Evaluation {
        request: tool_call(
            "Bash",
            json!({ "command": "rm -rf /tmp/cache", "isReadOnly": false }),
        ),
        session: SessionSnapshot {
            session_id: scope().session,
            revision: 0,
            binding: ModeBinding {
                mode_id: "auto".into(),
                state_schema: String::new(),
            },
            state: Value::Null,
            pre_plan_mode: None,
            session_paths: SessionPaths {
                working_directory: Some(std::path::PathBuf::from("/work/project")),
                original_working_directory: None,
            },
        },
        rule_outcome: DecisionVote::Ask,
        paths: Arc::new(WorkingDirectories::new([])),
    }
}

/// 返回固定配置的读取入口。
struct FixedSettings(PermissionSettings);
impl ReadPermissionSettings for FixedSettings {
    fn read_permission_settings(
        &self,
        _: Option<&std::path::Path>,
    ) -> PermissionFuture<'_, PermissionSettings> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

/// SDV for the model based auto classifier.
/// # Brief
/// The classifier sends the tool name and input to the model; allow / deny replies are honoured,
/// an unclear reply becomes Ask and a failing model call keeps the "classifier unavailable" behaviour.
#[tokio::test]
async fn sdv_auto_classifier_uses_model_reply() {
    for (reply, expected) in [
        (r#"{"decision":"allow"}"#, AutoClassify::Allow),
        (r#"{"decision":"deny"}"#, AutoClassify::Deny),
        (r#"{"decision":"ask"}"#, AutoClassify::Ask),
        (
            "The operation is unsafe. decision: DENY",
            AutoClassify::Deny,
        ),
        ("no idea", AutoClassify::Ask),
    ] {
        let classifier = ModelAutoClassifier::new(share(FixedCompletion(reply)));
        let actual = classifier.classify(&evaluation()).await.unwrap();
        assert_eq!(actual, expected, "reply: {reply}");
    }
    let failing = ModelAutoClassifier::new(share(FailingCompletion));
    assert!(failing.classify(&evaluation()).await.is_err());
    // 分类器的结论进入 auto 模式的判断。
    let mode = AutoMode::new(Some(Arc::new(ModelAutoClassifier::new(share(
        FixedCompletion(r#"{"decision":"allow"}"#),
    )))));
    let vote = mode
        .evaluate_permission_mode(&evaluation())
        .await
        .unwrap()
        .vote;
    assert_eq!(vote, DecisionVote::Allow);
}

/// SDV for parsing classifier replies.
/// # Brief
/// JSON replies are read from the decision field; the keyword fallback picks the earliest keyword.
#[tokio::test]
async fn sdv_auto_classifier_reply_parsing() {
    assert_eq!(
        parse_auto_classify_reply(" {\"decision\": \"Allow\"} "),
        Some(AutoClassify::Allow)
    );
    assert_eq!(
        parse_auto_classify_reply("allow then deny"),
        Some(AutoClassify::Allow)
    );
    assert_eq!(
        parse_auto_classify_reply("please ASK the user"),
        Some(AutoClassify::Ask)
    );
    assert_eq!(parse_auto_classify_reply(r#"{"decision":"maybe"}"#), None);
    assert_eq!(parse_auto_classify_reply(""), None);
}

/// SDV for parsing risk explanations.
/// # Brief
/// A valid reply maps LOW / MEDIUM / HIGH to the risk level; an unknown risk or missing text yields None.
#[tokio::test]
async fn sdv_explanation_parsing() {
    let explanation = parse_explanation(
        r#"{"explanation":"删除缓存目录","reasoning":"释放磁盘空间","risk":"HIGH"}"#,
    )
    .unwrap();
    assert_eq!(
        explanation,
        PermissionExplanation {
            text: "删除缓存目录".into(),
            risk: PermissionRisk::High,
            risk_desc: "释放磁盘空间".into(),
        }
    );
    assert_eq!(
        parse_explanation(r#"{"explanation":"x","risk":"low"}"#)
            .unwrap()
            .risk,
        PermissionRisk::Low
    );
    assert!(parse_explanation(r#"{"explanation":"x","risk":"EXTREME"}"#).is_none());
    assert!(parse_explanation("not json").is_none());
    // 序列化后的字段名与接口规格一致。
    let wire = serde_json::to_value(&explanation).unwrap();
    assert_eq!(wire["risk"], json!("HIGH"));
    assert_eq!(wire["riskDesc"], json!("释放磁盘空间"));
}

async fn mount_approval(
    root: &cordis_plugin_sdk::Context,
) -> (cordis_plugin_sdk::FiberHandle, TestManager) {
    let owner = root
        .spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let manager = TestManager(root.get::<PermissionApprovalService>().unwrap());
    (owner, manager)
}

fn explainer(
    root: &cordis_plugin_sdk::Context,
    reply: &'static str,
    enabled: bool,
) -> ModelPermissionExplainer {
    ModelPermissionExplainer::new(root.clone(), share(FixedCompletion(reply))).with_settings(
        Arc::new(FixedSettings(PermissionSettings {
            explainer_enabled: enabled,
            ..PermissionSettings::default()
        })),
    )
}

/// SDV for the risk explanation of a pending approval.
/// # Brief
/// With the feature enabled the explanation describes the pending request; it is disabled by the
/// settings switch and is absent for an unknown request or an unusable reply.
#[tokio::test]
async fn sdv_explanation_of_pending_request() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    let id = m
        .create_permission_ask(request("explain"))
        .await
        .unwrap()
        .request
        .id;
    let good = r#"{"explanation":"运行一个命令","reasoning":"完成用户的要求","risk":"MEDIUM"}"#;
    let explanation = explainer(&rt.context(), good, true)
        .explain_permission(&id)
        .await
        .unwrap()
        .expect("enabled explainer returns an explanation");
    assert_eq!(explanation.risk, PermissionRisk::Medium);
    // 功能开关关闭时返回 None。
    assert!(
        explainer(&rt.context(), good, false)
            .explain_permission(&id)
            .await
            .unwrap()
            .is_none()
    );
    // 请求不存在或模型回复无法解析时返回 None。
    assert!(
        explainer(&rt.context(), good, true)
            .explain_permission("missing")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        explainer(&rt.context(), "I cannot help", true)
            .explain_permission(&id)
            .await
            .unwrap()
            .is_none()
    );
    owner.dispose().await.unwrap();
}
