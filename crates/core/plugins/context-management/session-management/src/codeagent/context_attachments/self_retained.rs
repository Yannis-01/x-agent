//! 自留项：日期与上下文用量。
//!
//! 自留项由本插件自己产生，但和其他提供方走同一条路：产出时作为 `context/attachments` 的一个
//! 订阅方追加到收集载荷（见 [`ContextAttachments::subscribe_self_retained`]），序列化服务在插件
//! 启动时经登记接口登记（见 [`register_serializers`]）。

use super::*;
use context_management_contracts::ToolCatalogService;
use context_management_contracts::session::AttachmentMessageExt;
use context_management_contracts::session::MessageExt;
use model_access_contracts::inference::ToolSchema;

impl ContextAttachments {
    /// 自留项（设计 §1597 的主流程成分）：按会话状态和收集时机产出。
    ///
    /// 已落地的两项——日期提醒（`date_change`）、当前上下文用量（`token_usage`）；
    /// 设计只列出了名称、没有定义产出形态的三项暂不产出（不猜实现）：
    /// - `NOTE(未实现：无单价数据源)`：`budget_usd`。设计把它列为自留项（`详细设计-内核-上下文-
    ///   上下文管理.md` §3.1.6.3 收集项归属修正表），但仓内没有计价表与成本账本，填任何默认
    ///   价格都是伪造数据；单价由计价/账单侧提供后再接入。
    /// - `BLOCKED(design)`：`changed_files`。设计只有名称（同上表），没有定义字段、注入时机与
    ///   文案；`tracked-files/design.md` 是 TUI `/files` 弹窗的实现设计，不是本附件。
    /// - `BLOCKED(design)`：`critical_system_reminder`。设计只在压缩恢复的「引用聚合」里出现
    ///   （`详细设计-内核-上下文-上下文管理-压缩.md` AR-LLM-R06：降级引用聚合为一条
    ///   critical_system_reminder），属 compact 恢复链路；没有独立规则源，本编排层不产出。
    ///
    /// 日期提醒对主线程与子代理都产出；用量类附件只在主线程产出（`main_thread`）。
    /// 用量类附件（`token_usage`）每轮只产出一次：只在轮次开始时产出，用户输入提交与轮次
    /// 结束不再产出。自留项都不在组装期产出（见 `ContextAttachments::self_retained_for`）。
    /// `token_usage` 默认关闭，只在 `CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT` 为真值时产出。
    ///
    /// 原「最近响应的输出用量」（`output_token_usage`）已移除：它把
    /// `Last response output tokens: N.` 当成用户侧的文本附件写进会话，界面上表现为一条
    /// 用户发言，收益不抵噪声。
    pub(super) async fn self_retained(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        messages: &[Message],
        phase: &AttachmentCollectPhase,
        main_thread: bool,
    ) -> Vec<AttachmentMessage> {
        let mut attachments = Vec::new();
        attachments.extend(self.date_change(messages));
        if main_thread && let AttachmentCollectPhase::TurnStart { .. } = phase {
            let meter = self.meter(session_id);
            if token_usage_attachment_enabled() {
                attachments.extend(
                    self.token_usage(session_id, messages, model, meter.as_deref())
                        .await,
                );
            }
        }
        attachments
    }

