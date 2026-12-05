//! 挂起中的问答请求登记表。
//!
//! 设计规定挂起表只存在于进程内：进程重启后挂起中的提问随之中止，客户端通过
//! epoch 变化重新拉取 `GET /question` 对账。因此这里不做任何持久化，只保证三件事：
//! 同一轮次至多一个交互式工具在等待、每个请求 ID 只能被消费一次、会话收口时把所有
//! 挂起项按拒绝结束。

use super::model::{PendingQuestion, QuestionToolResult};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use thiserror::Error;
use tokio::sync::oneshot;

/// 用户对一次提问的终态处理。
///
/// 答复在提交时就投影成完整结果（内容 + 元数据），等待方恢复后不需要再持有原题。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuestionDecision {
    /// 用户提交了答案，结果已经按题目顺序投影完成。
    Replied {
        /// 内容与元数据。
        result: QuestionToolResult,
    },
    /// 用户拒绝、超时或会话中止。
    Rejected {
        /// 交回模型与等待方的终态原因。
        reason: String,
    },
}

impl QuestionDecision {
    /// 构造一次“已拒绝”的终态，原因按固定文案写入。
    pub fn rejected(reason: impl Into<String>) -> Self {
        Self::Rejected {
            reason: reason.into(),
        }
    }
}

/// 登记表拒绝一次新提问的原因。
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum QuestionStoreError {
    /// 同一轮次已经有交互式工具在等待。
    #[error(
        "同一轮次只允许一个交互式工具：请把问题合并到一次 AskUserQuestion 调用，或留到后续轮次再问。"
    )]
    TurnInteractionExists {
        /// 已经占用名额的轮次。
        turn_id: String,
    },
    /// 请求 ID 不存在或已被消费。
    #[error("该问答请求已结束或不存在")]
    NotFound,
    /// 会话已经不接受新的提问。
    #[error("会话已结束，无法再提问")]
    SessionClosed,
    /// 问答事实未能写入会话存储。提问或提交仍然有效，调用方可以稍后重试。
    #[error("问答记录未能保存，请稍后重试")]
    Persistence,
}

/// 一条登记记录：公开事实加一个只可取用一次的决策通道。
struct Entry {
    pending: PendingQuestion,
    decision: Option<oneshot::Sender<QuestionDecision>>,
    /// 提问的生命周期阶段。
    ///
    /// 新登记的提问先是 [`Phase::Recording`]：它已经占用本轮的交互名额，但还没有
    /// 向客户端公开，既不出现在待答复列表里，也不接受提交。装配方在写入提问事实
    /// 之前调用 [`PendingQuestionStore::mark_recorded`] 把它转为 [`Phase::Waiting`]；
    /// 提问事件与提问记录在同一个事务里提交，所以客户端得知提问时它一定已经可以
    /// 答复。答复或拒绝的终态正在写入时转为 [`Phase::Settling`]，此时并发的会话
    /// 删除必须跳过它，已经落库的答复才能交付给等待方。
    phase: Phase,
}

/// 挂起记录的生命周期阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    /// 已登记、尚未向客户端公开。
    Recording,
    /// 等待用户答复。
    Waiting,
    /// 答复或拒绝的终态正在写入会话存储。
    Settling,
}

/// 进程内的挂起问答登记表。克隆共享同一份状态。
#[derive(Clone, Default)]
pub struct PendingQuestionStore {
    inner: Arc<Mutex<BTreeMap<String, Entry>>>,
    /// 提问入口是否已经关闭：插件退役后不再接受新提问。
    closed: Arc<AtomicBool>,
}

/// 登记结果：调用方持有接收端，等待用户在 HTTP 侧提交。
pub struct RegisteredQuestion {
    /// 这次登记的公开事实，发布器据此写入提问事件。
    pub question: PendingQuestion,
    /// 终态通道；答复、拒绝或取消都会在这里交给等待方。
    pub decision: oneshot::Receiver<QuestionDecision>,
}

