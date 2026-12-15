//! 技能和命令执行期间对模型的工具限制，对应文件头的 `disallowed-tools`。
//!
//! 技能或命令的文件头声明了 `disallowed-tools` 时，在它被执行的那一次运行里，
//! 发给模型的工具清单不包含这些工具，模型因此调用不到它们。
//!
//! 对话运行时在每次模型请求提交之前发布
//! `agent-runtime/loop.llm_request_pre_waterfall`，监听方可以改写工具清单。
//! 这里记录每个会话上的限制，并在请求到来时判断哪些限制适用于它；改写清单
//! 由技能插件完成，见技能模块的 `tool_policy` 模块。
//!
//! 一条限制从哪一次运行开始生效，由 [`Scope`] 说明：
//!
//! - [`Scope::NextRun`]：用户输入 `/名称` 之后，正文作为一次新的运行提交。
//!   限制适用于这个会话里接下来开始的那一次运行。如果登记时这个会话里已有
//!   一次运行在进行（新的提交在排队），进行中的那一次不受影响。
//! - [`Scope::CurrentRun`]：模型通过 Skill 工具加载，加载发生在某一次运行
//!   之中。限制适用于这一次运行余下的请求。
//!
//! 两种情况下，限制都在所属的运行结束时失效，之后的普通输入不受影响。
//!
//! 工具按名称限制。`Bash(git status)` 这样带有参数条件的写法目前不生效：
//! 工具清单里只有工具的名称，无法按参数区分。同一个会话里的多条限制同时
//! 生效时，被禁用的工具取它们的并集。
//!
//! `allowed-tools` 不在这里处理。它的含义是“这些工具免确认”，不缩小可用
//! 的工具范围，需要权限模块提供带生效范围的授权。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 还没有等到适用的运行的限制，保留多久。
///
/// 用户输入的斜杠命令可能排队等待，所以 [`Scope::NextRun`] 的限制不能立即
/// 绑定到一次运行上。如果等了很久还没有等到，说明那次提交没有开始，限制
/// 被丢弃，不会套到这个会话之后的普通输入上。
const PENDING_LIFETIME: Duration = Duration::from_secs(600);

/// 一组等待绑定到运行上的权限规则，由命令的斜杠调用登记，运行开始时取出。
#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingRules {
    /// 登记时这个会话里正在进行的运行；没有时为空。
    run_at_record: Option<String>,
    recorded_at: Instant,
    allow: Vec<String>,
    deny: Vec<String>,
}

/// 最多记住多少个会话。超过时先忘记没有限制的会话。
const REMEMBERED_SESSIONS: usize = 10_000;

/// 工具限制适用于哪一次运行。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// 接下来开始的那一次运行。
    NextRun,
    /// 登记时正在进行的那一次运行。
    CurrentRun,
}

/// 一条工具限制。
#[derive(Clone, Debug, Eq, PartialEq)]
struct Restriction {
    /// 登记时这个会话里正在进行的运行；没有时为空。
    run_at_record: Option<String>,
    /// 限制适用的运行。还没有遇到适用的请求时为空。
    bound_to: Option<String>,
    scope: Scope,
    tools: BTreeSet<String>,
    recorded_at: Instant,
}

/// 每个会话记住的状态。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Session {
    /// 这个会话最近一次模型请求所属的运行。
    current_run: Option<String>,
    restrictions: Vec<Restriction>,
}

static SESSIONS: Mutex<BTreeMap<String, Session>> = Mutex::new(BTreeMap::new());

/// 每个会话里等待绑定到运行上的权限规则。
static PENDING_RULES: Mutex<BTreeMap<String, Vec<PendingRules>>> = Mutex::new(BTreeMap::new());

/// 从文件头的写法里取出可以被限制的工具名称。
///
/// 名称首尾的空白被去掉，重复的只算一次。带有参数条件的写法（名称后面有
/// 括号）和空名称被忽略。
pub fn tool_names(entries: &[String]) -> BTreeSet<String> {
    entries
        .iter()
        .filter_map(|entry| {
            let entry = entry.trim();
            (!entry.is_empty() && !entry.contains('(')).then(|| entry.to_owned())
        })
        .collect()
}

/// 资产声明的工具规则中，需要交给权限模块的部分：`allowed-tools` 的全部条目，
/// 以及 `disallowed-tools` 里带有参数条件的条目。
///
/// 只有工具名的禁用条目已经通过 [`restrict`] 从发给模型的工具清单里剔除，
/// 不在这里重复；带有参数条件的条目无法在工具清单里区分，只能由权限模块拒绝。
pub fn permission_rules(allowed: &[String], disallowed: &[String]) -> (Vec<String>, Vec<String>) {
    let deny = disallowed
        .iter()
        .filter(|entry| entry.contains('('))
        .cloned()
        .collect();
    (allowed.to_vec(), deny)
}

