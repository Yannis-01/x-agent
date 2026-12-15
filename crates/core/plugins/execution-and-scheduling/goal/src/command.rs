//! `/goal` 斜杠命令：参数的解析与执行（设计 9.2 节）。
//!
//! 命令只有这一个，名字是 `goal`。用户在 `/goal` 之后输入的文本决定要做什么：查看、创建或替换
//! 目标、设置预算、暂停、恢复、清除。
//!
//! - [`parse`] 把命令之后的文本解析成一个操作（[`Parsed`]），写法不认识时返回用法文本。
//! - [`execute`] 把操作交给 goal 的业务接口，返回要显示给用户的文本。操作成立时说明结果，对
//!   当前状态不成立时同样以文本说明原因（设计 9.2.1 节）：命令入口不使用 HTTP 的状态码。
//! - [`GoalCommand`] 把这两步接到斜杠命令的接口上。
//!
//! [`execute`] 的 `Err` 只用于两种情况，它们不是“对当前状态不成立的操作”：没有待替换的请求
//! 可以确认（[`NO_PENDING`]，按设计规定的原文显示），以及读写目标失败（[`STORE_FAILED`]，目标
//! 没有改动）。目标已经保存、运行没有启动时不算失败，文本说明原因。
//!
//! 需要启动运行的操作（创建、确认替换、恢复、让预算触顶的目标继续）由业务接口直接向 Runtime
//! 提交输入，不经过命令的返回值。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use context_management_contracts::SessionId;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};

use crate::goal::format::{replacement_prompt, status_text};
use crate::goal::service::{
    GoalError, GoalService, KIND_FIRST_TURN, SetOutcome, SubmitError, starts_run,
};
use crate::goal::state::{GoalStatus, OBJECTIVE_MAX_CHARS, Rejection};
/// 命令的名称，用户输入 `/goal` 时使用。
pub const COMMAND_NAME: &str = "goal";

/// 命令的描述，显示在补全列表中。
pub const COMMAND_DESCRIPTION: &str = "查看、创建、暂停、恢复或清除当前会话的目标";

/// `/goal` 的用法文本。
///
/// 依次列出设计 9.2.1 节的十种写法。写法不认识时返回它，前面加一句说明。
pub const USAGE: &str = "用法：\n\
     /goal\n\
     /goal show\n\
     /goal status\n\
     /goal <目标文本>\n\
     /goal --tokens <预算> <目标文本>\n\
     /goal --confirm <目标文本>\n\
     /goal --confirm --tokens <预算> <目标文本>\n\
     /goal budget <预算>\n\
     /goal budget clear\n\
     /goal pause\n\
     /goal resume\n\
     /goal clear\n\
     预算的写法：100k、1.5m 或者不带后缀的数字。";

/// 没有待替换的请求可以确认时返回的原文（设计 9.2.1 节）。
pub const NO_PENDING: &str = "No pending goal replacement to confirm.";

/// 没有会话标识时的提示（设计 Q-09）。
pub const NO_SESSION: &str = "目标只在持久化会话里可用。";

/// 会话里没有目标时的提示。
pub const NO_GOAL: &str = "会话里没有目标。";

/// 装配里没有 Agent Runtime，运行没有启动。
pub const RUNTIME_UNAVAILABLE: &str = "运行时当前不可用。";

/// 会话已有的代理实例与目标启动运行所要求的身份不一致，运行没有启动。
///
/// Runtime 受理输入时核对两项身份：实例标识，以及请求声明了的父代理标识。goal 用会话标识作为
/// 实例标识提交输入；会话已有的实例属于另一个实例标识，或者是一个子代理实例时，两者对不上。
/// 见 [`crate::goal::service::SubmitError::OptionsConflict`]。
pub const OPTIONS_CONFLICT: &str = "这个会话已有的代理实例与目标启动运行所要求的不一致，\
    请重新打开会话后再试。";

/// 目标写入成功之后、提交输入之前被清除，运行没有启动。
pub const GOAL_CLEARED: &str = "目标刚刚被删除。";

/// Runtime 因为其他原因没有受理这条输入。
pub const SUBMIT_FAILED: &str = "运行时没有受理启动请求。";

/// 会话消息服务不在位，goal 上下文附件无法写入。
pub const CONTEXT_UNAVAILABLE: &str = "会话消息服务当前不可用。";

/// goal 上下文附件写入失败，运行没有启动。
pub const CONTEXT_WRITE_FAILED: &str = "目标上下文没有写入成功。";

