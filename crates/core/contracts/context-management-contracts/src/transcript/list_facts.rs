//! 列表扫描头尾事实的只读查询：把 lite 扫描已经证明过的尾部修订号提供给列表富化，
//! 用于判断 metadata projection-cache 是否已覆盖当前转录；不触发文件读取或转录扫描。

use cordis_rs::Service;

use crate::transcript::transcript::Revision;
use crate::{BoxFuture, SessionId};

/// 扫描事实查询端口。
pub trait TranscriptListFactsApi: Send + Sync {
    /// 返回仍与列表扫描时文件身份一致、且已知尾部修订号的会话；文件变化或未知的会话省略。
    fn max_revisions<'a>(
        &'a self,
        session_ids: &'a [SessionId],
    ) -> BoxFuture<'a, Vec<(SessionId, Revision)>>;
}

/// 列表扫描事实服务槽。
pub struct TranscriptListFactsService {
    pub api: Box<dyn TranscriptListFactsApi>,
}

impl Service for TranscriptListFactsService {
    const NAME: &'static str = "codeagent.transcript.list-facts";
}
