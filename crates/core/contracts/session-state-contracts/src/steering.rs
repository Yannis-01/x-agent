//! 单次附件收集的临时校验值，不持有 Work、令牌或输入正文。
use sha2::{Digest, Sha256};
use std::{cell::RefCell, future::Future};

/// 提交标识、正文和静默位的只读投影。
type Entry<'a> = (&'a str, Option<&'a str>, bool);

tokio::task_local! {
    /// 嵌套收集和并发会话各自隔离；收集超时自动丢弃。
    static BATCH: RefCell<Vec<[u8; 32]>>;
}

/// 标识与正文按长度分界，空内容与非文本附件不能互换。
fn fingerprint((id, text, muted): Entry<'_>) -> [u8; 32] {
    Sha256::new()
        .chain_update(id.len().to_le_bytes())
        .chain_update(id)
        .chain_update([muted as u8, text.is_some() as u8])
        .chain_update(text.unwrap_or_default())
        .finalize()
        .into()
}

/// 由 Runtime 在原始批次交给后续收集器前记录。
pub fn record<'a>(batch: impl Iterator<Item = Entry<'a>>) {
    let _ = BATCH.try_with(|expected| expected.borrow_mut().extend(batch.map(fingerprint)));
}

/// 收集期间由 Runtime 写入、写入前使用一次的校验值。
pub struct SteerBatch {
    /// 原始输入按照交付次序的摘要。
    expected: Vec<[u8; 32]>,
}

/// 只允许完整原始顺序经过 waterfall；预算裁剪在校验后进行。
pub async fn collect<T>(future: impl Future<Output = T>) -> (T, SteerBatch) {
    BATCH
        .scope(RefCell::default(), async {
            let result = future.await;
            let expected = BATCH.with(RefCell::take);
            (result, SteerBatch { expected })
        })
        .await
}

impl SteerBatch {
    /// 仅比较最终 STEER 子序列，其他附件允许自由排序。
    pub fn matches<'a>(self, batch: impl Iterator<Item = Entry<'a>>) -> bool {
        self.expected.into_iter().eq(batch.map(fingerprint))
    }
}