/// 读写目标失败时的提示。
///
/// 目标没有改动。不转述上游错误的原文：它可能含本机路径。
pub const STORE_FAILED: &str = "目标没有读写成功，请稍后重试。";

/// 一条 `/goal` 命令解析出的操作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    /// 查看当前目标。
    Show,
    /// 创建目标；已有未完成的目标时进入替换确认流程，`confirmed` 为真时执行确认。
    Set {
        /// 目标文本，已去掉首尾空白。
        objective: String,
        /// `--tokens` 给出的 token 预算；没有给出时为空。
        ///
        /// 为空表示不改动预算：新建的目标没有预算；重新提交文本相同的目标时，目标保留现有的
        /// 预算。要清除预算用 [`Parsed::Budget`]（`/goal budget clear`）。
        token_budget: Option<u64>,
        /// 这是用户对替换的确认。
        confirmed: bool,
    },
    /// 设置预算（有值）或清除预算（没有值）。
    Budget {
        /// 新的 token 预算；为空表示清除预算。
        token_budget: Option<u64>,
    },
    /// 暂停目标。
    Pause,
    /// 恢复目标。
    Resume,
    /// 删除目标与待替换记录。
    Clear,
}

/// 解析 `/goal` 之后的文本。
///
/// 判断顺序：
///
/// 1. 去掉首尾空白后为空，或者是 `show`、`status`：查看。这两个词后面不能再有别的参数。
/// 2. 以 `pause`、`resume`、`clear` 开头：对应的操作。它们必须单独出现，后面带别的参数时返回
///    用法文本。
/// 3. 以 `budget` 开头：后面是 `clear` 时清除预算；否则解析预算，解析不了就报错。
/// 4. 以 `--` 开头：逐个读取 `--confirm` 和 `--tokens <预算>`，两个都可以出现，`--tokens` 最多
///    出现一次。其余以 `--` 开头的词报错。剩下的部分是目标文本。
/// 5. 其余：整个文本是目标文本。
///
/// 第 2、3 步里的六个词保留给命令用，不能作为目标文本的开头：以其中的一个作为第一个词的输入
/// 一律按命令解析。
///
/// 目标文本为空，或者有不认识的写法时，返回用法文本，不做任何修改。目标文本去掉首尾空白，
/// 中间的空白保持原样。
pub fn parse(raw_args: &str) -> Result<Parsed, String> {
    let text = raw_args.trim();
    if text.is_empty() {
        return Ok(Parsed::Show);
    }
    // 第一个词决定是不是命令。
    let (word, after) = split_word(text);
    let after = after.trim();
    if !after.is_empty() && matches!(word, "show" | "status" | "pause" | "resume" | "clear") {
        // 查看和控制命令不带参数：后面还有内容说明写法不对。
        return Err(unknown_usage());
    }
    match word {
        "show" | "status" => Ok(Parsed::Show),
        "pause" => Ok(Parsed::Pause),
        "resume" => Ok(Parsed::Resume),
        "clear" => Ok(Parsed::Clear),
        "budget" => parse_budget(after),
        _ if text.starts_with("--") => parse_options(text),
        _ => Ok(objective(text, None, false)),
    }
}

/// 解析 `budget` 之后的部分：`clear` 清除预算，其余是一个预算。
fn parse_budget(rest: &str) -> Result<Parsed, String> {
    if rest == "clear" {
        return Ok(Parsed::Budget { token_budget: None });
    }
    let token_budget = parse_token_budget(rest).ok_or_else(unknown_usage)?;
    Ok(Parsed::Budget {
        token_budget: Some(token_budget),
    })
}

/// 解析带 `--` 选项的文本：`--confirm`、`--tokens <预算>`，最后是目标文本。
fn parse_options(text: &str) -> Result<Parsed, String> {
    let mut rest = text;
    let mut confirmed = false;
    let mut token_budget: Option<u64> = None;
    // 选项必须出现在目标文本之前。遇到第一个不以 `--` 开头的词，剩下的全部是目标文本。
    // 每读过一个选项，`rest` 就以空白开头，所以每次先去掉开头的空白再判断。
    while let Some(option) = rest.trim_start().strip_prefix("--") {
        let (word, after) = split_word(option);
        match word {
            "confirm" => confirmed = true,
            "tokens" => {
                if token_budget.is_some() {
                    return Err(unknown_usage());
                }
                // 预算是下一个词；它可能以 `-` 开头，所以不能当作选项处理。
                let after = after.trim_start();
                let (value, after) = split_word(after);
                token_budget = Some(parse_token_budget(value).ok_or_else(unknown_usage)?);
                rest = after;
                continue;
            }
            _ => return Err(unknown_usage()),
        }
        rest = after;
    }
    // `rest` 是最后一个选项之后的部分，以空白开头。
    let rest = rest.trim();
    if rest.is_empty() {
        return Err(unknown_usage());
    }
    Ok(objective(rest, token_budget, confirmed))
}

