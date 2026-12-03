//! compact-auto 的数据结构与错误类型。

#[derive(Clone, Debug)]
pub struct TokenWarningState {
    pub percent_left: u32,
    pub is_above_warning_threshold: bool,
    pub is_above_error_threshold: bool,
    pub is_above_auto_compact_threshold: bool,
    pub is_at_blocking_limit: bool,
}
