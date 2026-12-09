## 1. 上下文 LLM 接口与自动压缩修复

- [x] 1.1 Write tests for optimize：上限对齐（提示值与 token 预算）、超限重试一次、重试仍超限、默认时限 120000
- [x] 1.2 Implement optimize：长度提示与输出预算取 `min(分档上限, maxOutputChars)`，超限带严格约束重试一次，`DEFAULT_TIMEOUT_MS` 改为 120000，模块文档同步
- [x] 1.3 Write tests for suggestion：中文整句、中文单词白名单内外、混排、词数上限边界（24/25 字）、中文句末标点
- [x] 1.4 Implement suggestion：中日韩感知的词数、中文单词白名单、中文句末标点的多句判定
- [x] 1.5 Write tests for compact：在途守卫在 future 被丢弃时复位标记，会话已清理时不重建状态
- [x] 1.6 Implement compact：`InFlightCompaction` 守卫接入 `start_compaction`；摘要模型调用补开始、首块、结束日志
- [x] 1.7 Implement recap：轮次不足时记录 `recap_insufficient_llm_turns`（轮次数、消息数）