/// 去掉文本的首尾空白，构造“提交目标”的操作。
fn objective(text: &str, token_budget: Option<u64>, confirmed: bool) -> Parsed {
    Parsed::Set {
        objective: text.trim().to_owned(),
        token_budget,
        confirmed,
    }
}

/// 把一段文本分成第一个词和它后面的部分。
///
/// 第一个词到第一个空白为止；后面的部分保留原样（包括它开头的空白）。文本以空白开头时第一个词
/// 是空的。
fn split_word(text: &str) -> (&str, &str) {
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    text.split_at(end)
}

/// 写法不认识时的回答：一句说明加用法文本。
fn unknown_usage() -> String {
    format!("无法识别这个写法。{USAGE}")
}

/// 解析预算的写法：`100k`、`1.5m`、`2K`、`1.5M`，或者不带后缀的数字。
///
/// 后缀不区分大小写：`k` 是一千，`m` 是一百万。带正负号或者其他后缀的不接受；换算结果不是整数
/// （例如 `0.5`、`0.0001k`）或者为 0 时返回 `None`。
///
/// 换算按十进制数字位进行，不经过浮点数：`1.005k` 这样的写法用浮点数算会得到 1004.9999…。
pub fn parse_token_budget(text: &str) -> Option<u64> {
    // `places` 是后缀能表示的小数位数：`k` 是三位，`m` 是六位，不带后缀时不能有小数。
    let (digits, multiplier, places) = match text.as_bytes().last()? {
        b'k' | b'K' => (&text[..text.len() - 1], 1_000u64, 3),
        b'm' | b'M' => (&text[..text.len() - 1], 1_000_000, 6),
        b'0'..=b'9' => (text, 1, 0),
        _ => return None,
    };
    // 整数部分不能省略。
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    digits_ok(whole)?;
    // 小数部分只由数字组成：出现第二个小数点或者别的字符时在这里拒绝。
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // `kept` 是参与换算的小数位；超出的那几位必须是 0，否则换算结果不是整数。
    let (kept, dropped) = fraction.split_at(places.min(fraction.len()));
    if !dropped.bytes().all(|byte| byte == b'0') {
        return None;
    }
    // 小数位在右边补零到 `places` 位：`1.5k` 里的 5 是 500 个 token，`1.50k` 也是。
    let fraction = if kept.is_empty() {
        0
    } else {
        kept.parse::<u64>().ok()? * 10u64.pow((places - kept.len()) as u32)
    };
    let whole: u64 = whole.parse().ok()?;
    let total = whole.checked_mul(multiplier)?.checked_add(fraction)?;
    (total > 0).then_some(total)
}

/// 一串数字是否只由十进制数字组成，并且不是空的。
fn digits_ok(digits: &str) -> Option<()> {
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(())
}

impl GoalCommand {
    /// 用 goal 的业务接口构造。
    pub fn new(service: Arc<GoalService>) -> Self {
        Self { service }
    }
}

/// `/goal` 斜杠命令。
pub struct GoalCommand {
    service: Arc<GoalService>,
}

impl SlashCommandHandler for GoalCommand {
    /// 解析并执行一次调用。
    ///
    /// 调用上下文里没有会话标识时直接返回 [`NO_SESSION`]，不读写任何目标。写法不认识时返回
    /// `InvalidArgument`，把用法文本交给调用方显示。读写目标失败时返回 `Failed`：目标没有改动，
    /// 这与“操作对当前状态不成立”不是一回事，后者是一句说明。
    ///
    /// 没有待替换的请求可以确认时返回 [`NO_PENDING`] 的原文（设计 9.2.1 节）。
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(session_id) = context.session_id else {
                return Ok(SlashCommandResult::Text(NO_SESSION.to_owned()));
            };
            let parsed = parse(raw_args).map_err(|usage| {
                SlashCommandError::InvalidArgument(COMMAND_NAME.to_owned(), usage)
            })?;
            let session = SessionId::from(session_id);
            match execute(&self.service, Some(&session), parsed).await {
                Ok(text) => Ok(SlashCommandResult::Text(text)),
                // 设计 9.2.1 节规定这句原文显示给用户；它不是命令执行失败。
                Err(text) if text == NO_PENDING => Ok(SlashCommandResult::Text(text)),
                // 读写目标失败：目标没有改动，如实报告。
                Err(text) => Err(SlashCommandError::Failed(COMMAND_NAME.to_owned(), text)),
            }
        })
    }
}

