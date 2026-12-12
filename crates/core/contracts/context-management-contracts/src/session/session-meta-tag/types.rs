//! session-meta-tag 的常量与数据类型。

/// 标签字段名。会话查询按这个字段名读取有效标签。
pub const TAG_NAME: &str = "tag";

/// 标签的写入方插件名：标签只有这一个归属，键固定为 `(TAG_PLUGIN_NAME, TAG_NAME)`。
pub const TAG_PLUGIN_NAME: &str = "session-meta-tag";

/// 归档会话的保留字标签值。
pub const ARCHIVED_TAG: &str = "archived";

/// 保留字：`archived` 只能经归档通道写入，`all` 为会话选择器保留。
pub const RESERVED_TAG_VALUES: [&str; 2_usize] = [ARCHIVED_TAG, "all"];

/// 标签长度上限，按 Unicode 码点计。
pub const TAG_MAX_LENGTH: usize = 64_usize;

/// 标签校验未通过的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TagViolation {
    /// 规范化后为空。只用于拦截其他写入方的空值写入：`set_tag` 把空值当作移除标签。
    Empty,
    /// 含控制字符。
    ControlCharacter,
    /// 超过 [`TAG_MAX_LENGTH`] 个码点。
    TooLong,
    /// 等于某个保留字（按小写比较）；载荷是命中的保留字。
    Reserved(&'static str),
}

impl TagViolation {
    /// 面向调用方的固定原因文本。
    pub fn reason(self) -> &'static str {
        match self {
            Self::Empty => "tag must not be empty",
            Self::ControlCharacter => "tag must not contain control characters",
            Self::TooLong => "tag must not exceed 64 characters",
            Self::Reserved(ARCHIVED_TAG) => "tag is reserved: archived",
            Self::Reserved(_) => "tag is reserved: all",
        }
    }
}

impl std::fmt::Display for TagViolation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason())
    }
}
