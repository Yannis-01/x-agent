use core_contracts::ErrorCategory;
use std::time::Duration;

/// 订阅方要求终止模型请求时使用的归一化错误码。
pub const MODEL_HOOK_FAILED: &str = "MODEL_HOOK_FAILED";
/// 订阅方只要求中止、没有给出错误时使用的错误码。
pub const MODEL_HOOK_ABORTED: &str = "MODEL_HOOK_ABORTED";

/// 订阅方让模型请求以自定义错误结束。
///
/// `code` 写入调用失败的错误码，`reason` 写入原始错误内容。`category` 省略时按
/// [`ErrorCategory::Unavailable`] 处理；`status_code` 与 `retry_after` 透传到调用失败。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelHookError {
    /// 失败类别，省略时使用 `Unavailable`。
    pub category: Option<ErrorCategory>,
    /// 归一化错误码，省略时使用 [`MODEL_HOOK_FAILED`]。
    pub code: Option<String>,
    /// 面向诊断的失败原因。
    pub reason: String,
    /// 建议的最早重试时间间隔。
    pub retry_after: Option<Duration>,
    /// 订阅方希望透传的 HTTP 状态码。
    pub status_code: Option<u16>,
}

impl ModelHookError {
    /// 用错误码和原因构造一个失败。
    pub fn new(code: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            category: None,
            code: Some(code.into()),
            reason: reason.into(),
            retry_after: None,
            status_code: None,
        }
    }

    /// 指定失败类别。
    pub fn with_category(mut self, category: ErrorCategory) -> Self {
        self.category = Some(category);
        self
    }

    /// 指定建议重试间隔。
    pub fn with_retry_after(mut self, retry_after: Duration) -> Self {
        self.retry_after = Some(retry_after);
        self
    }

    /// 只要求中止、不附加自定义原因。
    pub fn aborted() -> Self {
        Self {
            category: Some(ErrorCategory::Cancelled),
            code: Some(MODEL_HOOK_ABORTED.to_owned()),
            reason: "model request aborted by hook".to_owned(),
            retry_after: None,
            status_code: None,
        }
    }
}

/// 所有决策输出的公共控制面。
///
/// `abort` 与 `error` 同时给出时 `error` 优先；两者都没有时请求继续，按输出里的
/// 载荷改写结果。
pub trait ModelHookControl {
    /// 是否要求中止当前模型请求。
    fn abort(&self) -> bool;
    /// 订阅方给出的自定义失败。
    fn error(&self) -> Option<&ModelHookError>;
}