impl PendingQuestionStore {
    /// 新建一张空的进程内挂起表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一次提问。
    ///
    /// 同一轮次只允许一个交互式工具在等待：后到的调用以错误结束，但调用方仍要
    /// 为它合成一个工具结果，保证工具调用与结果配对。
    pub fn register(
        &self,
        pending: PendingQuestion,
    ) -> Result<RegisteredQuestion, QuestionStoreError> {
        let mut entries = self.lock()?;
        if self.closed.load(Ordering::SeqCst) {
            return Err(QuestionStoreError::SessionClosed);
        }
        if let Some(turn_id) = pending.turn_id.as_deref()
            && entries
                .values()
                .any(|entry| entry.pending.turn_id.as_deref() == Some(turn_id))
        {
            return Err(QuestionStoreError::TurnInteractionExists {
                turn_id: turn_id.to_owned(),
            });
        }
        let (sender, receiver) = oneshot::channel();
        let question = pending.clone();
        entries.insert(
            pending.id.clone(),
            Entry {
                pending,
                decision: Some(sender),
                // 提问事实尚未落库：在此之前不可见、不可提交，但已占用本轮的名额。
                phase: Phase::Recording,
            },
        );
        Ok(RegisteredQuestion {
            question,
            decision: receiver,
        })
    }

    /// 向客户端公开这条提问：它开始等待用户，可以被列出和提交。
    ///
    /// 必须在写入提问事实之前调用。提问事件与提问记录在同一个事务里提交，先公开
    /// 再写入才能保证客户端得知提问时它已经可以答复。
    ///
    /// 返回 `false` 说明记录已经不在了（插件已退役或所属会话在登记期间被删除），
    /// 调用方不应再写入提问事实，否则会留下没人等待的孤立记录。
    pub fn mark_recorded(&self, id: &str) -> bool {
        if let Ok(mut entries) = self.lock()
            && let Some(entry) = entries.get_mut(id)
            && entry.phase == Phase::Recording
        {
            entry.phase = Phase::Waiting;
            return true;
        }
        false
    }

    /// 把一条等待中的记录标记为“终态写入中”，并返回它的内容。
    ///
    /// 只有正在等待用户的记录可以提交。标记与读取在同一次加锁内完成，因此调用方
    /// 随后写会话存储时，并发的会话删除不会再把这条记录当作未答复清掉。记录不存在、
    /// 尚未落库，或已经有另一个提交在进行时，返回 [`QuestionStoreError::NotFound`]。
    pub fn begin_settle(&self, id: &str) -> Result<PendingQuestion, QuestionStoreError> {
        let mut entries = self.lock()?;
        let entry = entries.get_mut(id).ok_or(QuestionStoreError::NotFound)?;
        if entry.phase != Phase::Waiting {
            return Err(QuestionStoreError::NotFound);
        }
        entry.phase = Phase::Settling;
        Ok(entry.pending.clone())
    }

    /// 终态写入失败：撤销“写入中”标记，让这条记录重新可以被提交。
    pub fn abort_settle(&self, id: &str) {
        if let Ok(mut entries) = self.lock()
            && let Some(entry) = entries.get_mut(id)
            && entry.phase == Phase::Settling
        {
            entry.phase = Phase::Waiting;
        }
    }

    /// 列出仍然在等待用户答复的提问。
    ///
    /// `session_id` 与 `directory` 都是可选的过滤维度：`GET /question` 允许按工作目录
    /// 收敛，会话维度用于客户端对账。尚未落库的提问不算在内，因为客户端此时还
    /// 答复不了它。
    pub fn list(
        &self,
        owner_id: &str,
        session_id: Option<&str>,
        directory: Option<&str>,
    ) -> Vec<PendingQuestion> {
        let Ok(entries) = self.lock() else {
            return Vec::new();
        };
        entries
            .values()
            // 终态写入中的记录不再等待用户，不出现在待答复列表里。
            .filter(|entry| entry.phase == Phase::Waiting)
            .map(|entry| &entry.pending)
            .filter(|pending| pending.owner_id == owner_id)
            .filter(|pending| session_id.is_none_or(|id| pending.session_id == id))
            .filter(|pending| pending.in_directory(directory))
            .cloned()
            .collect()
    }