/// 执行一条已经解析的操作，返回要显示给用户的文本。
///
/// `session` 为空时说明调用方没有会话标识，返回 [`NO_SESSION`]，不读写任何目标。
///
/// 两种结果都以文本返回：操作成立时说明结果，对当前状态不成立时说明原因。`Err` 只用于不是
/// “操作不成立”的两种情况：没有待替换的请求（[`NO_PENDING`]）和读写目标失败
/// （[`STORE_FAILED`]）。运行没有启动时目标已经保存，文本说明原因，不算失败。
///
/// 四种操作在目标写入成功之后启动一次运行：创建、确认替换、恢复，以及让预算触顶的目标因新预算
/// 继续。运行没有启动时目标已经保存，文本说明原因（运行时不可用、会话已有的代理实例与目标启动
/// 运行所要求的身份不一致、目标在提交之前被清除，或者 Runtime 没有受理）。
pub async fn execute(
    service: &GoalService,
    session: Option<&SessionId>,
    parsed: Parsed,
) -> Result<String, String> {
    let Some(session) = session else {
        return Ok(NO_SESSION.to_owned());
    };
    match parsed {
        Parsed::Show => {
            // 读取失败时如实报告：它和“没有目标”不是一回事。
            let goal = service.get(session).await.map_err(store_failed)?;
            Ok(status_text(goal.as_ref()))
        }
        Parsed::Set {
            objective,
            token_budget,
            confirmed,
        } => execute_set(service, session, &objective, token_budget, confirmed).await,
        Parsed::Budget { token_budget } => execute_budget(service, session, token_budget).await,
        Parsed::Pause => change_status(service, session, StatusChange::Pause).await,
        Parsed::Resume => change_status(service, session, StatusChange::Resume).await,
        Parsed::Clear => execute_clear(service, session).await,
    }
}

/// 一次只改目标状态的操作：暂停或恢复。
#[derive(Clone, Copy)]
enum StatusChange {
    Pause,
    Resume,
}

impl StatusChange {
    /// 这个操作对目标当前的状态不成立时，说明原因的文本。
    ///
    /// 状态机对“不是进行中”和“不是已暂停”给出的是通用理由，这里换成针对这个操作的说法。
    fn rejected_text(self, reason: Rejection) -> String {
        match (self, reason) {
            (Self::Pause, Rejection::NotActive) => "只有进行中的目标可以暂停。".to_owned(),
            (Self::Resume, Rejection::NotPaused) => "只有已暂停的目标可以恢复。".to_owned(),
            // 没有目标，或者预算触顶的目标还不能继续：通用的说明已经说清楚了。
            (_, other) => rejected_text(&GoalError::Rejected(other)),
        }
    }
}

