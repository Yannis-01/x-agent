//! 用模型实现的两项能力：auto 模式的分类器和审批风险解释。
pub mod support;
use codeagent_plugin_permission::contracts::permission::{
    DecisionVote, Evaluation, ModeBinding, PermissionError, PermissionFuture, PermissionMode,
    SessionPaths, SessionSnapshot,
};
use codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::WorkingDirectories;
use codeagent_plugin_permission::permission_evaluate::complete_model_text::{
    CompleteModelText, ModelTextError, ModelTextFuture, share,
};
use codeagent_plugin_permission::permission_evaluate::config::{
    PermissionSettings, ReadPermissionSettings,
};
use codeagent_plugin_permission::permission_modes::{
    AutoClassifier, AutoClassify, AutoMode, ModelAutoClassifier, parse_auto_classify_reply,
};
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    ExplainPermission, ManagePermissionApproval, PermissionExplainFailure,
    PermissionExplainOutcome, PermissionExplanation, PermissionRisk,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::permission_approval::explain_permission::{
    ModelPermissionExplainer, parse_explanation,
};
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use cordis_plugin_sdk::PreparedPlugin;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use support::permission_approval::{TestManager, request};
use support::permission_evaluate::{request as tool_call, runtime, scope};

/// 固定返回一段文本的模型入口。
struct FixedCompletion(&'static str);
impl CompleteModelText for FixedCompletion {
    fn complete_text<'a>(
        &'a self,
        _: Option<&'a str>,
        _: &'a str,
        _: &'a str,
    ) -> ModelTextFuture<'a> {
        Box::pin(async move { Ok(self.0.to_owned()) })
    }
}

/// 按给定类别失败并记录调用次数的模型入口；错误原文带有不应外泄的标记。
struct FailingCompletion(ModelTextError, Arc<AtomicUsize>);
impl CompleteModelText for FailingCompletion {
    fn complete_text<'a>(
        &'a self,
        _: Option<&'a str>,
        _: &'a str,
        _: &'a str,
    ) -> ModelTextFuture<'a> {
        let error = self.0.clone();
        let calls = self.1.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(error)
        })
    }
}