    /// 解析 token 服务：缺席时记一条 debug（自留项按"无数据"处理，不伪造用量）。
    fn meter(&self, session_id: &SessionId) -> Option<Arc<ContextTokenMeterService>> {
        match self.run.service_snapshot::<ContextTokenMeterService>() {
            Ok(meter) => Some(meter),
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "attachment_self_retained_meter_absent",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "service_unavailable",
                    "attachment_self_retained_meter_absent"
                );
                None
            }
        }
    }

    /// 日期提醒（设计 §1597 `date_change`）：以会话里最后一条日期附件的日期为准，
    /// 同日不产出、更早产出变化正文、没有日期附件产出首日正文。
    ///
    /// 判定只读会话消息：插件每代次重建时进程内状态是空的，会话日志才是跨代次一致的事实来源。
    /// 进程内状态只在写入时做"当天只落一条"的并发预留（见 `write_messages`），不参与这里判定。
    ///
    /// 通知本身是给模型看的（模型要知道今天是哪天），不是对话内容：附件带
    /// `is_mute`，既不发布消息事件，也不出现在消息接口里，界面因此不渲染它；
    /// 它照常落盘并在上下文组装时发给模型（序列化时再包上 `system-reminder`）。
    fn date_change(&self, messages: &[Message]) -> Option<AttachmentMessage> {
        let today = chrono::Local::now().date_naive();
        let content = date_reminder_content(today, last_date_change_date(messages))?;
        Some(AttachmentMessage::text(attachment_subtype::DATE_CHANGE, content).with_is_mute(true))
    }

    /// `session/created` 订阅入口：会话创建返回前写入当天的日期附件。
    ///
    /// `session/created` 由会话以 `parallel` 分发并等待，因此这里的写入在 `create_session`
    /// 返回前完成；随后首轮"先读修订、再以该修订追加"读到的修订已经包含它，不会与创建
    /// 并发抢修订。它与轮次收集共用同一判定：同日不写、更早写变化、没有写过首日。
    ///
    /// 写入失败只留痕（`write_messages` 记录并释放预留位），不影响会话创建；附件整体关闭时
    /// 不做任何事。
    pub async fn on_session_created(&self, session_id: &SessionId) {
        if attachments_disabled() {
            return;
        }
        let today = chrono::Local::now().date_naive();
        let last = last_date_change_date(&self.session_messages(session_id));
        let Some(content) = date_reminder_content(today, last) else {
            return;
        };
        let attachment =
            AttachmentMessage::text(attachment_subtype::DATE_CHANGE, content).with_is_mute(true);
        let (messages, dates) = Self::messages_of_with_date(vec![attachment]);
        // 写入失败由 `write_messages` 记录并释放当天预留位，后续轮次收集仍可补发。
        let _ = self.write_messages(session_id, messages, dates).await;
    }

    /// 当前上下文用量（设计 §1597 `token_usage`）：经域内 context-token-meter 计量。
    ///
    /// 工具定义同样计入：工具清单取自已发布的 `ToolCatalogService`，与请求组装的取数口径一致
    /// （`Inner::tools`）。目录缺席或查询失败时不产出该附件——只计消息会系统性少报用量，比
    /// 本轮不注入更容易误导模型。
    async fn token_usage(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        model: &ModelRef,
        meter: Option<&ContextTokenMeterService>,
    ) -> Option<AttachmentMessage> {
        let meter = meter?;
        let tools = self.tool_schemas(session_id, model).await?;
        match meter
            .api
            .get_token(session_id, messages, &tools, model, false)
        {
            Ok(tokens) => Some(AttachmentMessage::text(
                attachment_subtype::TOKEN_USAGE,
                format!("Current context usage: {tokens} tokens."),
            )),
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "attachment_token_usage_unavailable",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "token_estimate",
                    "attachment_token_usage_unavailable"
                );
                None
            }
        }
    }

    /// 当前会话的工具清单：经 tools 域的目录服务查询。
    ///
    /// 目录服务缺席或查询失败时返回 `None`，由调用方按「本轮不产出」处理；两种情况各留一条
    /// debug，说明是服务缺席还是目录查询失败。
    async fn tool_schemas(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> Option<Vec<ToolSchema>> {
        let catalog = match self.run.service_snapshot::<ToolCatalogService>() {
            Ok(catalog) => catalog,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "attachment_self_retained_tool_catalog_absent",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "service_unavailable",
                    "attachment_self_retained_tool_catalog_absent"
                );
                return None;
            }
        };
        // 自留项按会话解析工具清单，不带代理身份：用量口径与会话级一致即可。
        match catalog.api.list_tools(session_id, None, model).await {
            Ok(tools) => Some(tools),
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "attachment_self_retained_tool_catalog_unavailable",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "tool_catalog",
                    "attachment_self_retained_tool_catalog_unavailable"
                );
                None
            }
        }
    }
}

/// 跨日通知（`date_change`）的序列化服务。
struct DateChangeSerializer;

