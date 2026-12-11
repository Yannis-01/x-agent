mod feed_list;
pub use feed_list::FEED_LIST;
/// V2 契约目录收录的信息流条目查询操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[&FEED_LIST];