/// 登记一条工具限制。`entries` 是文件头里 `disallowed-tools` 的原始写法。
///
/// 其中没有可以限制的工具名称时，什么都不记录。
pub fn restrict(session_id: &str, scope: Scope, entries: &[String]) {
    let tools = tool_names(entries);
    if tools.is_empty() || session_id.is_empty() {
        return;
    }
    let mut sessions = lock();
    let session = sessions.entry(session_id.to_owned()).or_default();
    session.restrictions.push(Restriction {
        run_at_record: session.current_run.clone(),
        bound_to: None,
        scope,
        tools,
        recorded_at: Instant::now(),
    });
    forget_excess_sessions(&mut sessions);
}

/// 返回这次模型请求应当从工具清单里去掉的工具名称。没有限制时返回空集合。
///
/// 每次模型请求都应该调用它：它同时记下这个会话当前的运行，之后的限制靠它
/// 判断自己适用于哪一次运行。
pub fn disallowed_tools(session_id: &str, run_id: &str) -> BTreeSet<String> {
    disallowed_tools_at(session_id, run_id, Instant::now())
}

/// 登记一组等待绑定到下一次运行上的权限规则。
///
/// 命令由用户以 `/名称` 调用时，它声明的规则属于接下来开始的那一次运行。
/// 那次运行还没有开始，所以先记在这里，等它开始时由 [`take_permission_rules`] 取出。
pub fn queue_permission_rules(session_id: &str, allow: Vec<String>, deny: Vec<String>) {
    if session_id.is_empty() || (allow.is_empty() && deny.is_empty()) {
        return;
    }
    let sessions = lock();
    let run_at_record = sessions
        .get(session_id)
        .and_then(|session| session.current_run.clone());
    let mut pending = pending_rules();
    pending
        .entry(session_id.to_owned())
        .or_default()
        .push(PendingRules {
            run_at_record,
            recorded_at: Instant::now(),
            allow,
            deny,
        });
}

/// 一次运行开始时，取出属于它的权限规则；没有时返回空。
///
/// 只取出登记时不是“正在进行”的那次运行所对应的规则，并且丢弃过期的规则。
pub fn take_permission_rules(session_id: &str, run_id: &str) -> (Vec<String>, Vec<String>) {
    let now = Instant::now();
    let mut pending = pending_rules();
    let Some(entries) = pending.get_mut(session_id) else {
        return (Vec::new(), Vec::new());
    };
    let mut allow = Vec::new();
    let mut deny = Vec::new();
    entries.retain_mut(|entry| {
        let expired = now.duration_since(entry.recorded_at) >= PENDING_LIFETIME;
        let applies = !expired && entry.run_at_record.as_deref() != Some(run_id);
        if applies {
            allow.append(&mut entry.allow);
            deny.append(&mut entry.deny);
        }
        !applies && !expired
    });
    if entries.is_empty() {
        pending.remove(session_id);
    }
    (allow, deny)
}

fn pending_rules() -> std::sync::MutexGuard<'static, BTreeMap<String, Vec<PendingRules>>> {
    PENDING_RULES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn disallowed_tools_at(session_id: &str, run_id: &str, now: Instant) -> BTreeSet<String> {
    let mut sessions = lock();
    let session = sessions.entry(session_id.to_owned()).or_default();
    let mut disallowed = BTreeSet::new();
    session.restrictions.retain_mut(|restriction| {
        let expired = now.duration_since(restriction.recorded_at) >= PENDING_LIFETIME;
        let applies = match (&restriction.bound_to, restriction.scope) {
            // 已经绑定：所属的运行结束了，限制随之失效。
            (Some(bound_to), _) => bound_to == run_id,
            // 还没有绑定，等待接下来开始的运行：登记时正在进行的那一次不算，
            // 等待太久也不再算。
            (None, Scope::NextRun) => {
                !expired && restriction.run_at_record.as_deref() != Some(run_id)
            }
            // 还没有绑定，只适用于登记时正在进行的那一次运行。
            (None, Scope::CurrentRun) => restriction.run_at_record.as_deref() == Some(run_id),
        };
        if applies {
            restriction
                .bound_to
                .get_or_insert_with(|| run_id.to_owned());
            disallowed.extend(restriction.tools.iter().cloned());
            return true;
        }
        // 不适用：已经绑定过的说明运行结束了；还没有绑定、又只适用于某一次
        // 运行的，说明那一次运行已经结束。等待下一次运行的限制保留到超时。
        restriction.bound_to.is_none() && restriction.scope == Scope::NextRun && !expired
    });
    session.current_run = Some(run_id.to_owned());
    disallowed
}

/// 记住的会话太多时，先忘记没有限制的会话；仍然太多时全部忘记。
///
/// 忘记的只是“这个会话当前在哪一次运行里”，之后登记的限制照常生效，只是
/// 在排队的情况下可能多等一次运行。
fn forget_excess_sessions(sessions: &mut BTreeMap<String, Session>) {
    if sessions.len() <= REMEMBERED_SESSIONS {
        return;
    }
    sessions.retain(|_, session| !session.restrictions.is_empty());
    if sessions.len() > REMEMBERED_SESSIONS {
        sessions.clear();
    }
}

fn lock() -> std::sync::MutexGuard<'static, BTreeMap<String, Session>> {
    // 这里只做读写，不会在持有句柄时 panic；句柄中毒时数据仍然完整。
    SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[path = "../tests/unit/tool_policy/tests.rs"]
mod tests;
