//! transcript-sqlite 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct TranscriptSqliteService;

impl Service for TranscriptSqliteService {
    const NAME: &'static str = "codeagent.transcript.sqlite";
}