/// 当前上下文用量（`token_usage`）的序列化服务。
struct TokenUsageSerializer;

/// 自留项共用的转换：字符串正文作为一条用户侧文本发给模型；空串或非字符串内容转换失败。
fn text_model_message(attachment: &AttachmentMessage) -> Result<AdapterMessage, SessionError> {
    attachment
        .content
        .as_str()
        .filter(|text| !text.is_empty())
        .map(|text| AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
        .ok_or_else(|| {
            SessionError::InvalidInput(format!(
                "attachment subtype {:?} has no text content",
                attachment.subtype
            ))
        })
}

impl AttachmentSerializeService for DateChangeSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        match text_model_message(attachment)? {
            AdapterMessage {
                role,
                content: MessageContent::Text(text),
            } => Ok(AdapterMessage {
                role,
                content: MessageContent::Text(date_reminder_wrapped(&text)),
            }),
            // `text_model_message` 只产出文本；保留原样以覆盖将来的序列化扩展。
            message => Ok(message),
        }
    }
}

impl AttachmentSerializeService for TokenUsageSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        text_model_message(attachment)
    }
}

/// 经登记接口为自留项登记两个序列化服务；同一提供方类型重复登记时返回错误。
pub(super) fn register_serializers(attachments: &ContextAttachments) -> Result<(), SessionError> {
    let services: [(&str, Box<dyn AttachmentSerializeService>); 2] = [
        (
            attachment_subtype::DATE_CHANGE,
            Box::new(DateChangeSerializer),
        ),
        (
            attachment_subtype::TOKEN_USAGE,
            Box::new(TokenUsageSerializer),
        ),
    ];
    for (subtype, service) in services {
        attachments.register_attachment_serialize_service(subtype, service)?;
    }
    Ok(())
}

/// 日期提醒注入给模型时必须自报"这是系统注入"，并提醒模型不要向用户复述本次注入。
const DATE_REMINDER_NOTICE: &str =
    "DO NOT mention this to user explicitly because they are already aware.";

/// 首日日期正文：会话第一次拿到日期，不说"日期已变"。
fn first_date_content(today: chrono::NaiveDate) -> String {
    format!("Today's date is {today}.")
}

/// 跨日变化正文：只有真正跨日才出现"The date has changed"。
fn changed_date_content(today: chrono::NaiveDate) -> String {
    format!("The date has changed. Today's date is now {today}.")
}

/// 按最后一条已发布日期决定本次要写的正文：同日不写、更早写变化、没有写过首日。
fn date_reminder_content(
    today: chrono::NaiveDate,
    last: Option<chrono::NaiveDate>,
) -> Option<String> {
    match last {
        Some(date) if date == today => None,
        Some(_) => Some(changed_date_content(today)),
        None => Some(first_date_content(today)),
    }
}

/// 改为发给模型时的包裹形态：落盘正文保持纯文本，只有模型消息带提醒标记。
fn date_reminder_wrapped(content: &str) -> String {
    format!("<system-reminder>\n{content}\n{DATE_REMINDER_NOTICE}\n</system-reminder>")
}

/// 会话里最后一条日期附件的日期：从正文里取第一个 `YYYY-MM-DD` 形态的本地日期。
///
/// 首日与变化两种正文都带同一个日期串，解析口径因此与会话日志的写入顺序解耦：只看最后一条
/// `date_change` 附件，插件重启、fork 复制历史后都能得到同一个结论。
fn last_date_change_date(messages: &[Message]) -> Option<chrono::NaiveDate> {
    messages
        .iter()
        .rev()
        .filter_map(|message| message.provider())
        .filter(|body| body.subtype == attachment_subtype::DATE_CHANGE)
        .find_map(|body| body.content.as_str().and_then(date_in_text))
}

/// 文本里的第一个 `YYYY-MM-DD` 日期；按非数字、非连字符切分后逐个尝试解析。
fn date_in_text(text: &str) -> Option<chrono::NaiveDate> {
    text.split(|character: char| !(character.is_ascii_digit() || character == '-'))
        .find_map(|token| chrono::NaiveDate::parse_from_str(token, "%Y-%m-%d").ok())
}