/// 读取失败的配置入口。
struct FailingSettings;
impl ReadPermissionSettings for FailingSettings {
    fn read_permission_settings(
        &self,
        _: Option<&std::path::Path>,
    ) -> PermissionFuture<'_, PermissionSettings> {
        Box::pin(async {
            Err(PermissionError::StoreFailure(
                "secret settings detail".into(),
            ))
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
    let failing = ModelAutoClassifier::new(share(FailingCompletion(
        ModelTextError::Failed,
        Arc::new(AtomicUsize::new(0)),
    )));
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
    assert_eq!(
        parse_explanation(r#"{"explanation":"x","risk":"medium"}"#)
            .unwrap()
            .risk,
        PermissionRisk::Medium
    );
    assert!(parse_explanation(r#"{"explanation":"x","risk":"EXTREME"}"#).is_none());
    assert!(parse_explanation(r#"{"explanation":"x","risk":""}"#).is_none());
    assert!(parse_explanation(r#"{"explanation":"x"}"#).is_none());
    assert!(parse_explanation(r#"{"explanation":"x","risk":"LOW","extra":1}"#).is_some());
    assert!(parse_explanation("not json").is_none());
    // 序列化后的字段名与接口规格一致。
    let wire = serde_json::to_value(&explanation).unwrap();
    assert_eq!(wire["risk"], json!("HIGH"));
    assert_eq!(wire["riskDesc"], json!("释放磁盘空间"));
}

async fn mount_approval(
    root: &cordis_plugin_sdk::Context,
) -> (cordis_plugin_sdk::FiberHandle, TestManager) {
    support::session::mount(root).await;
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
    explainer_with(
        root,
        share(FixedCompletion(reply)),
        Arc::new(FixedSettings(PermissionSettings {
            explainer_enabled: enabled,
            ..PermissionSettings::default()
        })),
    )
}

/// 使用指定的模型入口和配置入口创建解释器。
fn explainer_with(
    root: &cordis_plugin_sdk::Context,
    completion: Arc<dyn CompleteModelText>,
    settings: Arc<dyn ReadPermissionSettings>,
) -> ModelPermissionExplainer {
    ModelPermissionExplainer::new(root.clone(), completion, settings)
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
    let generated = |text: &'static str, risk| {
        PermissionExplainOutcome::Generated(PermissionExplanation {
            text: text.into(),
            risk,
            risk_desc: "完成用户的要求".into(),
        })
    };
    assert_eq!(
        explainer(&rt.context(), good, true)
            .explain_permission(&id)
            .await
            .unwrap(),
        generated("运行一个命令", PermissionRisk::Medium)
    );
    // 功能开关关闭、请求不存在、回复无法解析时分别给出对应原因。
    let unavailable = |failure| PermissionExplainOutcome::Unavailable(failure);
    assert_eq!(
        explainer(&rt.context(), good, false)
            .explain_permission(&id)
            .await
            .unwrap(),
        unavailable(PermissionExplainFailure::Disabled)
    );
    assert_eq!(
        explainer(&rt.context(), good, true)
            .explain_permission("missing")
            .await
            .unwrap(),
        unavailable(PermissionExplainFailure::RequestNotFound)
    );
    assert_eq!(
        explainer(&rt.context(), "I cannot help", true)
            .explain_permission(&id)
            .await
            .unwrap(),
        unavailable(PermissionExplainFailure::InvalidResponse)
    );
    owner.dispose().await.unwrap();
}
/// SDV for the feature switch of risk explanations.
/// # Brief
/// The switch defaults to on: a missing or null value still calls the model, and only an explicit
/// false keeps the request from the model. The model entry counts every call.
#[tokio::test]
async fn sdv_explainer_disabled_never_calls_model() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    let id = m
        .create_permission_ask(request("disabled"))
        .await
        .unwrap()
        .request
        .id;
    for (enabled, expected_enabled) in [(None, true), (Some(false), false), (Some(true), true)] {
        let calls = Arc::new(AtomicUsize::new(0));
        let outcome = explainer_with(
            &rt.context(),
            Arc::new(FailingCompletion(ModelTextError::Failed, calls.clone())),
            Arc::new(FixedSettings(match enabled {
                Some(enabled) => PermissionSettings {
                    explainer_enabled: enabled,
                    ..PermissionSettings::default()
                },
                // 没有读到开关值时，解析结果就是 PermissionSettings 的默认值。
                None => PermissionSettings::default(),
            })),
        )
        .explain_permission(&id)
        .await
        .unwrap();
        if expected_enabled {
            assert_eq!(
                outcome,
                PermissionExplainOutcome::Unavailable(PermissionExplainFailure::ModelFailed)
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        } else {
            assert_eq!(
                outcome,
                PermissionExplainOutcome::Unavailable(PermissionExplainFailure::Disabled)
            );
            assert_eq!(
                calls.load(Ordering::SeqCst),
                0,
                "the model ran while disabled"
            );
        }
    }
    owner.dispose().await.unwrap();
}

/// SDV for the failure stages of risk explanations.
/// # Brief
/// Settings, lookup, call and timeout failures each map to their own fixed reason; the original
/// error text never becomes the reason.
#[tokio::test]
async fn sdv_explainer_distinguishes_failure_stages() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    let id = m
        .create_permission_ask(request("stages"))
        .await
        .unwrap()
        .request
        .id;
    for (error, expected) in [
        (ModelTextError::Unavailable { stage: codeagent_plugin_permission::permission_evaluate::complete_model_text::ModelTextStage::Lookup }, PermissionExplainFailure::ModelUnavailable),
        (ModelTextError::Unavailable { stage: codeagent_plugin_permission::permission_evaluate::complete_model_text::ModelTextStage::Bind }, PermissionExplainFailure::ModelUnavailable),
        (ModelTextError::Unavailable { stage: codeagent_plugin_permission::permission_evaluate::complete_model_text::ModelTextStage::Prepare }, PermissionExplainFailure::ModelUnavailable),
        (ModelTextError::EmptyResponse, PermissionExplainFailure::ModelUnavailable),
        (ModelTextError::Failed, PermissionExplainFailure::ModelFailed),
        (ModelTextError::Timeout, PermissionExplainFailure::Timeout),
    ] {
        let outcome = explainer_with(
            &rt.context(),
            Arc::new(FailingCompletion(error.clone(), Arc::new(AtomicUsize::new(0)))),
            Arc::new(FixedSettings(PermissionSettings {
                explainer_enabled: true,
                ..PermissionSettings::default()
            })),
        )
        .explain_permission(&id)
        .await
        .unwrap();
        assert_eq!(
            outcome,
            PermissionExplainOutcome::Unavailable(expected),
            "{error:?}"
        );
    }
    let settings = explainer_with(
        &rt.context(),
        Arc::new(FailingCompletion(
            ModelTextError::Failed,
            Arc::new(AtomicUsize::new(0)),
        )),
        Arc::new(FailingSettings),
    )
    .explain_permission(&id)
    .await
    .unwrap();
    assert_eq!(
        settings,
        PermissionExplainOutcome::Unavailable(PermissionExplainFailure::SettingsUnavailable)
    );
    owner.dispose().await.unwrap();
}

/// SDV for unusable risk explanation replies.
/// # Brief
/// Empty, non-JSON, incomplete and out-of-range replies are rejected instead of being shown.
#[tokio::test]
async fn sdv_explainer_rejects_invalid_model_reply() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    let id = m
        .create_permission_ask(request("invalid"))
        .await
        .unwrap()
        .request
        .id;
    for reply in [
        "",
        "   ",
        "not json",
        r#"{"reasoning":"x","risk":"LOW"}"#,
        r#"{"explanation":"   ","risk":"LOW"}"#,
        r#"{"explanation":"x","risk":"EXTREME"}"#,
        r#"{"explanation":"x","risk":""}"#,
        r#"{"explanation":"x"}"#,
    ] {
        let outcome = explainer(&rt.context(), reply, true)
            .explain_permission(&id)
            .await
            .unwrap();
        assert_eq!(
            outcome,
            PermissionExplainOutcome::Unavailable(PermissionExplainFailure::InvalidResponse),
            "reply: {reply:?}"
        );
    }
    owner.dispose().await.unwrap();
}