/// 提交目标：创建、更新、请求确认替换，或者按确认执行替换。
///
/// 不带 `--tokens`（`token_budget` 为 `None`）表示不改动预算。重新提交文本相同的目标是对现有
/// 目标的更新，这时目标保留现有的预算；要清除预算用 `/goal budget clear`。其余三种情况里目标是
/// 一个新的目标，没有可以沿用的预算，不带 `--tokens` 就是没有预算。
async fn execute_set(
    service: &GoalService,
    session: &SessionId,
    objective: &str,
    token_budget: Option<u64>,
    confirmed: bool,
) -> Result<String, String> {
    // 读不出目标时如实报告：把它当成“没有目标”会让一次本该是更新的提交变成新建。
    let current = service.get(session).await.map_err(store_failed)?;
    // 重新提交文本相同的目标之前，先记下它是否在进行中：业务接口会让暂停（或预算触顶）的
    // 目标在这次提交后回到进行中，那等于一次恢复，需要启动运行。进行中的目标改预算不需要。
    let was_active = current
        .as_ref()
        .is_some_and(|goal| goal.status == GoalStatus::Active);
    // 这次提交是对现有目标的更新：目标存在、没有完成、文本相同，而且不是在确认替换。
    let updates_current = !confirmed
        && current
            .as_ref()
            .is_some_and(|goal| goal.status != GoalStatus::Complete && goal.objective == objective);
    let token_budget = match token_budget {
        Some(budget) => Some(budget),
        // 更新现有目标时没有给出预算：沿用目标现有的预算。
        None if updates_current => current.as_ref().and_then(|goal| goal.token_budget),
        // 新建、请求替换、确认替换：没有给出预算就是没有预算。
        None => None,
    };
    let outcome = match service
        .set(session, objective, token_budget, confirmed)
        .await
    {
        Ok(outcome) => outcome,
        // 没有待替换的请求可以确认：设计 9.2.1 节规定的原文，由调用方原样显示。
        Err(error @ (GoalError::NoPendingReplacement | GoalError::PendingMismatch)) => {
            return Err(rejected_text(&error));
        }
        // 目标文本不合规：对用户的说明，目标没有改动。
        Err(error @ GoalError::Rejected(_)) => return Ok(rejected_text(&error)),
        // 读写失败：目标没有改动，如实报告。
        Err(error) => return Err(store_failed(error)),
    };
    // 说明结果的文本带上目标文本：用户据此确认保存下来的是哪个目标。
    match outcome {
        // 创建和替换总是启动运行（设计 9.2.2 节）。
        SetOutcome::Created(goal) => {
            start_run(service, session, &format!("目标已创建：{}", goal.objective)).await
        }
        SetOutcome::Replaced(goal) => {
            start_run(service, session, &format!("目标已替换：{}", goal.objective)).await
        }
        // 重新提交文本相同的目标：要不要启动运行由 `starts_run` 判断，与 HTTP 接口相同。目标在这次
        // 提交之前不是进行中、之后回到了进行中，等于一次恢复，需要启动。
        SetOutcome::Updated(goal) if starts_run(&outcome, was_active) => {
            start_run(service, session, &format!("目标已更新：{}", goal.objective)).await
        }
        // 目标一直在进行中，或者新预算仍然触顶（保持 `budget_limited`）：只改了预算，不启动运行。
        SetOutcome::Updated(goal) => Ok(format!("目标已更新：{}。", goal.objective)),
        // 确认命令里带上交给业务接口的预算：它就是待替换记录里记下的预算，确认时两者必须一致。
        // 请求替换不属于“更新现有目标”，所以这个预算是用户给出的，没有被沿用替换过。
        SetOutcome::NeedsConfirmation { current, .. } => Ok(replacement_prompt(
            &current.objective,
            objective,
            token_budget,
        )),
    }
}

/// 设置或清除预算。预算触顶的目标因为新预算回到进行中时启动一次运行。
async fn execute_budget(
    service: &GoalService,
    session: &SessionId,
    token_budget: Option<u64>,
) -> Result<String, String> {
    // 只有预算触顶的目标会因为这次修改回到进行中；设置之前先记下它是不是。
    let was_limited = in_status(service, session, GoalStatus::BudgetLimited).await;
    let saved = match token_budget {
        Some(_) => "预算已设置",
        None => "预算已清除",
    };
    // `set_budget` 在新预算仍然不高于已用 token 时拒绝这次修改（上面的分支），所以走到这里时，
    // 预算触顶的目标已经回到进行中。
    let goal = match service.set_budget(session, token_budget).await {
        Ok(goal) => goal.expect("setting a budget returns the updated goal"),
        // 没有目标，或者预算触顶的目标的新预算仍然不高于已用 token：说明原因，预算没有改动。
        Err(error @ GoalError::Rejected(_)) => return Ok(rejected_text(&error)),
        // 读写失败：预算没有改动，如实报告。
        Err(error) => return Err(store_failed(error)),
    };
    if was_limited {
        return start_run(service, session, saved).await;
    }
    debug_assert_ne!(
        goal.status,
        GoalStatus::BudgetLimited,
        "a budget-limited goal either resumes or rejects the new budget"
    );
    Ok(format!("{saved}。"))
}

/// 暂停或恢复目标。恢复目标之后启动一次运行。
async fn change_status(
    service: &GoalService,
    session: &SessionId,
    change: StatusChange,
) -> Result<String, String> {
    let changed = match change {
        StatusChange::Pause => service.pause(session).await,
        StatusChange::Resume => service.resume(session).await,
    };
    match changed {
        Ok(_) => match change {
            StatusChange::Pause => Ok("目标已暂停。".to_owned()),
            StatusChange::Resume => start_run(service, session, "目标已恢复").await,
        },
        // 操作对目标当前的状态不成立：这是对用户的说明，不是失败。目标没有改动。
        Err(GoalError::Rejected(reason)) => Ok(change.rejected_text(reason)),
        // 读写失败：目标没有改动，如实报告。
        Err(error) => Err(store_failed(error)),
    }
}

