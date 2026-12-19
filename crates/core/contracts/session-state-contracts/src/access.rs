//! 按调用作用域传递授权信息，不把 HTTP 上下文保存在队列中。
use std::cell::Cell;

tokio::task_local! {
    /// 只由已经完成鉴权的入口设置，嵌套调用退出时恢复上一层主体。
    static PRINCIPAL: String;
    /// 记录本次中止是否命中命令，避免另读队列时出现竞争。
    static ABORT_MATCHED: Cell<bool>;
}

/// 在调用服务的同步闭包中绑定已认证主体。
pub fn with_queue_principal<T>(principal: &str, call: impl FnOnce() -> T) -> T {
    PRINCIPAL.sync_scope(principal.to_owned(), call)
}

/// 公开查询和撤销走主体投影，内部调度调用读取受信视图。
pub fn queue_principal() -> Option<String> {
    PRINCIPAL.try_with(Clone::clone).ok()
}

/// 在一次 Runtime 中断期间绑定主体。命令是否命中与原有 Run 回执分别返回。
pub async fn with_command_abort<T>(principal: &str, call: impl Future<Output = T>) -> (T, bool) {
    ABORT_MATCHED
        .scope(Cell::new(false), async {
            let result = PRINCIPAL.scope(principal.to_owned(), call).await;
            (result, ABORT_MATCHED.with(Cell::get))
        })
        .await
}

/// 由 State 在校验通过并捕获本次命令的取消信号后记录命中。
pub fn mark_command_abort() {
    let _ = ABORT_MATCHED.try_with(|matched| matched.set(true));
}
