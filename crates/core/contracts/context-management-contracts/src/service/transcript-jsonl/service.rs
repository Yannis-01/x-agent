//! transcript-jsonl 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct TranscriptJsonlService;

impl Service for TranscriptJsonlService {
    const NAME: &'static str = "codeagent.transcript.jsonl";
}