/// 删除目标与待替换记录。没有目标时同样成功。
async fn execute_clear(service: &GoalService, session: &SessionId) -> Result<String, String> {
    service.clear(session).await.map_err(store_failed)?;
    Ok("目标已删除。".to_owned())
}

/// 目标写入成功之后，启动它的第一次运行，返回 `saved` 加上启动的结果。
///
/// `saved` 说明刚才保存了什么，不带句末标点（例如“目标已创建：<目标文本>”），由这里接着说完
/// 运行有没有启动。提交失败时目标已经保存：说明运行没有启动，以及四种原因里的一种
/// （[`RUNTIME_UNAVAILABLE`]、[`OPTIONS_CONFLICT`]、[`GOAL_CLEARED`]、[`SUBMIT_FAILED`]）。
async fn start_run(
    service: &GoalService,
    session: &SessionId,
    saved: &str,
) -> Result<String, String> {
    match service.submit(session, KIND_FIRST_TURN).await {
        Ok(()) => Ok(format!("{saved}，已启动一次运行。")),
        Err(GoalError::Submit(reason)) => {
            let why = match reason {
                SubmitError::Unavailable => RUNTIME_UNAVAILABLE,
                SubmitError::OptionsConflict => OPTIONS_CONFLICT,
                SubmitError::Cleared => GOAL_CLEARED,
                SubmitError::Runtime(_) => SUBMIT_FAILED,
                SubmitError::ContextUnavailable => CONTEXT_UNAVAILABLE,
                SubmitError::ContextWrite => CONTEXT_WRITE_FAILED,
            };
            Ok(format!("{saved}，但没有启动运行：{why}"))
        }
        // 目标刚刚写入成功，读取它失败只可能是存储出了问题。
        Err(error) => Err(store_failed(error)),
    }
}

/// 会话的当前目标是否处于 `status`。读不出来，或者没有目标时为假。
async fn in_status(service: &GoalService, session: &SessionId, status: GoalStatus) -> bool {
    matches!(service.get(session).await, Ok(Some(goal)) if goal.status == status)
}

/// 业务上被拒绝的操作在命令里的说法。
///
/// 被拒绝的操作没有改动目标，所以这是一句给用户看的说明，不是失败。
fn rejected_text(error: &GoalError) -> String {
    match error {
        GoalError::NoPendingReplacement | GoalError::PendingMismatch => NO_PENDING.to_owned(),
        GoalError::Rejected(reason) => match reason {
            Rejection::NoGoal => NO_GOAL.to_owned(),
            Rejection::NotActive => "只有进行中的目标可以做这个操作。".to_owned(),
            Rejection::NotPaused => "只有已暂停的目标可以做这个操作。".to_owned(),
            Rejection::EmptyObjective => "目标文本不能为空。".to_owned(),
            Rejection::ObjectiveTooLong => {
                format!("目标文本不能超过 {OBJECTIVE_MAX_CHARS} 个字符。")
            }
            // 预算触顶的目标还不能继续：新预算没有提高，或者用户想直接恢复它。
            Rejection::BudgetNotRaised => {
                "目标的预算已经用完，先提高或清除预算：/goal budget <预算> 或 /goal budget clear。"
                    .to_owned()
            }
            // 目标被别的写入方改过，本次变更没有生效。
            Rejection::Stale => "目标刚刚被改动过，请重新执行一次。".to_owned(),
            // 以下几种只会出现在模型工具和评估的写入里，`/goal` 的操作不会遇到。
            other => format!("这个操作对当前的目标不成立：{other:?}。"),
        },
        GoalError::Store(_) | GoalError::Submit(_) => unreachable!("not a rejected operation"),
    }
}

/// 读写会话元数据失败在命令里的说法。
///
/// 只用于 [`GoalError::Store`]。调用方先匹配掉这种操作可能返回的其他错误（被拒绝、提交失败
/// 等），剩下的交给它。不转述上游错误的原文：它可能含本机路径。
///
/// 出现存储以外的错误，说明调用方漏匹配了一种情况：让它在这里暴露出来，而不是被说成读写
/// 失败。
fn store_failed(error: GoalError) -> String {
    match error {
        GoalError::Store(_) => STORE_FAILED.to_owned(),
        other => {
            unreachable!("only a failed read or write is reported as a store failure: {other:?}")
        }
    }
}
