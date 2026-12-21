//! 运行级配额与准入：单次运行的代理总数上限与并发常量。
//!
//! 总数上限在注册时同步判定，超限直接报错（不排队）；并发上限由工作线程阻塞
//! 等待许可，不占用 Boa 主线程。两个上限都是常量，不接受脚本入参。

use std::sync::{Arc, Condvar, Mutex};

/// 一次运行的配额。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Quota {
    /// 单次运行的代理总数上限。
    pub max_agents: usize,
    /// 并发执行上限；小于 1 时按 1 处理。
    pub max_concurrency: usize,
}

impl Quota {
    /// 默认代理总数上限。
    pub const DEFAULT_MAX_AGENTS: usize = 1000;
    /// 默认并发上限。
    pub const DEFAULT_MAX_CONCURRENCY: usize = 10;

    /// 用显式上限构造配额；并发上限小于 1 时按 1 处理。
    pub fn new(max_agents: usize, max_concurrency: usize) -> Self {
        Self {
            max_agents,
            max_concurrency: max_concurrency.max(1),
        }
    }
}

impl Default for Quota {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_AGENTS, Self::DEFAULT_MAX_CONCURRENCY)
    }
}

/// 注册被拒：超过单次运行的代理总数上限。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentLimit {
    /// 当前上限。
    pub limit: usize,
}

/// 一次运行的准入台账。
#[derive(Debug)]
pub struct Admission {
    quota: Quota,
    counts: Mutex<Counts>,
    ready: Condvar,
}

/// 受互斥量保护的计数。
#[derive(Debug)]
struct Counts {
    issued: usize,
    running: usize,
}

impl Admission {
    /// 按配额建一份运行级台账。
    pub fn new(quota: Quota) -> Arc<Self> {
        Arc::new(Self {
            quota,
            counts: Mutex::new(Counts {
                issued: 0,
                running: 0,
            }),
            ready: Condvar::new(),
        })
    }

    /// 当前配额。
    pub fn quota(&self) -> Quota {
        self.quota
    }

    /// 登记一个代理；超过总数上限时拒绝，不占用并发位。
    pub fn register(self: &Arc<Self>) -> Result<(), AgentLimit> {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if counts.issued >= self.quota.max_agents {
            return Err(AgentLimit {
                limit: self.quota.max_agents,
            });
        }
        counts.issued += 1;
        Ok(())
    }

    /// 取得一个并发许可；满额时阻塞，直到有人释放。
    pub fn acquire(self: &Arc<Self>) -> Permit {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while counts.running >= self.quota.max_concurrency {
            counts = self
                .ready
                .wait(counts)
                .unwrap_or_else(|error| error.into_inner());
        }
        counts.running += 1;
        Permit {
            admission: Arc::clone(self),
        }
    }

    /// 已登记的代理数。
    pub fn issued(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .issued
    }

    /// 正在执行的代理数。
    pub fn running(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .running
    }
}

/// 一次并发许可；析构时归还。
#[derive(Debug)]
pub struct Permit {
    admission: Arc<Admission>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut counts = self
            .admission
            .counts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        counts.running = counts.running.saturating_sub(1);
        self.admission.ready.notify_one();
    }
}
