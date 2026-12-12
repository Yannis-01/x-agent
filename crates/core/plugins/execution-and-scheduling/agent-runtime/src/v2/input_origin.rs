//! 输入来源的标记：Runtime 与 Loop 共用的约定。
//!
//! 插件生成的输入写入会话时，消息的 `meta` 里用这几个键记下来源；续推监听器给出的决定
//! 也用其中的 `inputPlugin` / `inputKind` 两个键说明下一 Run 的输入来源。
//! Runtime 从决定里读这两个键，Loop 把它们写到消息上，所以键名只在这里定义一次。

/// 会话消息 `meta` 里标记输入来源的键：值是 [`INPUT_ORIGIN_SYSTEM`]。
pub const INPUT_ORIGIN_META_KEY: &str = "inputOrigin";
/// `inputOrigin` 的值：这条输入由插件生成。
pub const INPUT_ORIGIN_SYSTEM: &str = "system";
/// 标记生成这条输入的插件的键；也是续推决定的 `meta` 里填写插件来源的键。
pub const INPUT_PLUGIN_META_KEY: &str = "inputPlugin";
/// 标记输入类别的键，类别由插件自己定义；也是续推决定的 `meta` 里填写类别的键。
pub const INPUT_KIND_META_KEY: &str = "inputKind";