    /// 读取一条挂起记录，不做任何消费。用于提交前校验。
    pub fn pending(&self, id: &str) -> Option<PendingQuestion> {
        let entries = self.inner.lock().ok()?;
        entries.get(id).map(|entry| entry.pending.clone())
    }

    /// 取出一条挂起记录并交给它一个终态。
    ///
    /// 取出即删除，因此同一个请求 ID 的第二次回复必然得到 [`QuestionStoreError::NotFound`]，
    /// 对应设计里“重复提交是终态”的约定。
    pub fn settle(
        &self,
        id: &str,
        decision: QuestionDecision,
    ) -> Result<PendingQuestion, QuestionStoreError> {
        let mut entries = self.lock()?;
        let mut entry = entries.remove(id).ok_or(QuestionStoreError::NotFound)?;
        if let Some(sender) = entry.decision.take() {
            // 等待方可能已经因为取消而放弃，发送失败不影响结论：记录已经出表。
            let _ = sender.send(decision);
        }
        Ok(entry.pending)
    }

    /// 关闭提问入口，并把这一代次的挂起提问全部按拒绝收口。
    ///
    /// 插件退役时调用：此后 [`Self::register`] 一律返回
    /// [`QuestionStoreError::SessionClosed`]，已经发出的提问也不会留在表里等一个
    /// 不会再来的答复——等待方拿到终态，工具调用因此正常收尾。
    ///
    /// 终态已经在写入中的记录会被跳过：它的答复或拒绝即将交付给等待方。
    pub fn close(&self, reason: &str) -> Vec<PendingQuestion> {
        self.closed.store(true, Ordering::SeqCst);
        self.reject_all(reason)
    }

    /// 把所有仍在等待用户的提问按拒绝收口，不区分会话。
    fn reject_all(&self, reason: &str) -> Vec<PendingQuestion> {
        let Ok(mut entries) = self.lock() else {
            return Vec::new();
        };
        let ids: Vec<String> = entries
            .values()
            .filter(|entry| entry.phase != Phase::Settling)
            .map(|entry| entry.pending.id.clone())
            .collect();
        let mut settled = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(mut entry) = entries.remove(&id) {
                if let Some(sender) = entry.decision.take() {
                    let _ = sender.send(QuestionDecision::rejected(reason));
                }
                settled.push(entry.pending);
            }
        }
        settled
    }

    /// 把一个会话下所有仍在等待用户的提问按拒绝收口。
    ///
    /// 会话取消或销毁时调用，保证每个问答流都有终态事件。终态已经在写入中的记录
    /// 会被跳过：它的答复或拒绝即将交付给等待方，不能被改写成“已取消”。
    pub fn reject_session(&self, session_id: &str, reason: &str) -> Vec<PendingQuestion> {
        let mut settled = Vec::new();
        let Ok(mut entries) = self.lock() else {
            return settled;
        };
        let ids: Vec<String> = entries
            .values()
            .filter(|entry| {
                entry.pending.session_id == session_id && entry.phase != Phase::Settling
            })
            .map(|entry| entry.pending.id.clone())
            .collect();
        for id in ids {
            if let Some(mut entry) = entries.remove(&id) {
                if let Some(sender) = entry.decision.take() {
                    let _ = sender.send(QuestionDecision::rejected(reason));
                }
                settled.push(entry.pending);
            }
        }
        settled
    }

    /// 当前挂起数量，用于观测与测试。
    pub fn len(&self) -> usize {
        self.lock().map(|entries| entries.len()).unwrap_or(0)
    }

    /// 挂起表是否为空，用于观测与测试。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 登记表内部使用普通互斥锁：临界区只做一次表操作，不跨越 await。
    fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, BTreeMap<String, Entry>>, QuestionStoreError> {
        self.inner
            .lock()
            .map_err(|_| QuestionStoreError::SessionClosed)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/question/store/tests.rs"]
mod tests;
